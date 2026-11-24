"""
inspector.unified - Unified Window-Aware UI Inspector for amice.

Dynamically senses active, minimized, and maximized compositor windows via window.wm
and routes text, coordinate, and color/layout inspection cleanly to the optimal engine:
- CdpInspector: for browser/web applications with an exposed CDP port.
- AtspiInspector: universal Linux accessibility inspector for native GTK, Qt, Gecko, and Electron apps.
- Compositor pixel & palette sampler: in-memory ``grim -t ppm -`` extraction merged directly
  alongside element discovery so buttons and window layouts carry resolved hex colors.
"""

import io
import os
import shutil
import subprocess
from typing import Any, Dict, Iterable, List, Optional, Tuple
from inspector.atspi import AtspiInspector

try:
    from PIL import Image
except ImportError:
    Image = None  # type: ignore

RGB = Tuple[int, int, int]


def rgb_to_hex(rgb: RGB) -> str:
    """Format an (r, g, b) tuple as a lowercase #rrggbb hex string."""
    r = max(0, min(255, int(rgb[0])))
    g = max(0, min(255, int(rgb[1])))
    b = max(0, min(255, int(rgb[2])))
    return f"#{r:02x}{g:02x}{b:02x}"


def _is_dark_rgb(rgb: RGB) -> bool:
    return (0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]) < 128.0


def _color_dist_sq(a: RGB, b: RGB) -> int:
    return (a[0] - b[0]) ** 2 + (a[1] - b[1]) ** 2 + (a[2] - b[2]) ** 2


def _hsv_saturation(rgb: RGB) -> float:
    hi = max(rgb)
    if hi <= 0:
        return 0.0
    return (hi - min(rgb)) / float(hi)


