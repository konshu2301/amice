"""
input.driver - Wayland input automation for amice.

Provides high-level keyboard and pointer automation targeting the amice
nested Wayland display (cage) via Wayland protocols (wlrctl, wtype).
Includes semantic, coordinate-free automation by integrating with the inspector.
"""

import os
import shutil
import subprocess
import time
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple, Union


PROJECT_ROOT = Path(__file__).resolve().parent.parent
BIN_DIR = PROJECT_ROOT / "bin"
WLRCTL_BIN = BIN_DIR / "wlrctl" if (BIN_DIR / "wlrctl").exists() else Path("wlrctl")
WTYPE_BIN = Path(shutil.which("wtype") or "wtype")


class WaylandInputDriver:
    """
    Automates mouse and keyboard input on the amice nested Wayland display.
    """

    def __init__(self, wayland_socket: Optional[str] = None):
        if not wayland_socket:
            # Look up active display socket
            try:
                from window.display import status
                st = status()
                if st.get("running") and st.get("socket"):
                    wayland_socket = st["socket"]
            except Exception:
                pass

        self.socket = wayland_socket or "wayland-1"
        self._cur_x = 0
        self._cur_y = 0

    def _get_env(self) -> Dict[str, str]:
        env = os.environ.copy()
        env["WAYLAND_DISPLAY"] = self.socket
        return env

    def move_to(self, x: int, y: int):
        """
        Move the pointer to absolute coordinates (x, y) on the display.
        Clamps to origin (0, 0) first to guarantee absolute accuracy.
        """
        env = self._get_env()
        # Reset pointer to top-left corner
        subprocess.run(
            [str(WLRCTL_BIN), "pointer", "move", "-5000", "-5000"],
            env=env,
            check=True,
            capture_output=True,
        )
        time.sleep(0.02)
        # Move to target (x, y)
        subprocess.run(
            [str(WLRCTL_BIN), "pointer", "move", str(int(x)), str(int(y))],
            env=env,
            check=True,
            capture_output=True,
        )
        self._cur_x = x
        self._cur_y = y

    def click(
        self,
        button: str = "left",
        x: Optional[int] = None,
        y: Optional[int] = None,
    ):
        """
        Click mouse button at current position or specified (x, y).
        Buttons: 'left', 'right', 'middle'.
        Also supports click(x, y) positional arguments.
        """
        if isinstance(button, (int, float)):
            x, y = int(button), int(x) if x is not None else None
            button = "left"

        if x is not None and y is not None:
            self.move_to(x, y)
            time.sleep(0.05)

        env = self._get_env()
        subprocess.run(
            [str(WLRCTL_BIN), "pointer", "click", button],
            env=env,
            check=True,
            capture_output=True,
        )

    def double_click(self, x: Optional[int] = None, y: Optional[int] = None):
        """Perform a double click."""
        self.click("left", x, y)
        time.sleep(0.08)
        self.click("left")

    def scroll(self, dy: int = 10, dx: int = 0):
        """Scroll vertical (dy) or horizontal (dx)."""
        env = self._get_env()
        subprocess.run(
            [str(WLRCTL_BIN), "pointer", "scroll", str(int(dy)), str(int(dx))],
            env=env,
            check=True,
            capture_output=True,
        )

    def type_text(self, text: str):
        """Type arbitrary string into the focused element."""
        env = self._get_env()
        subprocess.run(
            [str(WTYPE_BIN), text],
            env=env,
            check=True,
            capture_output=True,
        )

    def key_press(self, key: str, modifiers: Optional[List[str]] = None):
        """
        Press a special key (e.g., 'Return', 'Escape', 'BackSpace', 'Tab')
        with optional modifiers ('ctrl', 'alt', 'shift', 'super').
        """
        env = self._get_env()
        cmd = [str(WTYPE_BIN)]
        if modifiers:
            for mod in modifiers:
                cmd.extend(["-M", mod.lower()])
        cmd.extend(["-k", key])
        if modifiers:
            for mod in reversed(modifiers):
                cmd.extend(["-m", mod.lower()])

        subprocess.run(cmd, env=env, check=True, capture_output=True)

    def key_combo(self, combo: str):
        """
        Execute key combination string, e.g. 'ctrl+a', 'ctrl+c', 'Enter'.
        """
        parts = combo.split("+")
        key = parts[-1]
        mods = parts[:-1]
        key_map = {
            "enter": "Return",
            "return": "Return",
            "esc": "Escape",
            "escape": "Escape",
            "backspace": "BackSpace",
            "tab": "Tab",
            "space": "space",
            "up": "Up",
            "down": "Down",
            "left": "Left",
            "right": "Right",
        }
        resolved_key = key_map.get(key.lower(), key)
        self.key_press(resolved_key, modifiers=mods if mods else None)

    def click_element(
        self,
        query: Union[str, Dict[str, Any]],
        role: Optional[str] = None,
        app_name: Optional[str] = None,
    ) -> Dict:
        """
        Locate a UI element semantically via the AT-SPI accessibility tree,
        move the pointer to its center, and click it.
        Also accepts a previously located element dict with 'center'.
        """
        if isinstance(query, dict) and "center" in query:
            elem = query
        else:
            from inspector.unified import UnifiedInspector
            inspector = UnifiedInspector()
            elem = inspector.find_element(str(query), role=role, app_name=app_name)
            if not elem:
                raise LookupError(f"No UI element found matching query: '{query}' (role: {role})")

        # If element is marked offscreen, scroll it into view before clicking
        if elem.get("in_viewport") is False:
            try:
                from inspector.unified import UnifiedInspector
                u = UnifiedInspector()
                u.scroll_into_view(elem)
                time.sleep(0.05)
            except Exception:
                pass

        cx, cy = elem["center"]
        self.click("left", cx, cy)
        return {
            "ok": True,
            "element": elem.get("name", ""),
            "role": elem.get("role", ""),
            "clicked_at": [cx, cy],
        }

    def type_into(
        self,
        query: str,
        text: str,
        role: Optional[str] = None,
        clear_first: bool = False,
        press_enter: bool = False,
        app_name: Optional[str] = None,
    ) -> Dict:
        """
        Locate a UI input element semantically, click it to focus, optionally
        clear existing contents, type text, and optionally press Enter.
        """
        click_res = self.click_element(query, role=role, app_name=app_name)
        time.sleep(0.1)

        if clear_first:
            self.key_combo("ctrl+a")
            time.sleep(0.05)
            self.key_combo("backspace")
            time.sleep(0.05)

        self.type_text(text)
        if press_enter:
            time.sleep(0.05)
            self.key_combo("Return")

        return {
            "ok": True,
            "target": click_res["element"],
            "role": click_res["role"],
            "typed": text,
            "pressed_enter": press_enter,
        }


if __name__ == "__main__":
    import sys

    driver = WaylandInputDriver()
    args = sys.argv[1:]
    if not args:
        print("Usage: driver.py click <x> <y> | type <text> | combo <key> | click_element <query>")
        sys.exit(0)

    action = args[0]
    if action == "click":
        driver.click(x=int(args[1]), y=int(args[2]))
        print(f"Clicked at ({args[1]}, {args[2]})")
    elif action == "type":
        driver.type_text(" ".join(args[1:]))
        print("Typed text")
    elif action == "combo":
        driver.key_combo(args[1])
        print(f"Executed combo {args[1]}")
    elif action == "click_element":
        res = driver.click_element(" ".join(args[1:]))
        print(res)
