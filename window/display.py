"""
window.display - Manages the isolated Wayland compositor session (labwc / cage).

Key features:
1. Pure Isolated Wayland Socket:
   - Prefers 'labwc' (stacking multi-window compositor with minimize/maximize &
     wlr-foreign-toplevel-management), falling back to 'cage' if unavailable.
   - Connects to the host display (wayland-0) and assigns client apps inside
     the nested display to an isolated Wayland socket (wayland-1).
2. Private Session D-Bus & Dedicated Agent Keyring:
   - Starts a daemonized session bus (--fork) and in-project AgentKeyring.
3. In-Project Persistent Storage & Clean Teardown:
   - Stores state, compositor configs, profiles, and logs under <project_root>/storage/.
"""

import json
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path
from typing import Dict, List, Optional, Any

from window.launcher import (
    STORAGE_DIR,
    KEYRINGS_DIR,
    ensure_storage_dirs,
    prepare_command,
    resolve_host_dbus_address,
)
from window.keyring import AgentKeyring
from window.notify import AgentNotifier


RUN_DIR = Path(os.environ.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}"))
LOGS_DIR = STORAGE_DIR / "logs"
LABWC_CFG_DIR = STORAGE_DIR / "labwc"
STATE_FILE = STORAGE_DIR / "display.json"
HOST_WAYLAND = os.environ.get("WAYLAND_DISPLAY") or "wayland-0"

_LABWC_RC_XML = """<?xml version="1.0" encoding="UTF-8"?>
<labwc_config>
  <core>
    <decoration>server</decoration>
    <gap>0</gap>
    <adaptiveSync>no</adaptiveSync>
    <allowTearing>no</allowTearing>
  </core>
  <placement>
    <policy>center</policy>
  </placement>
  <theme>
    <cornerRadius>8</cornerRadius>
    <keepBorder>yes</keepBorder>
    <maximizedDecoration>none</maximizedDecoration>
    <dropShadows>no</dropShadows>
    <titlebar>
      <layout>icon:iconify,max,close</layout>
      <showTitle>yes</showTitle>
    </titlebar>
    <font place="ActiveWindow"><name>sans</name><size>10</size><weight>bold</weight></font>
    <font place="InactiveWindow"><name>sans</name><size>10</size><weight>normal</weight></font>
  </theme>
  <keyboard>
    <default />
  </keyboard>
  <mouse>
    <default />
  </mouse>
  <windowRules>
    <windowRule title="amice Shell">
      <skipTaskbar>yes</skipTaskbar>
      <skipWindowSwitcher>yes</skipWindowSwitcher>
      <fixedPosition>yes</fixedPosition>
      <action name="Maximize" />
      <action name="ToggleAlwaysOnBottom" />
    </windowRule>
  </windowRules>
</labwc_config>
"""

_LABWC_THEMERC = """border.width: 1
window.titlebar.padding.width: 6
window.titlebar.padding.height: 2
window.active.border.color: #89b4fa
window.inactive.border.color: #313244
window.active.title.bg: Solid
window.active.title.bg.color: #1e1e2e
window.inactive.title.bg: Solid
window.inactive.title.bg.color: #181825
window.active.label.text.color: #cdd6f4
window.inactive.label.text.color: #a6adc8
window.label.text.justify: left
window.button.width: 26
window.button.height: 26
window.button.spacing: 4
window.active.button.unpressed.image.color: #cdd6f4
window.inactive.button.unpressed.image.color: #6c7086
"""


def _ensure_labwc_config() -> Path:
    """Create deterministic nested compositor settings inside storage/labwc/."""
    LABWC_CFG_DIR.mkdir(parents=True, exist_ok=True)
    (LABWC_CFG_DIR / "rc.xml").write_text(_LABWC_RC_XML, encoding="utf-8")
    (LABWC_CFG_DIR / "themerc-override").write_text(_LABWC_THEMERC, encoding="utf-8")
    return LABWC_CFG_DIR