def _cluster_pixels(
    pixels: Iterable[RGB],
    step: int = 8,
    merge_dist: int = 24,
    max_colors: int = 8,
) -> List[Tuple[RGB, int]]:
    """Quantize and greedily merge nearby pixel buckets into dominant RGB clusters."""
    buckets: Dict[Tuple[int, int, int], List[int]] = {}
    for r, g, b in pixels:
        key = (r // step, g // step, b // step)
        entry = buckets.get(key)
        if entry is None:
            buckets[key] = [r, g, b, 1]
        else:
            entry[0] += r
            entry[1] += g
            entry[2] += b
            entry[3] += 1

    if not buckets:
        return []

    raw_clusters: List[Tuple[RGB, int]] = []
    for sr, sg, sb, count in buckets.values():
        centroid = (round(sr / count), round(sg / count), round(sb / count))
        raw_clusters.append((centroid, count))

    raw_clusters.sort(key=lambda item: -item[1])

    merged: List[Tuple[RGB, int]] = []
    threshold_sq = merge_dist * merge_dist
    for rgb, count in raw_clusters:
        found_idx = -1
        for i, (m_rgb, _) in enumerate(merged):
            if _color_dist_sq(rgb, m_rgb) <= threshold_sq:
                found_idx = i
                break
        if found_idx >= 0:
            m_rgb, m_count = merged[found_idx]
            merged[found_idx] = (m_rgb, m_count + count)
        else:
            merged.append((rgb, count))

    merged.sort(key=lambda item: -item[1])
    return merged[:max_colors]


def capture_display_image(wayland_socket: Optional[str] = None) -> Optional[Any]:
    """
    Capture the current nested Wayland display into an in-memory PIL RGB Image
    using ``grim -t ppm -`` (no disk writes, no PNG encoding overhead).
    """
    if Image is None:
        return None
    grim_bin = shutil.which("grim")
    if not grim_bin:
        return None

    socket = wayland_socket
    if not socket:
        try:
            from window.display import status
            st = status()
            if st.get("running"):
                socket = st.get("socket")
        except Exception:
            socket = None
    if not socket:
        socket = os.environ.get("WAYLAND_DISPLAY")
    if not socket:
        return None

    env = os.environ.copy()
    env["WAYLAND_DISPLAY"] = socket
    env.setdefault("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}")

    try:
        res = subprocess.run(
            [grim_bin, "-t", "ppm", "-"],
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            check=True,
            timeout=5,
        )
        return Image.open(io.BytesIO(res.stdout)).convert("RGB")
    except Exception:
        return None


def _clamp_bbox(bbox: List[int], width: int, height: int) -> Optional[Tuple[int, int, int, int]]:
    """Convert [x, y, w, h] into clamped crop bounds (x0, y0, x1, y1)."""
    if not isinstance(bbox, (list, tuple)) or len(bbox) != 4:
        return None
    bx, by, bw, bh = (int(bbox[0]), int(bbox[1]), int(bbox[2]), int(bbox[3]))
    if bw <= 0 or bh <= 0:
        return None
    x0 = max(0, bx)
    y0 = max(0, by)
    x1 = min(width, bx + bw)
    y1 = min(height, by + bh)
    if x1 - x0 < 4 or y1 - y0 < 4:
        return None
    return (x0, y0, x1, y1)


def extract_layout_colors(
    image: Any,
    bbox: Optional[List[int]] = None,
    max_palette: int = 6,
) -> Dict[str, Any]:
    """
    Extract overall theme, background, secondary surface, accent, and dominant
    color palette for the target window bbox (or full display when bbox is None).
    """
    if image is None:
        return {}

    img_w, img_h = image.size
    crop_box = _clamp_bbox(bbox, img_w, img_h) if bbox else (0, 0, img_w, img_h)
    if crop_box is None:
        crop_box = (0, 0, img_w, img_h)

    crop = image.crop(crop_box)
    if crop.width > 160 or crop.height > 160:
        crop = crop.copy()
        crop.thumbnail((160, 160))

    pixels = list(crop.getdata())
    total = len(pixels)
    if total == 0:
        return {}

    clusters = _cluster_pixels(pixels, step=8, merge_dist=26, max_colors=max(max_palette, 12))
    if not clusters:
        return {}

    bg_rgb = clusters[0][0]
    theme = "dark" if _is_dark_rgb(bg_rgb) else "light"

    surface_hex: Optional[str] = None
    for rgb, count in clusters[1:]:
        if count / total < 0.01:
            continue
        if _color_dist_sq(rgb, bg_rgb) >= 20 * 20 and _hsv_saturation(rgb) < 0.40:
            surface_hex = rgb_to_hex(rgb)
            break
    if surface_hex is None and len(clusters) > 1 and (clusters[1][1] / total) >= 0.03:
        surface_hex = rgb_to_hex(clusters[1][0])

    accent_hex: Optional[str] = None
    best_accent_score = 0.0
    min_accent_count = max(3, int(total * 0.002))
    for rgb, count in clusters:
        if count < min_accent_count:
            continue
        chroma = max(rgb) - min(rgb)
        sat = _hsv_saturation(rgb)
        if chroma >= 35 and sat >= 0.25:
            score = (count / total) * (0.4 + sat)
            if score > best_accent_score:
                best_accent_score = score
                accent_hex = rgb_to_hex(rgb)

    palette = [
        {"hex": rgb_to_hex(rgb), "ratio": round(count / total, 3)}
        for rgb, count in clusters[:max_palette]
    ]

    result: Dict[str, Any] = {
        "theme": theme,
        "background": rgb_to_hex(bg_rgb),
        "palette": palette,
        "source": "pixel",
    }
    if surface_hex:
        result["surface"] = surface_hex
    if accent_hex:
        result["accent"] = accent_hex
    return result


def sample_element_color(image: Any, bbox: List[int]) -> Optional[Dict[str, Any]]:
    """
    Sample rendered background, foreground text/icon, and border colors for a
    single UI element bounding box [x, y, w, h] in global screen coordinates.
    """
    if image is None:
        return None
    crop_box = _clamp_bbox(bbox, image.width, image.height)
    if crop_box is None:
        return None

    crop = image.crop(crop_box)
    if crop.width > 120 or crop.height > 120:
        crop = crop.copy()
        crop.thumbnail((120, 120))

    cw, ch = crop.size
    raw_pixels = list(crop.getdata())
    if not raw_pixels:
        return None

    mx = min(3, max(1, cw // 8)) if cw >= 8 else 0
    my = min(3, max(1, ch // 8)) if ch >= 8 else 0
    corner = min(6, cw // 6, ch // 6) if (cw >= 16 and ch >= 16) else 0

    interior: List[RGB] = []
    for dy in range(my, ch - my):
        row_offset = dy * cw
        for dx in range(mx, cw - mx):
            if corner:
                near_x = dx < corner or dx >= cw - corner
                near_y = dy < corner or dy >= ch - corner
                if near_x and near_y:
                    continue
            interior.append(raw_pixels[row_offset + dx])

    if not interior:
        interior = raw_pixels

    bg_clusters = _cluster_pixels(interior, step=8, merge_dist=24, max_colors=6)
    if not bg_clusters:
        return None

    bg_rgb = bg_clusters[0][0]
    result: Dict[str, Any] = {
        "background": rgb_to_hex(bg_rgb),
        "theme": "dark" if _is_dark_rgb(bg_rgb) else "light",
        "source": "pixel",
    }

    fx0 = max(mx, cw // 5) if cw >= 16 else mx
    fx1 = min(cw - mx, cw - cw // 5) if cw >= 16 else cw - mx
    fy0 = max(my, ch // 5) if ch >= 16 else my
    fy1 = min(ch - my, ch - ch // 5) if ch >= 16 else ch - my
    center_pixels = [
        raw_pixels[dy * cw + dx]
        for dy in range(fy0, fy1)
        for dx in range(fx0, fx1)
    ] or interior

    contrast_sq = 32 * 32
    fg_pixels = [px for px in center_pixels if _color_dist_sq(px, bg_rgb) >= contrast_sq]
    if len(fg_pixels) >= max(2, int(len(center_pixels) * 0.005)):
        fg_clusters = _cluster_pixels(fg_pixels, step=8, merge_dist=28, max_colors=3)
        if fg_clusters:
            result["foreground"] = rgb_to_hex(fg_clusters[0][0])

    edge_coords = [
        (cw // 2, 0),
        (cw // 2, ch - 1),
        (0, ch // 2),
        (cw - 1, ch // 2),
    ]
    edge_pixels = [raw_pixels[ey * cw + ex] for ex, ey in edge_coords]
    border_clusters = _cluster_pixels(edge_pixels, step=8, merge_dist=20, max_colors=2)
    if border_clusters and _color_dist_sq(border_clusters[0][0], bg_rgb) >= 22 * 22:
        result["border"] = rgb_to_hex(border_clusters[0][0])

    return result


def annotate_elements_and_layout(
    elements: List[Dict[str, Any]],
    window_bbox: Optional[List[int]] = None,
    wayland_socket: Optional[str] = None,
    image: Optional[Any] = None,
    cdp_layout: Optional[Dict[str, Any]] = None,
) -> Dict[str, Any]:
    """
    Annotate inspected elements with rendered/CSS colors and compute layout_colors.
    Preserves exact CDP CSS colors when already present and falls back to compositor
    pixel sampling for native widgets or unresolved backgrounds.
    """
    frame = image if image is not None else capture_display_image(wayland_socket=wayland_socket)

    layout_colors = extract_layout_colors(frame, bbox=window_bbox) if frame is not None else {}
    if cdp_layout:
        merged_layout = dict(layout_colors)
        if cdp_layout.get("background"):
            if merged_layout.get("background") and merged_layout["background"] != cdp_layout["background"]:
                merged_layout["rendered_background"] = merged_layout["background"]
            merged_layout["background"] = cdp_layout["background"]
            merged_layout["css_background"] = cdp_layout["background"]
        if cdp_layout.get("foreground"):
            merged_layout["css_foreground"] = cdp_layout["foreground"]
        if cdp_layout.get("theme"):
            merged_layout["theme"] = cdp_layout["theme"]
        layout_colors = merged_layout

    if frame is None:
        return {"elements": elements, "layout_colors": layout_colors}

    annotated: List[Dict[str, Any]] = []
    for el in elements:
        copy_el = dict(el)
        existing = copy_el.get("colors") if isinstance(copy_el.get("colors"), dict) else None
        bbox = copy_el.get("bbox")
        should_sample = existing is None or not existing.get("background")
        if should_sample and isinstance(bbox, list) and len(bbox) == 4 and copy_el.get("in_viewport", True):
            sampled = sample_element_color(frame, bbox)
            if sampled:
                if existing is None:
                    copy_el["colors"] = sampled
                else:
                    merged = dict(existing)
                    merged["background"] = sampled["background"]
                    merged.setdefault("theme", sampled["theme"])
                    if not merged.get("foreground") and sampled.get("foreground"):
                        merged["foreground"] = sampled["foreground"]
                    copy_el["colors"] = merged
        annotated.append(copy_el)

    return {"elements": annotated, "layout_colors": layout_colors}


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
        include_colors: bool = True,
    ) -> Dict[str, Any]:
        """Inspect UI elements (text, coordinates, and optional colors/layout) with window state context."""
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
        cdp_layout: Optional[Dict[str, Any]] = None
        try:
            if include_colors and not isinstance(insp, AtspiInspector) and hasattr(insp, "find_elements_with_colors"):
                cdp_res = insp.find_elements_with_colors(query=query or "", role=role)
                items = cdp_res.get("elements", [])
                cdp_layout = cdp_res.get("layout") or None
            elif query:
                if isinstance(insp, AtspiInspector):
                    items = insp.find_elements(query, role=role, app_name=eff_app)
                else:
                    items = insp.find_elements(query, role=role, include_colors=include_colors)
            else:
                if isinstance(insp, AtspiInspector):
                    items = insp.dump_ui_tree(app_name=eff_app, interactive_only=interactive_only)
                else:
                    items = insp.dump_ui_tree(include_colors=include_colors)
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

        out: Dict[str, Any] = {
            "ok": True,
            "elements": items,
            "window": win,
            "active_window": ctx.get("active_window"),
            "minimized": False,
        }
        if include_colors:
            win_bbox = (
                win.get("bbox")
                if win and isinstance(win.get("bbox"), list) and len(win["bbox"]) == 4
                else None
            )
            color_res = annotate_elements_and_layout(
                items,
                window_bbox=win_bbox,
                cdp_layout=cdp_layout,
            )
            out["elements"] = color_res.get("elements", items)
            layout = color_res.get("layout_colors", {})
            if win and win.get("occluded") and isinstance(layout, dict):
                layout = dict(layout)
                layout["occluded"] = True
            out["layout_colors"] = layout
        return out

    def inspect_elements(
        self,
        app_name: Optional[str] = None,
        interactive_only: bool = True,
        in_viewport_only: bool = False,
        include_colors: bool = True,
    ) -> List[Dict[str, Any]]:
        """Extract interactive UI elements with text, coordinates, and optional colors."""
        res = self.inspect_with_context(
            app_name=app_name,
            interactive_only=interactive_only,
            in_viewport_only=in_viewport_only,
            include_colors=include_colors,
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
        include_colors: bool = True,
    ) -> Optional[Dict[str, Any]]:
        """Find best matching element by text and optional role, including coordinates and colors."""
        matches = self.find_elements(
            query,
            role=role,
            app_name=app_name,
            include_colors=include_colors,
        )
        return matches[0] if matches else None

    def find_elements(
        self,
        query: str,
        role: Optional[str] = None,
        app_name: Optional[str] = None,
        include_colors: bool = True,
    ) -> List[Dict[str, Any]]:
        """Find all matching elements by text and optional role, with coordinates and colors."""
        res = self.inspect_with_context(
            app_name=app_name,
            query=query,
            role=role,
            include_colors=include_colors,
        )
        return res.get("elements", [])


if __name__ == "__main__":
    inspector = UnifiedInspector()
    elements = inspector.inspect_elements()
    print(f"Unified Inspector discovered {len(elements)} elements:")
    for el in elements[:20]:
        print(f"  [{el.get('role')}] \"{el.get('name', '')[:35]}\" @ {el.get('center')}")
