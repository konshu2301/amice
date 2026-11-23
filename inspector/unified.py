"""
inspector.unified - Unified UI Inspector interface for amice.

Dynamically routes inspection queries to the appropriate engine:
- CdpInspector: for Chromium/browser apps with an exposed CDP port.
- AtspiInspector: universal Linux accessibility inspector for all apps (Claude Desktop,
  Antigravity IDE, Cline, native GTK/Qt applications).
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

    def _get_active_meta(self) -> Dict[str, Any]:
        try:
            from window.display import status
            st = status()
            if st.get("running") and st.get("meta"):
                return st["meta"][0]
        except Exception:
            pass
        return {}

    def get_inspector(self):
        meta = self._get_active_meta()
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
    ) -> List[Dict[str, Any]]:
        """Extract all interactive UI elements from the active application."""
        insp = self.get_inspector()
        if hasattr(insp, "dump_ui_tree"):
            try:
                if isinstance(insp, AtspiInspector):
                    return insp.dump_ui_tree(app_name=app_name, interactive_only=interactive_only)
                return insp.dump_ui_tree()
            except Exception:
                # Graceful fallback to AT-SPI if CDP fails (e.g. 403, disconnected)
                if not self._atspi:
                    self._atspi = AtspiInspector()
                return self._atspi.dump_ui_tree(app_name=app_name, interactive_only=interactive_only)
        return []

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
        insp = self.get_inspector()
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
