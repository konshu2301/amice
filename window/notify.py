"""
window.notify - Lightweight, headless notification daemon for the amice isolated display.

Purpose:
1. Prevents desktop notification daemons (like xfce4-notifyd, mako, dunst) from
   launching inside cage and crashing due to missing wlr-layer-shell protocol.
2. Satisfies desktop application expectations by implementing
   the standard org.freedesktop.Notifications D-Bus interface.
3. Logs all notifications to <project_root>/storage/logs/notifications.jsonl so the
   agent can inspect and assert on notifications programmatically.
"""

import json
import os
import signal
import subprocess
import sys
import time
from pathlib import Path
from typing import Dict, List, Optional

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib


class AgentNotificationDaemon(dbus.service.Object):
    INTERFACE = "org.freedesktop.Notifications"
    PATH = "/org/freedesktop/Notifications"

    def __init__(self, bus: dbus.Bus, log_path: Optional[Path] = None):
        bus_name = dbus.service.BusName(self.INTERFACE, bus=bus)
        super().__init__(bus_name, self.PATH)
        self.next_id = 1
        self.log_path = log_path
        if self.log_path:
            self.log_path.parent.mkdir(parents=True, exist_ok=True)

    @dbus.service.method(INTERFACE, out_signature="ssss")
    def GetServerInformation(self) -> tuple:
        return ("amice-notify", "amice", "1.0", "1.2")

    @dbus.service.method(INTERFACE, out_signature="as")
    def GetCapabilities(self) -> List[str]:
        return ["actions", "body", "body-hyperlinks", "body-markup", "persistence"]

    @dbus.service.method(INTERFACE, in_signature="susssasa{sv}i", out_signature="u")
    def Notify(
        self,
        app_name: str,
        replaces_id: int,
        app_icon: str,
        summary: str,
        body: str,
        actions: list,
        hints: dict,
        expire_timeout: int
    ) -> int:
        nid = replaces_id if replaces_id > 0 else self.next_id
        if replaces_id <= 0:
            self.next_id += 1

        record = {
            "id": nid,
            "timestamp": time.time(),
            "app_name": str(app_name),
            "summary": str(summary),
            "body": str(body),
            "expire_timeout": expire_timeout
        }

        if self.log_path:
            try:
                with open(self.log_path, "a", encoding="utf-8") as f:
                    f.write(json.dumps(record) + "\n")
            except OSError:
                pass

        return nid

    @dbus.service.method(INTERFACE, in_signature="u")
    def CloseNotification(self, nid: int):
        self.NotificationClosed(nid, 3)

    @dbus.service.signal(INTERFACE, signature="uu")
    def NotificationClosed(self, nid: int, reason: int):
        pass

    @dbus.service.signal(INTERFACE, signature="us")
    def ActionInvoked(self, nid: int, action_key: str):
        pass


class AgentNotifier:
    """Manages the background AgentNotificationDaemon process for the display."""

    def __init__(self, bus_address: str, log_path: Path):
        self.bus_address = bus_address
        self.log_path = Path(log_path)
        self.proc: Optional[subprocess.Popen] = None

    def start(self) -> Dict:
        env = os.environ.copy()
        env["DBUS_SESSION_BUS_ADDRESS"] = self.bus_address
        self.proc = subprocess.Popen(
            [sys.executable, str(Path(__file__).resolve()), self.bus_address, str(self.log_path)],
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True
        )
        time.sleep(0.3)
        if self.proc.poll() is not None:
            raise RuntimeError(f"AgentNotifier exited prematurely with code {self.proc.returncode}")

        return {
            "pid": self.proc.pid,
            "log": str(self.log_path),
            "bus": self.bus_address
        }

    def stop(self):
        if self.proc and self.proc.poll() is None:
            try:
                os.killpg(self.proc.pid, signal.SIGTERM)
                time.sleep(0.1)
                if self.proc.poll() is None:
                    os.killpg(self.proc.pid, signal.SIGKILL)
            except OSError:
                pass


def run_daemon(bus_address: str, log_path: Optional[Path] = None):
    os.environ["DBUS_SESSION_BUS_ADDRESS"] = bus_address
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()

    server = AgentNotificationDaemon(bus, log_path=log_path)
    loop = GLib.MainLoop()

    def handle_signal(sig, frame):
        loop.quit()

    signal.signal(signal.SIGTERM, handle_signal)
    signal.signal(signal.SIGINT, handle_signal)

    loop.run()


if __name__ == "__main__":
    addr = os.environ.get("DBUS_SESSION_BUS_ADDRESS")
    if not addr and len(sys.argv) > 1:
        addr = sys.argv[1]
    if not addr:
        print("Error: DBUS_SESSION_BUS_ADDRESS required", file=sys.stderr)
        sys.exit(1)

    log_file = Path(sys.argv[2]) if len(sys.argv) > 2 else None
    run_daemon(addr, log_path=log_file)
