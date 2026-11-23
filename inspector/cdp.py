"""
inspector.cdp - Chrome DevTools Protocol (CDP) UI/DOM Inspector for amice.

Provides high-speed DOM inspection and coordinate extraction for Chromium-based
applications that support remote debugging (Brave Browser, Google Chrome, VS Code, etc.).
"""

import json
import urllib.request
from typing import Any, Dict, List, Optional

try:
    import websocket
    HAS_WEBSOCKET = True
except ImportError:
    HAS_WEBSOCKET = False


EXTRACT_ELEMENTS_JS = """
(() => {
    function getAccName(el) {
        if (!el) return '';
        
        // 1. aria-labelledby
        const labelledby = el.getAttribute('aria-labelledby');
        if (labelledby) {
            const parts = labelledby.split(/\\s+/).map(id => {
                const target = document.getElementById(id);
                return target ? (target.innerText || target.textContent || '').trim() : '';
            }).filter(Boolean);
            if (parts.length > 0) return parts.join(' ');
        }

        // 2. aria-label
        const ariaLabel = el.getAttribute('aria-label');
        if (ariaLabel && ariaLabel.trim()) return ariaLabel.trim();

        // 3. Form input value, placeholder, or associated label
        const tag = el.tagName.toLowerCase();
        if (tag === 'input' || tag === 'textarea') {
            const type = (el.getAttribute('type') || '').toLowerCase();
            if (['button', 'submit', 'reset'].includes(type) && el.value && el.value.trim()) {
                return el.value.trim();
            }
            const placeholder = el.getAttribute('placeholder');
            if (placeholder && placeholder.trim()) return placeholder.trim();
            if (el.value && el.value.trim()) return el.value.trim();
            if (el.labels && el.labels.length > 0) {
                const lbl = (el.labels[0].innerText || el.labels[0].textContent || '').trim();
                if (lbl) return lbl;
            }
        }
        if (tag === 'img') {
            const alt = el.getAttribute('alt');
            if (alt && alt.trim()) return alt.trim();
        }

        // 4. title attribute
        const title = el.getAttribute('title');
        if (title && title.trim()) return title.trim();

        // 5. innerText (visible rendered text)
        const inner = (el.innerText || '').trim();
        if (inner) return inner;

        // 6. Child elements with accessible text (icons with <title>, <img alt>, or child [aria-label])
        const childWithAria = el.querySelector('[aria-label]');
        if (childWithAria) {
            const val = (childWithAria.getAttribute('aria-label') || '').trim();
            if (val) return val;
        }
        const childImg = el.querySelector('img[alt]');
        if (childImg) {
            const val = (childImg.getAttribute('alt') || '').trim();
            if (val) return val;
        }
        const svgTitle = el.querySelector('svg title');
        if (svgTitle) {
            const val = (svgTitle.textContent || '').trim();
            if (val) return val;
        }

        // 7. textContent fallback
        const textContent = (el.textContent || '').trim();
        if (textContent) return textContent;

        // 8. Parent fallback (e.g. decorative button/icon inside <summary> or <label>)
        const parentSummary = el.closest('summary');
        if (parentSummary && parentSummary !== el) {
            const st = (parentSummary.getAttribute('title') || parentSummary.innerText || parentSummary.textContent || '').trim();
            if (st) return st;
        }
        const parentLabel = el.closest('label');
        if (parentLabel && parentLabel !== el) {
            const lt = (parentLabel.innerText || parentLabel.textContent || '').trim();
            if (lt) return lt;
        }

        return '';
    }

    const results = [];
    const elements = document.querySelectorAll('*');
    let id = 0;
    for (const el of elements) {
        const tag = el.tagName.toLowerCase();
        
        // Filter pure SVG sub-geometry and inline SVGs wrapped in interactive parents
        if (['path', 'g', 'polygon', 'polyline', 'circle', 'rect', 'line', 'use'].includes(tag)) continue;
        if (tag === 'svg' && (el.closest('button') || el.closest('a') || el.closest('summary'))) continue;

        const rect = el.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) continue;

        // Check visibility
        const style = window.getComputedStyle(el);
        if (style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0') continue;

        const role = el.getAttribute('role') || tag;
        const text = getAccName(el);

        const isInteractive = (
            ['a', 'button', 'input', 'textarea', 'select', 'summary'].includes(tag) ||
            Boolean(el.getAttribute('role')) ||
            Boolean(el.getAttribute('onclick')) ||
            el.tabIndex >= 0 ||
            style.cursor === 'pointer'
        );

        if (isInteractive || (text && text.length > 0 && text.length < 120)) {
            const x = Math.round(rect.left);
            const y = Math.round(rect.top);
            const w = Math.round(rect.width);
            const h = Math.round(rect.height);
            results.push({
                id: id++,
                tag: tag,
                role: role,
                name: text.slice(0, 120),
                bbox: [x, y, w, h],
                center: [Math.round(x + w / 2), Math.round(y + h / 2)]
            });
        }
    }
    return results;
})()
"""


