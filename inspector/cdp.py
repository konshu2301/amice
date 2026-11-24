"""
inspector.cdp - Chrome DevTools Protocol (CDP) UI/DOM Inspector for amice.

Provides high-speed DOM inspection and coordinate extraction for web and
browser applications that expose a remote debugging port.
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

        // 9. Hyperlink context fallback (e.g. image thumbnails inside search result cards or logo links)
        if (tag === 'a') {
            const card = el.closest('.snippet, [data-type], .video-card, article, section, .infobox');
            if (card) {
                const heading = card.querySelector('h1, h2, h3, h4, .title');
                if (heading && heading.innerText.trim()) {
                    return heading.innerText.trim() + ' (Thumbnail)';
                }
            }
            if (el.href) {
                try {
                    const u = new URL(el.href);
                    if (u.pathname === '/' || (el.className && el.className.includes('logo'))) {
                        return 'Logo';
                    }
                } catch(e) {}
            }
        }

        return '';
    }

    const textTags = new Set(['p', 'h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'blockquote', 'pre', 'code', 'figcaption', 'li', 'td', 'th', 'dt', 'dd', 'cite', 'caption', 'label']);
    const blockTags = new Set(['div', 'p', 'section', 'article', 'main', 'header', 'footer', 'ul', 'ol', 'form', 'table', 'details']);

    const results = [];
    const elements = document.querySelectorAll('*');
    let id = 0;
    const vh = window.innerHeight || document.documentElement.clientHeight;
    const vw = window.innerWidth || document.documentElement.clientWidth;

    for (const el of elements) {
        const tag = el.tagName.toLowerCase();
        if (['script', 'style', 'noscript', 'svg', 'path', 'g', 'polygon', 'polyline', 'circle', 'rect', 'line', 'use'].includes(tag)) continue;
        if (tag === 'svg' && (el.closest('button') || el.closest('a') || el.closest('summary'))) continue;

        const rect = el.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) continue;

        // Check visibility
        const style = window.getComputedStyle(el);
        if (style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0') continue;

        const text = getAccName(el);

        // Skip anonymous styling wrappers inside interactive parents
        const interactiveAncestor = el.closest('button, a, summary');
        if (interactiveAncestor && interactiveAncestor !== el) {
            if (!el.getAttribute('role') && !text) continue;
        }

        const isInteractive = (
            ['a', 'button', 'input', 'textarea', 'select', 'summary'].includes(tag) ||
            Boolean(el.getAttribute('role')) ||
            Boolean(el.getAttribute('onclick')) ||
            el.tabIndex >= 0 ||
            style.cursor === 'pointer'
        );

        const isTextTag = textTags.has(tag);
        const hasBlockChildren = Array.from(el.children).some(c => blockTags.has(c.tagName.toLowerCase()));
        const isContentBlock = isTextTag || (!hasBlockChildren && (tag === 'div' || tag === 'span' || tag === 'strong' || tag === 'em'));

        if (isInteractive || (isContentBlock && text.length > 0)) {
            const x = Math.round(rect.left);
            const y = Math.round(rect.top);
            const w = Math.round(rect.width);
            const h = Math.round(rect.height);
            const inViewport = (rect.bottom > 0 && rect.right > 0 && rect.top < vh && rect.left < vw);

            let role = el.getAttribute('role') || tag;
            if (!isInteractive && isContentBlock) {
                if (tag === 'p') role = 'paragraph';
                else if (tag.startsWith('h') && tag.length === 2) role = 'heading';
                else if (tag === 'li') role = 'listitem';
                else if (!el.getAttribute('role')) role = 'text';
            }

            try {
                el.setAttribute('data-amice-id', String(id));
            } catch(e) {}

            const item = {
                id: id++,
                tag: tag,
                role: role,
                name: text.slice(0, 300),
                bbox: [x, y, w, h],
                center: [Math.round(x + w / 2), Math.round(y + h / 2)],
                in_viewport: inViewport
            };
            if (/*__INCLUDE_COLORS__*/false) {
                item.colors = _extractCssColors(el, style);
            }
            results.push(item);
        }
    }
    if (/*__WITH_LAYOUT__*/false) {
        return { elements: results, layout: _extractLayoutColors() };
    }
    return results;

    function _extractLayoutColors() {
        const htmlSt = window.getComputedStyle(document.documentElement);
        const body = document.body || document.documentElement;
        const bodySt = window.getComputedStyle(body);
        let bg = [255, 255, 255];
        const hBg = _parseRgba(htmlSt.backgroundColor);
        if (hBg) bg = _blendOver(hBg, bg);
        if (body !== document.documentElement) {
            const bBg = _parseRgba(bodySt.backgroundColor);
            if (bBg) bg = _blendOver(bBg, bg);
        }
        const fg = _parseRgba(bodySt.color);
        const lum = 0.2126 * bg[0] + 0.7152 * bg[1] + 0.0722 * bg[2];
        const out = {
            background: _toHex(bg[0], bg[1], bg[2]),
            theme: lum < 128 ? 'dark' : 'light',
            source: 'cdp'
        };
        if (fg) {
            const fgRgb = _blendOver(fg, bg);
            out.foreground = _toHex(fgRgb[0], fgRgb[1], fgRgb[2]);
        }
        return out;
    }

    function _parseRgba(css) {
        if (!css || css === 'transparent' || css === 'none') return null;
        const m = css.match(/rgba?\\(\\s*([\\d.]+)[\\s,]+([\\d.]+)[\\s,]+([\\d.]+)(?:\\s*[,/]\\s*([\\d.]+%?))?\\s*\\)/i);
        if (!m) return null;
        let a = 1.0;
        if (m[4] !== undefined) {
            a = m[4].endsWith('%') ? parseFloat(m[4]) / 100.0 : parseFloat(m[4]);
        }
        if (isNaN(a) || a <= 0.01) return null;
        return [Math.round(parseFloat(m[1])), Math.round(parseFloat(m[2])), Math.round(parseFloat(m[3])), a];
    }

    function _toHex(r, g, b) {
        return '#' + [r, g, b].map(v => Math.max(0, Math.min(255, Math.round(v))).toString(16).padStart(2, '0')).join('');
    }

    function _blendOver(fg, bg) {
        const a = fg[3];
        if (a >= 0.99) return [fg[0], fg[1], fg[2]];
        return [
            Math.round(fg[0] * a + bg[0] * (1 - a)),
            Math.round(fg[1] * a + bg[1] * (1 - a)),
            Math.round(fg[2] * a + bg[2] * (1 - a))
        ];
    }

    function _extractCssColors(node, elStyle) {
        const layers = [];
        let cur = node;
        for (let depth = 0; depth < 32 && cur; depth++) {
            const st = (cur === node) ? elStyle : window.getComputedStyle(cur);
            const rgba = _parseRgba(st.backgroundColor);
            if (rgba) {
                layers.push(rgba);
                if (rgba[3] >= 0.99) break;
            }
            cur = cur.parentElement;
        }

        let bgRgb = [255, 255, 255];
        if (layers.length > 0) {
            let startIdx = layers.length - 1;
            if (layers[startIdx][3] >= 0.99) {
                bgRgb = [layers[startIdx][0], layers[startIdx][1], layers[startIdx][2]];
                startIdx--;
            }
            for (let k = startIdx; k >= 0; k--) {
                bgRgb = _blendOver(layers[k], bgRgb);
            }
        }

        const bgImg = elStyle.backgroundImage;
        const hasGradient = Boolean(bgImg && bgImg !== 'none' && bgImg.indexOf('gradient(') !== -1);
        const gradientStops = [];
        let firstGradientRgb = null;
        if (hasGradient) {
            const re = /rgba?\\([^)]+\\)/gi;
            let gm;
            while ((gm = re.exec(bgImg)) !== null && gradientStops.length < 4) {
                const gr = _parseRgba(gm[0]);
                if (gr) {
                    if (!firstGradientRgb) firstGradientRgb = _blendOver(gr, bgRgb);
                    const hex = _toHex(gr[0], gr[1], gr[2]);
                    if (gradientStops.indexOf(hex) === -1) gradientStops.push(hex);
                }
            }
        }

        const selfBg = _parseRgba(elStyle.backgroundColor);
        if (!selfBg && firstGradientRgb) {
            bgRgb = firstGradientRgb;
        }

        const out = {
            background: _toHex(bgRgb[0], bgRgb[1], bgRgb[2]),
            theme: (0.2126 * bgRgb[0] + 0.7152 * bgRgb[1] + 0.0722 * bgRgb[2]) < 128 ? 'dark' : 'light',
            source: 'cdp'
        };

        const fgRgba = _parseRgba(elStyle.color);
        if (fgRgba) {
            const fgRgb = _blendOver(fgRgba, bgRgb);
            out.foreground = _toHex(fgRgb[0], fgRgb[1], fgRgb[2]);
        }

        const bw = parseFloat(elStyle.borderTopWidth || '0');
        if (bw > 0 && elStyle.borderTopStyle !== 'none') {
            const brRgba = _parseRgba(elStyle.borderTopColor);
            if (brRgba) {
                const brRgb = _blendOver(brRgba, bgRgb);
                out.border = _toHex(brRgb[0], brRgb[1], brRgb[2]);
            }
        }

        if (gradientStops.length > 0) {
            out.gradient = gradientStops;
            out.has_gradient = true;
        } else if (bgImg && bgImg !== 'none') {
            out.has_gradient = true;
        }
        return out;
    }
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
                    for meta in reversed(st.get("meta") or []):
                        if isinstance(meta, dict) and meta.get("debug_port"):
                            port = meta["debug_port"]
                            break
            except Exception:
                pass

        self.port = port or 9222
        self.endpoint = f"http://127.0.0.1:{self.port}"
        self._active_target_id: Optional[str] = None

    def get_targets(self) -> List[Dict[str, Any]]:
        """Fetch list of inspectable targets from CDP /json endpoint."""
        url = f"{self.endpoint}/json"
        req = urllib.request.Request(url, headers={"User-Agent": "amice-cdp"})
        with urllib.request.urlopen(req, timeout=3) as resp:
            return json.loads(resp.read().decode("utf-8"))

    def list_tabs(self) -> List[Dict[str, Any]]:
        """Return list of active browser tabs."""
        targets = self.get_targets()
        pages = [t for t in targets if t.get("type") == "page"]
        return [
            {
                "id": p.get("id"),
                "title": p.get("title", ""),
                "url": p.get("url", ""),
                "active": p.get("id") == self._active_target_id if self._active_target_id else idx == 0,
            }
            for idx, p in enumerate(pages)
        ]

    def get_primary_target(self) -> Optional[Dict[str, Any]]:
        """Return the active page target (or selected tab if active)."""
        targets = self.get_targets()
        pages = [t for t in targets if t.get("type") == "page"]
        if not pages:
            return targets[0] if targets else None

        if self._active_target_id:
            for p in pages:
                if p.get("id") == self._active_target_id:
                    return p

        return pages[0]

    def switch_tab(self, target_id: str) -> bool:
        """Activate a browser tab by its target id."""
        try:
            url = f"{self.endpoint}/json/activate/{target_id}"
            req = urllib.request.Request(url, headers={"User-Agent": "amice-cdp"})
            with urllib.request.urlopen(req, timeout=3) as resp:
                self._active_target_id = target_id
                return True
        except Exception:
            return False

    def new_tab(self, url: str = "about:blank") -> Dict[str, Any]:
        """Open a new browser tab with given URL."""
        import urllib.parse
        target_url = f"{self.endpoint}/json/new?{urllib.parse.quote(url)}"
        req = urllib.request.Request(target_url, headers={"User-Agent": "amice-cdp"}, method="PUT")
        with urllib.request.urlopen(req, timeout=3) as resp:
            tab = json.loads(resp.read().decode("utf-8"))
            if tab.get("id"):
                self._active_target_id = tab["id"]
            return tab

    def close_tab(self, target_id: Optional[str] = None) -> bool:
        """Close specified tab (or active tab)."""
        tid = target_id or self._active_target_id
        if not tid:
            primary = self.get_primary_target()
            tid = primary.get("id") if primary else None
        if not tid:
            return False
        try:
            url = f"{self.endpoint}/json/close/{tid}"
            req = urllib.request.Request(url, headers={"User-Agent": "amice-cdp"})
            with urllib.request.urlopen(req, timeout=3) as resp:
                if self._active_target_id == tid:
                    self._active_target_id = None
                return True
        except Exception:
            return False

    def scroll_into_view(self, element_id: int) -> Optional[List[int]]:
        """Scroll DOM element into the center of the viewport and return updated center [cx, cy]."""
        script = f"""
        (() => {{
            const el = document.querySelector('[data-amice-id="{element_id}"]');
            if (el) {{
                el.scrollIntoView({{behavior: 'instant', block: 'center', inline: 'center'}});
                const r = el.getBoundingClientRect();
                return [Math.round(r.left + r.width / 2), Math.round(r.top + r.height / 2)];
            }}
            return null;
        }})()
        """
        try:
            new_center = self.evaluate(script)
            return new_center if isinstance(new_center, list) and len(new_center) == 2 else None
        except Exception:
            return None

    def navigate(self, url: str) -> bool:
        """Navigate active page to URL."""
        try:
            self.evaluate(f"window.location.href = {json.dumps(url)};")
            return True
        except Exception:
            return False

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

    def dump_ui_with_colors(self, include_colors: bool = True) -> Dict[str, Any]:
        """Return interactive DOM elements and computed page layout colors in one CDP call."""
        script = EXTRACT_ELEMENTS_JS.replace("/*__WITH_LAYOUT__*/false", "true", 1)
        if include_colors:
            script = script.replace("/*__INCLUDE_COLORS__*/false", "true", 1)
        data = self.evaluate(script)
        if isinstance(data, dict):
            return {
                "elements": data.get("elements") if isinstance(data.get("elements"), list) else [],
                "layout": data.get("layout") if isinstance(data.get("layout"), dict) else {},
            }
        return {"elements": [], "layout": {}}

    def get_layout_colors(self) -> Dict[str, Any]:
        """Extract computed CSS background, foreground, and theme for the active page."""
        try:
            return self.dump_ui_with_colors(include_colors=False).get("layout", {})
        except Exception:
            return {}

    def dump_ui_tree(self, include_colors: bool = True) -> List[Dict[str, Any]]:
        """Return all interactive DOM elements with bounding boxes, centers, and optional CSS colors."""
        script = EXTRACT_ELEMENTS_JS
        if include_colors:
            script = script.replace("/*__INCLUDE_COLORS__*/false", "true", 1)
        data = self.evaluate(script)
        return data if isinstance(data, list) else []

    def _filter_and_rank(
        self,
        elements: List[Dict[str, Any]],
        query: str,
        role: Optional[str] = None,
    ) -> List[Dict[str, Any]]:
        """Filter and rank extracted DOM elements by query text, role, and control priority."""
        q = query.lower().strip()
        
        primary_tags = {"button", "a", "input", "textarea", "select", "summary"}
        primary_roles = {"button", "link", "tab", "menuitem", "checkbox", "radio", "textbox", "searchbox"}
        container_tags = {"header", "section", "nav", "form", "footer", "ul", "ol", "div", "body", "main"}

        scored = []
        for el in elements:
            name = (el.get("name") or "").lower()
            el_role = (el.get("role") or "").lower()
            el_tag = (el.get("tag") or "").lower()

            if role:
                r_lower = role.lower()
                if r_lower not in el_role and r_lower != el_tag:
                    continue

            if q and q not in name:
                continue

            score = 0
            if q:
                # Exact name match gets highest priority
                if name == q:
                    score += 100
                elif name.startswith(q):
                    score += 40

                # Penality for long text blobs when searching short queries
                diff = max(0, len(name) - len(q))
                score -= min(30, diff // 2)

            # Control type priority: primary clickable controls rank above generic containers
            if el_tag in primary_tags or el_role in primary_roles:
                score += 50
            elif el_tag in ("div", "span") and (el_role in primary_roles or el.get("role")):
                score += 30
            elif el_tag in container_tags:
                score -= 30

            # Favor currently visible on-screen elements
            if el.get("in_viewport"):
                score += 20

            # Favor compact clickable bounding boxes over page-wide banners
            w, h = el.get("bbox", [0, 0, 0, 0])[2], el.get("bbox", [0, 0, 0, 0])[3]
            if w > 0 and h > 0:
                if w * h < 40000:
                    score += 10
                elif w * h > 200000:
                    score -= 20

            scored.append((score, el))

        scored.sort(key=lambda x: -x[0])
        return [el for score, el in scored]

    def find_elements(
        self,
        query: str,
        role: Optional[str] = None,
        include_colors: bool = True,
    ) -> List[Dict[str, Any]]:
        """Find DOM elements matching query text and/or role, ranked by specificity and control priority."""
        elements = self.dump_ui_tree(include_colors=include_colors)
        return self._filter_and_rank(elements, query=query, role=role)

    def find_elements_with_colors(
        self,
        query: str = "",
        role: Optional[str] = None,
    ) -> Dict[str, Any]:
        """Find matching DOM elements (or all when query empty) alongside computed page layout colors."""
        payload = self.dump_ui_with_colors(include_colors=True)
        elements = payload.get("elements", [])
        if query or role:
            elements = self._filter_and_rank(elements, query=query, role=role)
        return {"elements": elements, "layout": payload.get("layout", {})}

    def find_element(
        self,
        query: str,
        role: Optional[str] = None,
        include_colors: bool = True,
    ) -> Optional[Dict[str, Any]]:
        """Return the best matching DOM element."""
        matches = self.find_elements(query, role=role, include_colors=include_colors)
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
