"""
inspector.unified - Unified Window-Aware UI Inspector for amice.

Dynamically senses active, minimized, and maximized compositor windows via window.wm
and routes inspection queries cleanly to the optimal engine:
- CdpInspector: for browser/web applications with an exposed CDP port.
- AtspiInspector: universal Linux accessibility inspector for native GTK, Qt, Gecko, and Electron apps.
"""

from typing import Any, Dict, List, Optional, Tuple
from inspector.atspi import AtspiInspector


def _shift_elements(items: List[Dict[str, Any]], origin: Tuple[int, int]) -> List[Dict[str, Any]]:
    """Translate surface-local element coordinates to screen coordinates when floating."""
    ox, oy = origin
    if ox == 0 and oy == 0:
        return items
    shifted = []
    for item in items:
        copy_item = dict(item)
        if isinstance(copy_item.get("bbox"), list) and len(copy_item["bbox"]) == 4:
            bx, by, bw, bh = copy_item["bbox"]
            copy_item["bbox"] = [bx + ox, by + oy, bw, bh]
        if isinstance(copy_item.get("center"), list) and len(copy_item["center"]) == 2:
            cx, cy = copy_item["center"]
            copy_item["center"] = [cx + ox, cy + oy]
        shifted.append(copy_item)
    return shifted


