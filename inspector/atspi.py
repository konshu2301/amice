"""
inspector.atspi - Linux Accessibility (AT-SPI2) UI Inspector for amice.

Provides universal UI element detection, coordinate extraction, and hierarchy
inspection across native Linux, GTK, Qt, Gecko, and Electron applications.
"""

import json
import os
from typing import Any, Dict, List, Optional

try:
    import gi
    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi
    HAS_ATSPI = True
except (ImportError, ValueError):
    HAS_ATSPI = False


# Roles considered interactive or content-bearing
INTERACTIVE_ROLES = {
    "button",
    "push button",
    "toggle button",
    "radio button",
    "check box",
    "entry",
    "password text",
    "text",
    "paragraph",
    "heading",
    "link",
    "menu item",
    "check menu item",
    "radio menu item",
    "combo box",
    "list item",
    "page tab",
    "slider",
    "spin button",
    "scroll bar",
    "tree table",
    "table cell",
    "static",
    "label",
    "document web",
    "dialog",
    "alert",
}


class AtspiInspector:
    """
    Connects to the system AT-SPI bus and inspects UI elements across all
    running applications.
    """

    def __init__(self, bus_address: Optional[str] = None):
        if not HAS_ATSPI:
            raise RuntimeError(
                "AT-SPI2 library is not available. Ensure 'python3-gi' and "
                "'gir1.2-atspi-2.0' are installed on the system."
            )

        # 1. Resolve AT-SPI bus address from active display state without mutating DBUS_SESSION_BUS_ADDRESS
        if not bus_address:
            try:
                from window.display import status
                st = status()
                if st.get("running"):
                    metas = st.get("meta") or []
                    latest = metas[-1] if metas else {}
                    is_confined = bool(latest.get("is_snap") or latest.get("is_flatpak"))
                    private_a11y = st.get("a11y", {}).get("address")
                    if not is_confined and private_a11y:
                        bus_address = private_a11y
                    else:
                        bus_address = f"unix:path=/run/user/{os.getuid()}/at-spi/bus_0"
            except Exception:
                pass

        # 2. Ensure AT_SPI_BUS_ADDRESS is configured
        if bus_address:
            os.environ["AT_SPI_BUS_ADDRESS"] = bus_address
        elif not os.environ.get("AT_SPI_BUS_ADDRESS"):
            uid = os.getuid()
            for cand in [f"/run/user/{uid}/at-spi/bus_0", f"/run/user/{uid}/at-spi/bus"]:
                if os.path.exists(cand):
                    os.environ["AT_SPI_BUS_ADDRESS"] = f"unix:path={cand}"
                    break

        Atspi.init()

    def get_desktop(self, index: int = 0) -> Any:
        return Atspi.get_desktop(index)

    def list_applications(self) -> List[Dict[str, Any]]:
        """Return a list of all accessible applications registered on the bus."""
        desktop = self.get_desktop()
        apps = []
        count = desktop.get_child_count()
        for i in range(count):
            child = desktop.get_child_at_index(i)
            name = child.get_name() or ""
            role = child.get_role_name() or ""
            child_count = child.get_child_count()
            apps.append({
                "index": i,
                "name": name,
                "role": role,
                "windows": child_count,
            })
        return apps

    @staticmethod
    def _has_csd_header(win_node: Any) -> bool:
        """Heuristic check whether a top-level frame embeds client-side header/tab decorations."""
        csd_roles = {"header bar", "title bar", "page tab list"}
        wm_btn_names = {"minimize", "maximize", "restore", "close"}
        queue = [win_node]
        seen = 0
        for _ in range(18):
            if not queue or seen >= 2000:
                break
            next_level = []
            for node in queue:
                for i in range(node.get_child_count()):
                    seen += 1
                    if seen >= 1500:
                        break
                    try:
                        ch = node.get_child_at_index(i)
                    except Exception:
                        continue
                    role = (ch.get_role_name() or "").strip().lower()
                    name = (ch.get_name() or "").strip().lower()
                    if role in csd_roles:
                        return True
                    if role in ("push button", "button") and name in wm_btn_names:
                        return True
                    next_level.append(ch)
            queue = next_level
        return False

    def list_window_frames(self) -> List[Dict[str, Any]]:
        """List accessible top-level frames with client sizes, states, and CSD hints."""
        desktop = self.get_desktop()
        frames: List[Dict[str, Any]] = []
        for i in range(desktop.get_child_count()):
            app = desktop.get_child_at_index(i)
            app_name = app.get_name() or ""
            for j in range(app.get_child_count()):
                win = app.get_child_at_index(j)
                bbox = self._get_bbox(win)
                try:
                    states = sorted(s.value_nick for s in win.get_state_set().get_states())
                except Exception:
                    states = []
                frames.append({
                    "app_name": app_name,
                    "title": win.get_name() or "",
                    "bbox": [bbox["x"], bbox["y"], bbox["w"], bbox["h"]],
                    "size": [bbox["w"], bbox["h"]],
                    "states": states,
                    "has_ssd": not self._has_csd_header(win),
                })
        return frames

    def find_application(self, name_pattern: str) -> Optional[Any]:
        """Find an application by exact name or substring (case-insensitive)."""
        desktop = self.get_desktop()
        pattern = name_pattern.lower()
        count = desktop.get_child_count()
        # 1. Exact match first
        for i in range(count):
            child = desktop.get_child_at_index(i)
            name = (child.get_name() or "").lower()
            if pattern == name:
                return child
        # 2. Substring match (preferring apps with windows/children)
        for i in range(count):
            child = desktop.get_child_at_index(i)
            name = (child.get_name() or "").lower()
            if pattern in name and child.get_child_count() > 0:
                return child
        for i in range(count):
            child = desktop.get_child_at_index(i)
            name = (child.get_name() or "").lower()
            if pattern in name:
                return child
        return None

    @staticmethod
    def _get_bbox(node: Any) -> Dict[str, int]:
        try:
            rect = node.get_extents(Atspi.CoordType.SCREEN)
            # Fall back to WINDOW coordinates when Wayland reports (0, 0) or INT32_MIN sentinel
            if (rect.x == 0 and rect.y == 0) or rect.x <= -100000 or rect.y <= -100000:
                win_rect = node.get_extents(Atspi.CoordType.WINDOW)
                if win_rect.x > -100000 and win_rect.y > -100000 and (win_rect.x != 0 or win_rect.y != 0):
                    rect = win_rect
            if rect.x <= -100000 or rect.y <= -100000:
                return {"x": 0, "y": 0, "w": 0, "h": 0}
            return {"x": rect.x, "y": rect.y, "w": rect.width, "h": rect.height}
        except Exception:
            return {"x": 0, "y": 0, "w": 0, "h": 0}

    @staticmethod
    def _get_states(node: Any) -> List[str]:
        states = []
        try:
            st = node.get_state_set()
            if st.contains(Atspi.StateType.VISIBLE):
                states.append("VISIBLE")
            if st.contains(Atspi.StateType.SHOWING):
                states.append("SHOWING")
            if st.contains(Atspi.StateType.FOCUSED):
                states.append("FOCUSED")
            if st.contains(Atspi.StateType.FOCUSABLE):
                states.append("FOCUSABLE")
            if st.contains(Atspi.StateType.CHECKED):
                states.append("CHECKED")
            if st.contains(Atspi.StateType.EDITABLE):
                states.append("EDITABLE")
            if st.contains(Atspi.StateType.ENABLED):
                states.append("ENABLED")
            if st.contains(Atspi.StateType.SENSITIVE):
                states.append("SENSITIVE")
        except Exception:
            pass
        return states

    def dump_ui_tree(
        self,
        app_name: Optional[str] = None,
        interactive_only: bool = True,
        max_depth: int = 50,
    ) -> List[Dict[str, Any]]:
        """
        Recursively traverse the accessibility tree and extract UI elements
        with exact screen bounding boxes, roles, names, and centers.
        """
        app = self.find_application(app_name) if app_name else None
        if not app:
            desktop = self.get_desktop()
            for i in range(desktop.get_child_count()):
                child = desktop.get_child_at_index(i)
                if child.get_child_count() > 0:
                    app = child
                    break
            if not app:
                if desktop.get_child_count() == 0:
                    return []
                app = desktop.get_child_at_index(0)

        results: List[Dict[str, Any]] = []
        element_id = 0

        def walk(node: Any, depth: int):
            nonlocal element_id
            if depth > max_depth:
                return

            name = (node.get_name() or "").strip()
            # If name is empty, try reading text content from Atspi.Text interface
            if not name:
                try:
                    txt = node.get_text_iface()
                    if txt:
                        name = Atspi.Text.get_text(txt, 0, -1).strip()
                except Exception:
                    pass

            role = (node.get_role_name() or "").strip().lower()
            desc = (node.get_description() or "").strip()
            bbox = self._get_bbox(node)
            states = self._get_states(node)

            is_candidate = (
                (role in INTERACTIVE_ROLES or bool(name))
                if interactive_only
                else True
            )

            # Accept elements that have visible dimensions
            if is_candidate and bbox["w"] > 0 and bbox["h"] > 0:
                cx = bbox["x"] + bbox["w"] // 2
                cy = bbox["y"] + bbox["h"] // 2
                in_viewport = ("SHOWING" in states and bbox["x"] + bbox["w"] > 0 and bbox["y"] + bbox["h"] > 0)
                results.append({
                    "id": element_id,
                    "name": name,
                    "role": role,
                    "description": desc,
                    "bbox": [bbox["x"], bbox["y"], bbox["w"], bbox["h"]],
                    "center": [cx, cy],
                    "states": states,
                    "in_viewport": in_viewport,
                    "depth": depth,
                })
                element_id += 1

            for i in range(node.get_child_count()):
                try:
                    child = node.get_child_at_index(i)
                    if child:
                        walk(child, depth + 1)
                except Exception:
                    continue

        # Traverse all windows in the application
        for i in range(app.get_child_count()):
            win = app.get_child_at_index(i)
            walk(win, depth=0)

        return results

    def find_elements(
        self,
        query: str,
        role: Optional[str] = None,
        app_name: Optional[str] = None,
    ) -> List[Dict[str, Any]]:
        """Find all elements matching a text query and/or role filter."""
        elements = self.dump_ui_tree(app_name=app_name, interactive_only=True)
        q = query.lower().strip()
        exact_matches = []
        name_matches = []
        desc_matches = []
        for el in elements:
            name = el["name"].lower()
            desc = el["description"].lower()
            el_role = el["role"].lower()

            if role and role.lower() not in el_role:
                continue

            if q == name:
                exact_matches.append(el)
            elif q in name:
                name_matches.append(el)
            elif q in desc:
                desc_matches.append(el)

        exact_matches.sort(key=lambda el: not el.get("in_viewport", True))
        name_matches.sort(key=lambda el: not el.get("in_viewport", True))
        desc_matches.sort(key=lambda el: not el.get("in_viewport", True))
        return exact_matches + name_matches + desc_matches

    def find_element(
        self,
        query: str,
        role: Optional[str] = None,
        app_name: Optional[str] = None,
    ) -> Optional[Dict[str, Any]]:
        """Return the best matching element for a query."""
        matches = self.find_elements(query, role=role, app_name=app_name)
        return matches[0] if matches else None


if __name__ == "__main__":
    import sys

    inspector = AtspiInspector()
    apps = inspector.list_applications()
    print("Accessible Applications:", json.dumps(apps, indent=2))

    target = sys.argv[1] if len(sys.argv) > 1 else None
    tree = inspector.dump_ui_tree(app_name=target)
    print(f"\nDiscovered {len(tree)} elements for target '{target}':")
    for item in tree[:40]:
        print(f"  [{item['role']}] \"{item['name'][:40]}\" @ {item['center']} bbox={item['bbox']}")
