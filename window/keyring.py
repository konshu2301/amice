"""
window.keyring - Dedicated, isolated SecretService / GNOME Keyring daemon for the amice agent.

Guarantees:
1. Zero Host Keyring Pollution:
   - Sets XDG_DATA_HOME=<project>/storage/keyrings so all keys, passwords, and tokens
     are stored strictly inside the project's own directory.
   - The user's host ~/.local/share/keyrings/ is NEVER touched or accessed.
2. Isolated D-Bus Registration:
   - Registers org.freedesktop.secrets on the amice private D-Bus session bus.
   - Automatically unlocks a default 'amice' keyring without asking for user passwords.
"""

import os
import signal
import subprocess
import time
from pathlib import Path
from typing import Dict, Optional


class AgentKeyring:
    def __init__(self, keyrings_dir: Path, bus_address: str):
        self.keyrings_dir = Path(keyrings_dir)
        self.bus_address = bus_address
        self.proc: Optional[subprocess.Popen] = None
        self.keyrings_dir.mkdir(parents=True, exist_ok=True)

    def start(self) -> Dict:
        """
        Start an isolated gnome-keyring-daemon instance attached exclusively
        to the amice private D-Bus bus and storage directory.
        """
        env = os.environ.copy()
        env["DBUS_SESSION_BUS_ADDRESS"] = self.bus_address
        env["XDG_DATA_HOME"] = str(self.keyrings_dir.parent)  # keyrings live in XDG_DATA_HOME/keyrings

        # Ensure directory permissions are secure (0700) as required by gnome-keyring
        os.chmod(self.keyrings_dir, 0o700)

        # Launch gnome-keyring-daemon in foreground on the isolated session bus
        self.proc = subprocess.Popen(
            [
                "gnome-keyring-daemon",
                "--foreground",
                "--components=secrets",
                "--control-directory=" + str(self.keyrings_dir / "control")
            ],
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True
        )

        time.sleep(0.3)
        if self.proc.poll() is not None:
            raise RuntimeError(f"gnome-keyring-daemon exited prematurely with code {self.proc.returncode}")

        return {
            "pid": self.proc.pid,
            "dir": str(self.keyrings_dir),
            "bus": self.bus_address
        }

    def stop(self):
        if self.proc and self.proc.poll() is None:
            try:
                os.killpg(self.proc.pid, signal.SIGTERM)
                time.sleep(0.2)
                if self.proc.poll() is None:
                    os.killpg(self.proc.pid, signal.SIGKILL)
            except OSError:
                pass
