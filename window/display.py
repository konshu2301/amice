"""
window.display - Manages the isolated Wayland compositor session (cage).

Key features:
1. Pure Isolated Wayland Socket:
   - Starts 'cage' connected to the host display (wayland-0) so it creates an on-screen
     nested desktop window.
   - Assigns client apps inside it to its own nested Wayland socket (wayland-1).
2. Private Session D-Bus & Dedicated Agent Keyring:
   - Starts a daemonized session bus (--fork) so it remains running for the lifespan
     of all applications in the display.
   - Automatically initializes an in-project AgentKeyring (<project_root>/storage/keyrings/)
     so running applications have a fully functional SecretService / GNOME Keyring.
3. In-Project Persistent Storage:
   - State, profiles, and sessions live strictly inside <project_root>/storage/.
4. Clean State & Cleanup:
   - Records session PIDs, debug ports, and socket paths.
   - Guaranteed graceful termination of cage, private D-Bus, and agent keyring daemon.
"""

import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path
from typing import Dict, List, Optional, Any

from window.launcher import (
    PROJECT_ROOT,
    STORAGE_DIR,
    SESSIONS_DIR,
    KEYRINGS_DIR,
    ensure_storage_dirs,
    prepare_command,
)
from window.keyring import AgentKeyring
from window.notify import AgentNotifier


RUN_DIR = Path(os.environ.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}"))
LOGS_DIR = STORAGE_DIR / "logs"
STATE_FILE = STORAGE_DIR / "display.json"
HOST_WAYLAND = os.environ.get("WAYLAND_DISPLAY") or "wayland-0"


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
    r = subprocess.run(
        ["dbus-daemon", "--session", "--fork", "--print-address=1", "--print-pid=1"],
        capture_output=True,
        text=True,
        timeout=10
    )
    parts = r.stdout.split()
    if r.returncode != 0 or len(parts) < 2:
        raise RuntimeError(f"Failed to start private display D-Bus session: {r.stderr}")

    return {"address": parts[0], "pid": int(parts[1])}


def start_display_a11y(session_bus_address: str) -> Dict[str, Any]:
    """Start at-spi-bus-launcher on the display's private session bus to bridge Qt & GTK UI trees."""
    a11y_bin = shutil.which("at-spi-bus-launcher") or "/usr/libexec/at-spi-bus-launcher"
    if not Path(a11y_bin).exists():
        return {"pid": None, "address": None}

    env = dict(os.environ, DBUS_SESSION_BUS_ADDRESS=session_bus_address)
    proc = subprocess.Popen(
        [a11y_bin, "--launch-immediately"],
        env=env,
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


def start(command: Optional[List[str]] = None, session_id: Optional[str] = None) -> Dict:
    """
    Launch the amice nested Wayland compositor (cage) and run command.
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

    # 5. Prepare command and sandboxed environment (pointing to project storage)
    host_bus = os.environ.get("DBUS_SESSION_BUS_ADDRESS") or f"unix:path=/run/user/{os.getuid()}/bus"
    host_a11y = f"unix:path=/run/user/{os.getuid()}/at-spi/bus_0"
    argv, app_env, meta = prepare_command(default_cmd, session_id=session_id)

    # 6. Cage environment connects to host compositor to create its top-level window
    cage_env = os.environ.copy()
    cage_env.update(app_env)
    cage_env["WAYLAND_DISPLAY"] = HOST_WAYLAND
    cage_env["AMICE_HOST_DBUS_ADDRESS"] = host_bus
    cage_env["AMICE_PRIVATE_DBUS_ADDRESS"] = bus["address"]
    if a11y_info.get("address"):
        cage_env["AMICE_PRIVATE_A11Y_ADDRESS"] = a11y_info["address"]

    if meta.get("is_snap") or meta.get("is_flatpak"):
        cage_env["DBUS_SESSION_BUS_ADDRESS"] = host_bus
        cage_env["AT_SPI_BUS_ADDRESS"] = host_a11y
    else:
        cage_env["DBUS_SESSION_BUS_ADDRESS"] = bus["address"]
        if a11y_info.get("address"):
            cage_env["AT_SPI_BUS_ADDRESS"] = a11y_info["address"]
        else:
            cage_env["AT_SPI_BUS_ADDRESS"] = host_a11y
    cage_env.pop("DISPLAY", None)

    cage_log = open(LOGS_DIR / "cage.out", "ab")
    cage_cmd = ["cage", "--"] + argv

    proc = subprocess.Popen(
        cage_cmd,
        env=cage_env,
        stdout=cage_log,
        stderr=cage_log,
        start_new_session=True
    )

    # 7. Detect newly spawned nested Wayland socket (e.g. wayland-1)
    assigned_socket = None
    for _ in range(50):
        time.sleep(0.1)
        if proc.poll() is not None:
            agent_notifier.stop()
            agent_keyring.stop()
            os.kill(bus["pid"], signal.SIGTERM)
            return {"ok": False, "error": f"cage exited immediately with code {proc.returncode}"}

        new_socks = get_existing_sockets() - existing_socks - {HOST_WAYLAND}
        if new_socks:
            assigned_socket = sorted(new_socks)[0]
            break

    if not assigned_socket:
        proc.kill()
        agent_notifier.stop()
        agent_keyring.stop()
        os.kill(bus["pid"], signal.SIGTERM)
        return {"ok": False, "error": "Could not detect active Wayland socket for cage"}

    state = {
        "pid": proc.pid,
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
        "socket": assigned_socket,
        "app": meta["app"],
        "session_id": meta.get("session_id"),
        "profile_dir": meta.get("profile_dir"),
        "keyring_dir": str(KEYRINGS_DIR),
        "debug_port": meta.get("debug_port"),
        "debug_protocol": meta.get("debug_protocol")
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

        # Kill AT-SPI bus launcher daemon
        if a11y_pid and is_pid_alive(a11y_pid):
            try:
                os.kill(a11y_pid, signal.SIGTERM)
            except OSError:
                pass

        # Kill agent notification daemon
        if notifier_pid and is_pid_alive(notifier_pid):
            try:
                os.kill(notifier_pid, signal.SIGTERM)
            except OSError:
                pass

        # Kill agent keyring daemon
        if keyring_pid and is_pid_alive(keyring_pid):
            try:
                os.kill(keyring_pid, signal.SIGTERM)
            except OSError:
                pass

        # Kill private D-Bus daemon
        if bus_pid and is_pid_alive(bus_pid):
            try:
                os.kill(bus_pid, signal.SIGTERM)
            except OSError:
                pass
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