class CdpInspector:
    """
    Connects to an application's Chrome DevTools Protocol port to inspect
    interactive DOM elements.
    """

    def __init__(self, port: Optional[int] = None):
        if not HAS_WEBSOCKET:
            raise RuntimeError("websocket-client library is required for CdpInspector.")

        if not port:
            # Try finding debug_port from active display status
            try:
                from window.display import status
                st = status()
                if st.get("running"):
                    meta = st.get("meta", [{}])[0]
                    port = meta.get("debug_port")
            except Exception:
                pass

        self.port = port or 9222
        self.endpoint = f"http://127.0.0.1:{self.port}"

    def get_targets(self) -> List[Dict[str, Any]]:
        """Fetch list of inspectable targets from CDP /json endpoint."""
        url = f"{self.endpoint}/json"
        req = urllib.request.Request(url, headers={"User-Agent": "amice-cdp"})
        with urllib.request.urlopen(req, timeout=3) as resp:
            return json.loads(resp.read().decode("utf-8"))

    def get_primary_target(self) -> Optional[Dict[str, Any]]:
        """Return the active page target."""
        targets = self.get_targets()
        pages = [t for t in targets if t.get("type") == "page"]
        return pages[0] if pages else (targets[0] if targets else None)

    def evaluate(self, script: str, target_ws_url: Optional[str] = None) -> Any:
        """Execute a JavaScript expression via WebSocket CDP Runtime.evaluate."""
        if not target_ws_url:
            target = self.get_primary_target()
            if not target or not target.get("webSocketDebuggerUrl"):
                raise RuntimeError(f"No inspectable page found on CDP port {self.port}")
            target_ws_url = target["webSocketDebuggerUrl"]

        ws = websocket.create_connection(target_ws_url, timeout=5)
        try:
            req_id = 1
            payload = {
                "id": req_id,
                "method": "Runtime.evaluate",
                "params": {
                    "expression": script,
                    "returnByValue": True,
                    "awaitPromise": True,
                },
            }
            ws.send(json.dumps(payload))
            raw = ws.recv()
            data = json.loads(raw)
            result = data.get("result", {}).get("result", {})
            return result.get("value")
        finally:
            ws.close()

    def dump_ui_tree(self) -> List[Dict[str, Any]]:
        """Return all interactive DOM elements with bounding boxes and centers."""
        data = self.evaluate(EXTRACT_ELEMENTS_JS)
        return data if isinstance(data, list) else []

    def find_elements(self, query: str, role: Optional[str] = None) -> List[Dict[str, Any]]:
        """Find DOM elements matching query text and/or role."""
        elements = self.dump_ui_tree()
        q = query.lower().strip()
        matches = []
        for el in elements:
            name = (el.get("name") or "").lower()
            el_role = (el.get("role") or "").lower()
            el_tag = (el.get("tag") or "").lower()
            if role:
                r_lower = role.lower()
                if r_lower not in el_role and r_lower != el_tag:
                    continue
            if q in name:
                matches.append(el)
        return matches

    def find_element(self, query: str, role: Optional[str] = None) -> Optional[Dict[str, Any]]:
        """Return the best matching DOM element."""
        matches = self.find_elements(query, role=role)
        return matches[0] if matches else None


if __name__ == "__main__":
    import sys

    port = int(sys.argv[1]) if len(sys.argv) > 1 else None
    try:
        cdp = CdpInspector(port=port)
        targets = cdp.get_targets()
        print(f"CDP Targets on port {cdp.port}:", json.dumps(targets, indent=2))
        elements = cdp.dump_ui_tree()
        print(f"Discovered {len(elements)} DOM elements:")
        for el in elements[:20]:
            print(f"  [{el['role']}] \"{el['name'][:40]}\" @ {el['center']}")
    except Exception as e:
        print(f"CDP connection failed: {e}")