class UnifiedInspector:
    """
    Unified entrypoint for window-aware UI discovery and inspection.
    """

    def __init__(self):
        self._atspi: Optional[AtspiInspector] = None
        self._cdp: Optional[Any] = None

    def _get_active_meta(self, app_name: Optional[str] = None) -> Dict[str, Any]:
        try:
            from window.display import status
            st = status()
            metas = st.get("meta") or []
            if st.get("running") and metas:
                if app_name:
                    q = app_name.lower()
                    for m in reversed(metas):
                        if q in m.get("app", "").lower():
                            return m
                    return {}
                return metas[-1]
        except Exception:
            pass
        return {}

    def _resolve_window_context(self, app_name: Optional[str] = None) -> Dict[str, Any]:
        """Resolve target compositor window, foreground app fallback, and screen offset."""
        try:
            from window.wm import list_windows, find_window
            snap = list_windows(include_atspi=True)
            if not snap.get("running"):
                return {"window": None, "active_window": None, "effective_app": app_name, "origin": (0, 0)}

            win_list = snap.get("windows") or []
            active_win = snap.get("active_window")

            if app_name:
                target_win = find_window(app=app_name, windows=win_list)
                eff_app = app_name
            else:
                target_win = active_win
                # If no app toplevel is active (e.g. all windows minimized), inspect shell
                eff_app = target_win.get("app") if target_win else "shell"

            origin = (0, 0)
            if target_win and not target_win.get("minimized") and target_win.get("bbox"):
                bbox = target_win["bbox"]
                if len(bbox) == 4:
                    origin = (int(bbox[0]), int(bbox[1]))

            return {
                "window": target_win,
                "active_window": active_win,
                "effective_app": eff_app,
                "origin": origin,
            }
        except Exception:
            return {"window": None, "active_window": None, "effective_app": app_name, "origin": (0, 0)}

    def get_windows(self) -> Dict[str, Any]:
        """Sense all open windows with compositor states (minimized, maximized, activated)."""
        from window.wm import list_windows
        return list_windows(include_atspi=True)

    def window_action(
        self,
        action: str,
        window: Optional[str] = None,
        window_id: Optional[int] = None,
        app: Optional[str] = None,
    ) -> Dict[str, Any]:
        """Perform a multi-window operation (minimize, unminimize, maximize, unmaximize, focus, etc.)."""
        from window.wm import window_action as wm_action
        return wm_action(action=action, window=window, window_id=window_id, app=app)

    def get_inspector(self, app_name: Optional[str] = None):
        eff_app = app_name
        if not eff_app:
            ctx = self._resolve_window_context(app_name=None)
            win = ctx.get("window")
            if win and win.get("debug_protocol") == "cdp" and win.get("debug_port"):
                try:
                    from inspector.cdp import CdpInspector
                    port = win["debug_port"]
                    if not self._cdp or self._cdp.port != port:
                        self._cdp = CdpInspector(port=port)
                    return self._cdp
                except Exception:
                    pass
            eff_app = ctx.get("effective_app")

        meta = self._get_active_meta(app_name=eff_app)
        protocol = meta.get("debug_protocol", "atspi")
        port = meta.get("debug_port")

        if protocol == "cdp" and port:
            try:
                from inspector.cdp import CdpInspector
                if not self._cdp or self._cdp.port != port:
                    self._cdp = CdpInspector(port=port)
                return self._cdp
            except Exception:
                pass

        if not self._atspi:
            self._atspi = AtspiInspector()
        return self._atspi

    def inspect_with_context(
        self,
        app_name: Optional[str] = None,
        interactive_only: bool = True,
        in_viewport_only: bool = False,
        query: Optional[str] = None,
        role: Optional[str] = None,
    ) -> Dict[str, Any]:
        """Inspect UI elements together with live compositor window state context."""
        ctx = self._resolve_window_context(app_name=app_name)
        win = ctx.get("window")
        eff_app = ctx.get("effective_app")
        origin = ctx.get("origin", (0, 0))

        if win and win.get("minimized"):
            return {
                "ok": True,
                "elements": [],
                "window": win,
                "active_window": ctx.get("active_window"),
                "minimized": True,
                "warning": f"Window '{win.get('title') or win.get('app')}' is minimized; unminimize or focus it to interact.",
            }

        insp = self.get_inspector(app_name=eff_app)
        items: List[Dict[str, Any]] = []
        try:
            if query:
                if isinstance(insp, AtspiInspector):
                    items = insp.find_elements(query, role=role, app_name=eff_app)
                else:
                    items = insp.find_elements(query, role=role)
            else:
                if isinstance(insp, AtspiInspector):
                    items = insp.dump_ui_tree(app_name=eff_app, interactive_only=interactive_only)
                else:
                    items = insp.dump_ui_tree()
        except Exception:
            if not self._atspi:
                self._atspi = AtspiInspector()
            if query:
                items = self._atspi.find_elements(query, role=role, app_name=eff_app)
            else:
                items = self._atspi.dump_ui_tree(app_name=eff_app, interactive_only=interactive_only)

        if in_viewport_only:
            items = [it for it in items if it.get("in_viewport", True)]
        items = _shift_elements(items, origin)

        return {
            "ok": True,
            "elements": items,
            "window": win,
            "active_window": ctx.get("active_window"),
            "minimized": False,
        }

    def inspect_elements(
        self,
        app_name: Optional[str] = None,
        interactive_only: bool = True,
        in_viewport_only: bool = False,
    ) -> List[Dict[str, Any]]:
        """Extract all interactive UI elements from the target/active application."""
        res = self.inspect_with_context(
            app_name=app_name,
            interactive_only=interactive_only,
            in_viewport_only=in_viewport_only,
        )
        return res.get("elements", [])

    def _get_cdp_inspector(self):
        """Return a CdpInspector for the active or latest running CDP-enabled application."""
        try:
            from window.wm import list_windows
            snap = list_windows(include_atspi=False)
            active = snap.get("active_window") if snap.get("ok") else None
            if active and active.get("debug_protocol") == "cdp" and active.get("debug_port"):
                from inspector.cdp import CdpInspector
                port = active["debug_port"]
                if not self._cdp or self._cdp.port != port:
                    self._cdp = CdpInspector(port=port)
                return self._cdp

            from window.display import status
            st = status()
            if st.get("running"):
                for meta in reversed(st.get("meta") or []):
                    if (
                        isinstance(meta, dict)
                        and meta.get("debug_protocol") == "cdp"
                        and meta.get("debug_port")
                    ):
                        from inspector.cdp import CdpInspector
                        port = meta["debug_port"]
                        if not self._cdp or self._cdp.port != port:
                            self._cdp = CdpInspector(port=port)
                        return self._cdp
        except Exception:
            pass
        return None

    def scroll_into_view(self, element: Dict[str, Any], app_name: Optional[str] = None) -> Optional[List[int]]:
        """
        Scroll a CDP DOM element into the center of the viewport and update its center.
        """
        insp = self._get_cdp_inspector()
        if insp and hasattr(insp, "scroll_into_view") and "id" in element:
            new_center = insp.scroll_into_view(element["id"])
            if new_center:
                ox, oy = self._resolve_window_context(app_name=app_name).get("origin", (0, 0))
                shifted = [new_center[0] + ox, new_center[1] + oy]
                element["center"] = shifted
                element["in_viewport"] = True
                return shifted
        return element.get("center")

    def list_tabs(self) -> List[Dict[str, Any]]:
        """List active browser tabs if a CDP application is running."""
        insp = self._get_cdp_inspector()
        if insp and hasattr(insp, "list_tabs"):
            return insp.list_tabs()
        return []

    def switch_tab(self, target_id: str) -> bool:
        """Switch active browser tab if supported."""
        insp = self._get_cdp_inspector()
        if insp and hasattr(insp, "switch_tab"):
            return insp.switch_tab(target_id)
        return False

    def new_tab(self, url: str = "about:blank") -> Dict[str, Any]:
        """Open a new browser tab if supported."""
        insp = self._get_cdp_inspector()
        if insp and hasattr(insp, "new_tab"):
            return insp.new_tab(url)
        return {"ok": False, "error": "Not supported on current application"}

    def close_tab(self, target_id: Optional[str] = None) -> bool:
        """Close specified browser tab if supported."""
        insp = self._get_cdp_inspector()
        if insp and hasattr(insp, "close_tab"):
            return insp.close_tab(target_id)
        return False

    def navigate(self, url: str) -> bool:
        """Navigate active browser page to URL."""
        insp = self._get_cdp_inspector()
        if insp and hasattr(insp, "navigate"):
            return insp.navigate(url)
        return False

    def find_element(
        self,
        query: str,
        role: Optional[str] = None,
        app_name: Optional[str] = None,
    ) -> Optional[Dict[str, Any]]:
        """Find best matching element by text and optional role."""
        matches = self.find_elements(query, role=role, app_name=app_name)
        return matches[0] if matches else None

    def find_elements(
        self,
        query: str,
        role: Optional[str] = None,
        app_name: Optional[str] = None,
    ) -> List[Dict[str, Any]]:
        """Find all matching elements by text and optional role."""
        res = self.inspect_with_context(app_name=app_name, query=query, role=role)
        return res.get("elements", [])


if __name__ == "__main__":
    inspector = UnifiedInspector()
    elements = inspector.inspect_elements()
    print(f"Unified Inspector discovered {len(elements)} elements:")
    for el in elements[:20]:
        print(f"  [{el.get('role')}] \"{el.get('name', '')[:35]}\" @ {el.get('center')}")