def _select_compositor(requested: Optional[str] = None) -> str:
    """Select preferred Wayland compositor ('labwc' for multi-window, or 'cage' fallback)."""
    pref = (requested or os.environ.get("AMICE_COMPOSITOR") or "").strip().lower()
    if pref == "cage":
        return "cage"
    if shutil.which("labwc"):
        return "labwc"
    return "cage"


def is_pid_alive(pid: int) -> bool:
    if pid <= 0:
        return False
    try:
        os.kill(pid, 0)
        return True
    except OSError:
        return False


def get_existing_sockets() -> set:
    return {p.name for p in RUN_DIR.glob("wayland-*") if not p.name.endswith(".lock")}


def start_display_bus() -> Dict[str, any]:
    """Start a private, persistent session D-Bus daemon for the display."""
    LOGS_DIR.mkdir(parents=True, exist_ok=True)
    bus_env = os.environ.copy()
    bus_env.pop("DISPLAY", None)
    bus_env.pop("WAYLAND_DISPLAY", None)
    r = subprocess.run(
        ["dbus-daemon", "--session", "--fork", "--print-address=1", "--print-pid=1"],
        env=bus_env,
        capture_output=True,
        text=True,
        timeout=10,
    )
    parts = r.stdout.split()
    if r.returncode != 0 or len(parts) < 2:
        raise RuntimeError(f"Failed to start private display D-Bus session: {r.stderr}")

    return {"address": parts[0], "pid": int(parts[1])}


def _update_bus_activation_env(
    bus_address: str,
    wayland_socket: str,
    a11y_address: Optional[str] = None,
) -> None:
    """Propagate nested WAYLAND_DISPLAY and AT-SPI env into private D-Bus service activation."""
    updater = shutil.which("dbus-update-activation-environment")
    if not updater or not bus_address:
        return
    env = dict(os.environ, DBUS_SESSION_BUS_ADDRESS=bus_address)
    env.pop("DISPLAY", None)
    updates = [
        f"WAYLAND_DISPLAY={wayland_socket}",
        "XDG_SESSION_TYPE=wayland",
        "GDK_BACKEND=wayland",
        "QT_QPA_PLATFORM=wayland",
        f"XDG_DATA_HOME={STORAGE_DIR / 'data'}",
        "ACCESSIBILITY_ENABLED=1",
        "GNOME_ACCESSIBILITY=1",
        "QT_ACCESSIBILITY=1",
        "QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1",
        "NO_AT_BRIDGE=0",
    ]
    if a11y_address:
        updates.append(f"AT_SPI_BUS_ADDRESS={a11y_address}")
    try:
        subprocess.run([updater, *updates], env=env, capture_output=True, timeout=5)
    except Exception:
        pass


def start_display_a11y(session_bus_address: str) -> Dict[str, Any]:
    """Start at-spi-bus-launcher on the display's private session bus to bridge Qt & GTK UI trees."""
    a11y_bin = shutil.which("at-spi-bus-launcher") or "/usr/libexec/at-spi-bus-launcher"
    if not Path(a11y_bin).exists():
        return {"pid": None, "address": None}

    env = dict(os.environ, DBUS_SESSION_BUS_ADDRESS=session_bus_address)
    proc = subprocess.Popen(
        [a11y_bin, "--launch-immediately"],
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )

    real_bus = None
    for _ in range(30):
        time.sleep(0.1)
        r = subprocess.run(
            ["dbus-send", "--session", "--dest=org.a11y.Bus", "--type=method_call", "--print-reply", "/org/a11y/bus", "org.a11y.Bus.GetAddress"],
            env=env,
            capture_output=True,
            text=True,
        )
        m = re.search(r'string "([^"]+)"', r.stdout)
        if m:
            real_bus = m.group(1)
            break

    return {"pid": proc.pid, "address": real_bus}


