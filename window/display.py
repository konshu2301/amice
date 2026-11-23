"""
window.display - Manages the isolated Wayland compositor session (cage).

Key features:
1. Pure Isolated Wayland Socket:
   - Starts 'cage' connected to the host display (wayland-0) so it creates an on-screen
     nested desktop window.
   - Assigns client apps inside it to its own nested Wayland socket (wayland-1).
2. Private Session D-Bus & a11y Registry:
   - Starts an independent dbus-daemon session so D-Bus single-instance apps (Brave, Code, Antigravity IDE)
     stay inside the amice display instead of hijacking windows on the host desktop.
3. Clean State & Cleanup:
   - Records session PIDs, debug ports, and socket paths to ~/.local/share/amice/state.json.
   - Guaranteed graceful termination on stop().
"""

import json
import os
import signal
import subprocess
import time
from pathlib import Path
from typing import Dict, List, Optional

from window.launcher import prepare_command


RUN_DIR = Path(os.environ.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}"))
STATE_DIR = Path.home() / ".local" / "share" / "amice"
STATE_FILE = STATE_DIR / "display.json"
LOGS_DIR = STATE_DIR / "logs"
HOST_WAYLAND = os.environ.get("WAYLAND_DISPLAY") or "wayland-0"


def ensure_state_dirs():
    STATE_DIR.mkdir(parents=True, exist_ok=True)
    LOGS_DIR.mkdir(parents=True, exist_ok=True)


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
    """Start a private session D-Bus daemon for the display."""
    bus_conf = LOGS_DIR / "session-bus.conf"
    bus_conf.write_text(
        '<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"\n'
        ' "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">\n'
        '<busconfig>\n'
        '  <type>session</type>\n'
        '  <listen>unix:tmpdir=/tmp</listen>\n'
        '  <standard_session_servicedirs/>\n'
        '  <policy context="default">\n'
        '    <allow send_destination="*"/>\n'
        '    <allow receive_sender="*"/>\n'
        '    <allow own="*"/>\n'
        '  </policy>\n'
        '</busconfig>\n'
    )

    proc = subprocess.Popen(
        ["dbus-daemon", f"--config-file={bus_conf}", "--print-address=1", "--print-pid=1"],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True
    )

    address = proc.stdout.readline().strip()
    pid_str = proc.stdout.readline().strip()

    if not address or not pid_str:
        proc.kill()
        raise RuntimeError(f"Failed to start private display D-Bus session: {proc.stderr.read()}")

    return {"address": address, "pid": int(pid_str)}


def start(command: Optional[List[str]] = None) -> Dict:
    """
    Launch the amice nested Wayland compositor (cage) and run command.
    """
    ensure_state_dirs()
    current = status()
    if current.get("running"):
        return {"ok": True, "already_running": True, "state": current}

    default_cmd = command if command else ["gnome-terminal", "--wait"]
    existing_socks = get_existing_sockets()

    # Start private D-Bus session
    bus = start_display_bus()

    # Prepare command and sandboxed environment
    argv, app_env, meta = prepare_command(default_cmd)

    # Cage environment connects to host compositor to create its top-level window
    cage_env = os.environ.copy()
    cage_env.update(app_env)
    cage_env["WAYLAND_DISPLAY"] = HOST_WAYLAND
    cage_env["DBUS_SESSION_BUS_ADDRESS"] = bus["address"]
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

    # Detect newly spawned nested Wayland socket (e.g. wayland-1)
    assigned_socket = None
    for _ in range(50):
        time.sleep(0.1)
        if proc.poll() is not None:
            os.kill(bus["pid"], signal.SIGTERM)
            return {"ok": False, "error": f"cage exited immediately with code {proc.returncode}"}

        new_socks = get_existing_sockets() - existing_socks - {HOST_WAYLAND}
        if new_socks:
            assigned_socket = sorted(new_socks)[0]
            break

    if not assigned_socket:
        proc.kill()
        os.kill(bus["pid"], signal.SIGTERM)
        return {"ok": False, "error": "Could not detect active Wayland socket for cage"}

    state = {
        "pid": proc.pid,
        "socket": assigned_socket,
        "bus": bus,
        "apps": [argv],
        "meta": [meta],
        "started_at": time.time(),
    }
    STATE_FILE.write_text(json.dumps(state, indent=2))

    return {
        "ok": True,
        "pid": proc.pid,
        "socket": assigned_socket,
        "app": meta["app"],
        "debug_port": meta.get("debug_port"),
        "debug_protocol": meta.get("debug_protocol")
    }


def status() -> Dict:
    """Return the active amice display state."""
    ensure_state_dirs()
    if not STATE_FILE.exists():
        return {"ok": True, "running": False}

    try:
        data = json.loads(STATE_FILE.read_text())
        if is_pid_alive(data.get("pid", 0)):
            return {"ok": True, "running": True, **data}
    except Exception:
        pass

    return {"ok": True, "running": False}


def stop() -> Dict:
    """Terminate the amice display, its D-Bus session, and all child processes."""
    ensure_state_dirs()
    if not STATE_FILE.exists():
        return {"ok": True, "was_running": False}

    try:
        data = json.loads(STATE_FILE.read_text())
        pid = data.get("pid")
        bus_pid = data.get("bus", {}).get("pid")

        if pid and is_pid_alive(pid):
            try:
                os.killpg(pid, signal.SIGTERM)
                time.sleep(0.3)
                if is_pid_alive(pid):
                    os.killpg(pid, signal.SIGKILL)
            except OSError:
                pass

        if bus_pid and is_pid_alive(bus_pid):
            try:
                os.kill(bus_pid, signal.SIGTERM)
            except OSError:
                pass
    finally:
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
