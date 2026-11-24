"""
inspector.unified - Unified UI Inspector interface for amice.

Dynamically routes inspection queries to the appropriate engine:
- CdpInspector: for browser and web applications with an exposed CDP port.
- AtspiInspector: universal Linux accessibility inspector for native GTK, Qt, Gecko, and Electron applications.
"""

from typing import Any, Dict, List, Optional
from inspector.atspi import AtspiInspector


class UnifiedInspector:
    """
    Unified entrypoint for UI discovery and inspection.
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

    def get_inspector(self, app_name: Optional[str] = None):
        meta = self._get_active_meta(app_name=app_name)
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

    def inspect_elements(
        self,
        app_name: Optional[str] = None,
        interactive_only: bool = True,
        in_viewport_only: bool = False,
    ) -> List[Dict[str, Any]]:
        """Extract all interactive UI elements from the active application."""
        insp = self.get_inspector(app_name=app_name)
        items = []
        if hasattr(insp, "dump_ui_tree"):
            try:
                if isinstance(insp, AtspiInspector):
                    items = insp.dump_ui_tree(app_name=app_name, interactive_only=interactive_only)
                else:
                    items = insp.dump_ui_tree()
            except Exception:
                # Graceful fallback to AT-SPI if CDP fails (e.g. 403, disconnected)
                if not self._atspi:
                    self._atspi = AtspiInspector()
                items = self._atspi.dump_ui_tree(app_name=app_name, interactive_only=interactive_only)

        if in_viewport_only:
            items = [it for it in items if it.get("in_viewport", True)]
        return items

    def _get_cdp_inspector(self):
        """Return a CdpInspector for the latest running CDP-enabled application, if any."""
        try:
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

    def scroll_into_view(self, element: Dict[str, Any]) -> Optional[List[int]]:
        """
        Scroll a CDP DOM element into the center of the viewport and update its center.
        """
        insp = self._get_cdp_inspector()
        if insp and hasattr(insp, "scroll_into_view") and "id" in element:
            new_center = insp.scroll_into_view(element["id"])
            if new_center:
                element["center"] = new_center
                element["in_viewport"] = True
                return new_center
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
        insp = self.get_inspector(app_name=app_name)
        try:
            if isinstance(insp, AtspiInspector):
                return insp.find_elements(query, role=role, app_name=app_name)
            return insp.find_elements(query, role=role)
        except Exception:
            # Fall back to AT-SPI
            if not self._atspi:
                self._atspi = AtspiInspector()
            return self._atspi.find_elements(query, role=role, app_name=app_name)


if __name__ == "__main__":
    inspector = UnifiedInspector()
    elements = inspector.inspect_elements()
    print(f"Unified Inspector discovered {len(elements)} elements:")
    for el in elements[:20]:
        print(f"  [{el.get('role')}] \"{el.get('name', '')[:35]}\" @ {el.get('center')}")