def start(
    command: Optional[List[str]] = None,
    session_id: Optional[str] = None,
    compositor: Optional[str] = None,
) -> Dict:
    """
    Launch the amice nested Wayland compositor (labwc or cage) and run command.
    Stores all profile and session data inside <project_root>/storage/.
    """
    ensure_storage_dirs()
    LOGS_DIR.mkdir(parents=True, exist_ok=True)

    current = status()
    if current.get("running"):
        return {"ok": True, "already_running": True, "state": current}

    # Clean up any stale nested wayland sockets from previous crashes
    for sock_path in RUN_DIR.glob("wayland-[1-9]*"):
        try:
            sock_path.unlink(missing_ok=True)
        except OSError:
            pass

    if not command or command == ["shell"]:
        default_cmd = [sys.executable, "-m", "window.shell"]
    else:
        default_cmd = command
    existing_socks = get_existing_sockets()

    # 1. Start private persistent D-Bus session
    bus = start_display_bus()

    # 2. Start dedicated in-project Agent Keyring daemon on the private bus
    agent_keyring = AgentKeyring(KEYRINGS_DIR, bus["address"])
    keyring_info = agent_keyring.start()

    # 3. Start headless notification daemon on the private bus to prevent xfce4-notifyd crashes
    agent_notifier = AgentNotifier(bus["address"], LOGS_DIR / "notifications.jsonl")
    notify_info = agent_notifier.start()

    # 4. Start private AT-SPI bus launcher so Qt and GTK applications export their accessibility trees
    a11y_info = start_display_a11y(bus["address"])

    # 5. Prepare command and sandboxed environment (routing D-Bus & AT-SPI via prepare_command)
    host_bus = resolve_host_dbus_address()
    argv, app_env, meta = prepare_command(
        default_cmd,
        session_id=session_id,
        host_bus=host_bus,
        private_bus=bus["address"],
        private_a11y=a11y_info.get("address"),
    )

    # 6. Compositor environment connects to host compositor while exposing bus addresses to window.shell
    comp_name = _select_compositor(compositor)
    comp_env = os.environ.copy()
    comp_env.update(app_env)
    comp_env["WAYLAND_DISPLAY"] = HOST_WAYLAND
    comp_env["AMICE_HOST_DBUS_ADDRESS"] = host_bus
    comp_env["AMICE_PRIVATE_DBUS_ADDRESS"] = bus["address"]
    if a11y_info.get("address"):
        comp_env["AMICE_PRIVATE_A11Y_ADDRESS"] = a11y_info["address"]
    comp_env.pop("DISPLAY", None)

    if comp_name == "labwc":
        cfg_dir = _ensure_labwc_config()
        comp_cmd = ["labwc", "-C", str(cfg_dir), "-s", shlex.join(argv)]
        log_file = LOGS_DIR / "labwc.out"
    else:
        comp_cmd = ["cage", "--"] + argv
        log_file = LOGS_DIR / "cage.out"

    with open(log_file, "ab") as comp_log:
        proc = subprocess.Popen(
            comp_cmd,
            env=comp_env,
            stdin=subprocess.DEVNULL,
            stdout=comp_log,
            stderr=comp_log,
            start_new_session=True,
        )

    # 7. Detect newly spawned nested Wayland socket (e.g. wayland-1)
    assigned_socket = None
    for _ in range(50):
        time.sleep(0.1)
        if proc.poll() is not None:
            agent_notifier.stop()
            agent_keyring.stop()
            _cleanup_daemons(a11y_info.get("pid"), bus["pid"])
            return {"ok": False, "error": f"{comp_name} exited immediately with code {proc.returncode}"}

        new_socks = get_existing_sockets() - existing_socks - {HOST_WAYLAND}
        if new_socks:
            assigned_socket = sorted(new_socks)[0]
            break

    if not assigned_socket:
        proc.kill()
        agent_notifier.stop()
        agent_keyring.stop()
        _cleanup_daemons(a11y_info.get("pid"), bus["pid"])
        return {"ok": False, "error": f"Could not detect active Wayland socket for {comp_name}"}

    _update_bus_activation_env(bus["address"], assigned_socket, a11y_info.get("address"))

    state = {
        "pid": proc.pid,
        "compositor": comp_name,
        "socket": assigned_socket,
        "bus": bus,
        "a11y": a11y_info,
        "keyring": keyring_info,
        "notifier": notify_info,
        "apps": [argv],
        "meta": [meta],
        "session_id": meta.get("session_id", "default"),
        "profile_dir": meta.get("profile_dir"),
        "started_at": time.time(),
    }
    STATE_FILE.write_text(json.dumps(state, indent=2))

    return {
        "ok": True,
        "pid": proc.pid,
        "compositor": comp_name,
        "socket": assigned_socket,
        "app": meta["app"],
        "session_id": meta.get("session_id"),
        "profile_dir": meta.get("profile_dir"),
        "keyring_dir": str(KEYRINGS_DIR),
        "debug_port": meta.get("debug_port"),
        "debug_protocol": meta.get("debug_protocol"),
    }


def status() -> Dict:
    """Return the active amice display state."""
    ensure_storage_dirs()
    if not STATE_FILE.exists():
        return {"ok": True, "running": False}

    try:
        data = json.loads(STATE_FILE.read_text())
        if is_pid_alive(data.get("pid", 0)):
            return {"ok": True, "running": True, **data}
    except Exception:
        pass

    return {"ok": True, "running": False}


def register_launched_app(argv: List[str], meta: Dict[str, Any]) -> None:
    """Append a launched application's argv and metadata into the active display state."""
    if not STATE_FILE.exists():
        return
    try:
        data = json.loads(STATE_FILE.read_text())
        if not is_pid_alive(data.get("pid", 0)):
            return
        apps = data.get("apps", [])
        metas = data.get("meta", [])
        apps.append(argv)
        metas.append(meta)
        data["apps"] = apps
        data["meta"] = metas
        STATE_FILE.write_text(json.dumps(data, indent=2))
    except Exception:
        pass


def _terminate_pid(pid: Optional[int], sig: signal.Signals = signal.SIGTERM) -> None:
    """Send a signal cleanly if the target PID is still alive."""
    if pid and is_pid_alive(pid):
        try:
            os.kill(pid, sig)
        except OSError:
            pass


def _cleanup_daemons(*pids: Optional[int]) -> None:
    """Terminate auxiliary session daemons (a11y, notifier, keyring, D-Bus)."""
    for pid in pids:
        _terminate_pid(pid)


def stop() -> Dict:
    """Terminate the amice display, private D-Bus session, agent keyring, and child processes."""
    ensure_storage_dirs()
    if not STATE_FILE.exists():
        return {"ok": True, "was_running": False}

    try:
        data = json.loads(STATE_FILE.read_text())
        pid = data.get("pid")
        bus_pid = data.get("bus", {}).get("pid")
        a11y_pid = data.get("a11y", {}).get("pid")
        keyring_pid = data.get("keyring", {}).get("pid")
        notifier_pid = data.get("notifier", {}).get("pid")

        # Kill nested compositor process group
        if pid and is_pid_alive(pid):
            try:
                os.killpg(pid, signal.SIGTERM)
                time.sleep(0.3)
                if is_pid_alive(pid):
                    os.killpg(pid, signal.SIGKILL)
            except OSError:
                pass

        _cleanup_daemons(a11y_pid, notifier_pid, keyring_pid, bus_pid)
    finally:
        for sock_path in RUN_DIR.glob("wayland-[1-9]*"):
            try:
                sock_path.unlink(missing_ok=True)
            except OSError:
                pass
        STATE_FILE.unlink(missing_ok=True)

    return {"ok": True, "stopped": True}


if __name__ == "__main__":
    import sys
    args = sys.argv[1:]
    action = args[0] if args else "status"
    if action == "start":
        cmd = args[1:] if len(args) > 1 else None
        res = start(cmd)
        print(json.dumps(res, indent=2))
    elif action == "status":
        res = status()
        print(json.dumps(res, indent=2))
    elif action == "stop":
        res = stop()
        print(json.dumps(res, indent=2))
    else:
        print(json.dumps({"ok": False, "error": f"Unknown action: {action}. Usage: start|status|stop"}))
