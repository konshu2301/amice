"""
window.wm - Compositor-level Multi-Window Manager & State Sensor for amice.

Interfaces with wlroots foreign-toplevel management via bin/amice-toplevel
(under labwc) and correlates live compositor states (minimized, maximized,
activated, fullscreen) with launcher metadata and AT-SPI2 geometry.
"""

import json
import os
import re
import subprocess
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple


PROJECT_ROOT = Path(__file__).resolve().parent.parent
RUST_AMICE_BIN = PROJECT_ROOT / "bin" / "amice"
TOPLEVEL_BIN = PROJECT_ROOT / "bin" / "amice-toplevel"

# Server-side titlebar height configured in generated labwc themerc-override
LABWC_TITLEBAR_HEIGHT = 26

SUPPORTED_ACTIONS = {
    "minimize",
    "unminimize",
    "maximize",
    "unmaximize",
    "restore",
    "fullscreen",
    "unfullscreen",
    "focus",
    "activate",
    "close",
    "minimize_all",
    "minimize-all",
    "toggle_minimize",
    "toggle_maximize",
}


def _display_status() -> Dict[str, Any]:
    """Read live display state cleanly."""
    from window.display import status
    return status()


def _toplevel_env(wayland_socket: Optional[str] = None) -> Tuple[Optional[str], Dict[str, str], Dict[str, Any]]:
    st = _display_status()
    sock = wayland_socket or (st.get("socket") if st.get("running") else None) or os.environ.get("WAYLAND_DISPLAY")
    env = os.environ.copy()
    if sock:
        env["WAYLAND_DISPLAY"] = sock
    return sock, env, st


def run_toplevel_ctl(
    action: str = "list",
    selector: str = "",
    wayland_socket: Optional[str] = None,
) -> Dict[str, Any]:
    """Execute native bin/amice toplevel (or fallback bin/amice-toplevel) and return JSON snapshot."""
    if RUST_AMICE_BIN.exists():
        cmd = [str(RUST_AMICE_BIN), "toplevel", action]
    elif TOPLEVEL_BIN.exists():
        cmd = [str(TOPLEVEL_BIN), action]
    else:
        return {"ok": False, "supported": False, "error": "bin/amice or bin/amice-toplevel binary not built"}

    sock, env, _ = _toplevel_env(wayland_socket)
    if not sock:
        return {"ok": False, "supported": False, "error": "Display is not running"}

    if selector:
        cmd.append(selector)

    try:
        r = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=5)
        raw = r.stdout.strip()
        if not raw:
            return {"ok": False, "supported": False, "error": r.stderr.strip() or "No output from amice-toplevel"}
        data = json.loads(raw)
        err = data.get("error", "")
        if not data.get("ok") and "zwlr_foreign_toplevel_manager_v1" in err:
            data["supported"] = False
        else:
            data.setdefault("supported", True)
        return data
    except Exception as e:
        return {"ok": False, "supported": False, "error": str(e)}


def is_toplevel_supported(wayland_socket: Optional[str] = None) -> bool:
    """Return True if the active compositor supports zwlr_foreign_toplevel_manager_v1."""
    res = run_toplevel_ctl("list", wayland_socket=wayland_socket)
    return bool(res.get("supported") and res.get("ok"))


_VENDOR_TOKENS = frozenset({"org", "com", "net", "io", "gnome", "kde", "xfce", "gtk", "app", "desktop", "snap"})


def _match_meta_for_window(win: Dict[str, Any], metas: List[Dict[str, Any]]) -> Dict[str, Any]:
    """Match a Wayland toplevel window against recorded launcher metadata cleanly."""
    app_id = (win.get("app_id") or "").lower()
    title = (win.get("title") or "").lower()
    if not metas:
        return {}

    id_tokens = {t for t in re.split(r"[-_.]+", app_id) if len(t) >= 3 and t not in _VENDOR_TOKENS}
    title_tokens = {t for t in re.split(r"[\s\-_.:]+", title) if len(t) >= 3 and t not in _VENDOR_TOKENS}

    best_score = 0
    best_meta: Dict[str, Any] = {}
    for m in reversed(metas):
        if not isinstance(m, dict):
            continue
        app_name = (m.get("app") or "").lower()
        if not app_name or app_name == "python3":
            continue
        app_tokens = [t for t in re.split(r"[-_.]+", app_name) if len(t) >= 3 and t not in _VENDOR_TOKENS]
        distinctive = app_tokens[-1] if app_tokens else app_name

        score = 0
        if app_id == app_name:
            score = 100
        elif app_id and (app_name in app_id or app_id in app_name):
            score = 80
        elif id_tokens and any(t in id_tokens for t in app_tokens):
            score = 65
        elif distinctive and len(distinctive) >= 3 and distinctive in app_id:
            score = 55
        elif title_tokens and any(t in title_tokens for t in app_tokens):
            score = 40
        if score > best_score:
            best_score = score
            best_meta = m
    return best_meta


def _get_atspi_frames() -> List[Dict[str, Any]]:
    """Fetch top-level window sizes and decoration hints via AT-SPI."""
    try:
        from inspector.atspi import AtspiInspector
        insp = AtspiInspector()
        return insp.list_window_frames()
    except Exception:
        return []


def _match_atspi_frame(win: Dict[str, Any], frames: List[Dict[str, Any]]) -> Optional[Dict[str, Any]]:
    """Find corresponding AT-SPI frame info for client size and CSD/SSD detection."""
    if not frames:
        return None
    title = (win.get("title") or "").lower()
    app_id = (win.get("app_id") or "").lower()
    meta_app = (win.get("app") or "").lower()

    # Exact title match first
    for fr in frames:
        if title and (fr.get("title") or "").lower() == title:
            return fr
    # Substring title or app match
    for fr in frames:
        ftitle = (fr.get("title") or "").lower()
        fapp = (fr.get("app_name") or "").lower()
        if title and ftitle and (ftitle in title or title in ftitle):
            return fr
        if meta_app and fapp and (meta_app in fapp or fapp in meta_app):
            return fr
        if app_id and fapp and (fapp in app_id or app_id in fapp):
            return fr
    return None


def estimate_window_bbox(
    win: Dict[str, Any],
    output_size: Tuple[int, int],
    client_size: Optional[Tuple[int, int]] = None,
    has_ssd: bool = False,
) -> List[int]:
    """
    Compute global screen [x, y, w, h] for a window under labwc
    (<placement><policy>center</policy></placement> and <maximizedDecoration>none</maximizedDecoration>).
    """
    out_w, out_h = output_size
    if out_w <= 0 or out_h <= 0:
        out_w, out_h = 1280, 720

    if win.get("minimized"):
        return [0, 0, 0, 0]
    if win.get("maximized") or win.get("fullscreen"):
        return [0, 0, out_w, out_h]

    if client_size and client_size[0] > 0 and client_size[1] > 0:
        cw, ch = client_size
        if cw < out_w or ch < out_h:
            ox = max(0, (out_w - cw) // 2)
            # Server-side titlebar adds height above client area when centered by compositor
            ssd_offset = LABWC_TITLEBAR_HEIGHT if has_ssd else 0
            oy = max(0, (out_h - ch + ssd_offset) // 2)
            return [ox, oy, cw, ch]

    return [0, 0, out_w, out_h]


def _enrich_window(
    raw_win: Dict[str, Any],
    metas: List[Dict[str, Any]],
    frames: List[Dict[str, Any]],
    output_size: Tuple[int, int],
) -> Dict[str, Any]:
    w = dict(raw_win)
    meta = _match_meta_for_window(w, metas)
    raw_app_id = w.get("app_id") or ""
    id_parts = raw_app_id.split("_")
    fallback_app = id_parts[0] if len(id_parts) == 2 and id_parts[0] == id_parts[1] else raw_app_id
    w["app"] = meta.get("app") or fallback_app or w.get("title") or "app"
    w["runtime"] = meta.get("runtime")
    w["debug_protocol"] = meta.get("debug_protocol")
    w["debug_port"] = meta.get("debug_port")
    w["profile_dir"] = meta.get("profile_dir")

    frame = _match_atspi_frame(w, frames)
    client_size = tuple(frame["size"]) if frame and frame.get("size") else None
    has_ssd = bool(frame.get("has_ssd", False)) if frame else False
    w["client_size"] = list(client_size) if client_size else None
    w["has_ssd"] = has_ssd
    w["visible"] = not bool(w.get("minimized"))
    w["bbox"] = estimate_window_bbox(w, output_size, client_size=client_size, has_ssd=has_ssd)
    return w


def list_windows(wayland_socket: Optional[str] = None, include_atspi: bool = True) -> Dict[str, Any]:
    """
    Return full list of active/minimized/maximized windows with compositor states
    and launcher metadata correlation.
    """
    st = _display_status()
    if not st.get("running"):
        return {
            "ok": False,
            "running": False,
            "multiwindow_supported": False,
            "error": "Display is not running",
            "windows": [],
        }

    compositor = st.get("compositor", "cage")
    metas = st.get("meta") or []
    res = run_toplevel_ctl("list", wayland_socket=wayland_socket or st.get("socket"))

    if not res.get("supported") or not res.get("ok"):
        # Fallback for cage: infer active frames from AT-SPI only
        frames = _get_atspi_frames() if include_atspi else []
        fallback_wins = []
        for idx, fr in enumerate(frames):
            st_set = set(fr.get("states") or [])
            fallback_wins.append({
                "id": idx,
                "app_id": fr.get("app_name", ""),
                "title": fr.get("title", ""),
                "app": fr.get("app_name", ""),
                "maximized": True,
                "minimized": False,
                "activated": "active" in st_set,
                "fullscreen": False,
                "visible": True,
                "occluded": "active" not in st_set and len(frames) > 1,
                "bbox": list(fr.get("bbox") or [0, 0, 1280, 720]),
                "client_size": list(fr.get("size") or [1280, 720]),
            })
        active_win = next((w for w in fallback_wins if w.get("activated")), None)
        return {
            "ok": True,
            "running": True,
            "compositor": compositor,
            "multiwindow_supported": False,
            "warning": res.get("error", "Compositor does not support foreign toplevel management"),
            "output": {"width": 1280, "height": 720},
            "count": len(fallback_wins),
            "minimized_count": 0,
            "maximized_count": len(fallback_wins),
            "active_window": active_win,
            "windows": fallback_wins,
        }

    outputs = res.get("outputs") or [{"width": 1280, "height": 720}]
    out_w = outputs[0].get("width", 1280) or 1280
    out_h = outputs[0].get("height", 720) or 720
    frames = _get_atspi_frames() if include_atspi else []

    windows = [
        _enrich_window(raw_w, metas, frames, (out_w, out_h))
        for raw_w in (res.get("windows") or [])
    ]

    active_win = next((w for w in windows if w.get("activated")), None)
    active_covers_screen = bool(active_win and (active_win.get("maximized") or active_win.get("fullscreen")))
    for w in windows:
        w["occluded"] = bool(not w.get("minimized") and not w.get("activated") and active_covers_screen)

    return {
        "ok": True,
        "running": True,
        "compositor": compositor,
        "multiwindow_supported": True,
        "output": {"width": out_w, "height": out_h},
        "count": len(windows),
        "minimized_count": sum(1 for w in windows if w.get("minimized")),
        "maximized_count": sum(1 for w in windows if w.get("maximized")),
        "active_window": active_win,
        "windows": windows,
    }


def get_active_window(wayland_socket: Optional[str] = None, include_atspi: bool = True) -> Optional[Dict[str, Any]]:
    """Return the currently activated (focused) compositor window, if any."""
    info = list_windows(wayland_socket=wayland_socket, include_atspi=include_atspi)
    return info.get("active_window")


def find_window(
    query: Optional[str] = None,
    window_id: Optional[int] = None,
    app: Optional[str] = None,
    windows: Optional[List[Dict[str, Any]]] = None,
) -> Optional[Dict[str, Any]]:
    """Find best matching window by numeric ID, app identifier, or title substring."""
    win_list = windows if windows is not None else list_windows(include_atspi=False).get("windows", [])
    if not win_list:
        return None

    if window_id is not None:
        for w in win_list:
            if w.get("id") == window_id:
                return w
        return None

    needle = (query or app or "").strip().lower()
    if not needle:
        # Default to active window, or first non-minimized, or first window
        return (
            next((w for w in win_list if w.get("activated")), None)
            or next((w for w in win_list if not w.get("minimized")), None)
            or win_list[0]
        )

    best_score = 0
    best_win = None
    for w in win_list:
        app_id = (w.get("app_id") or "").lower()
        app_name = (w.get("app") or "").lower()
        title = (w.get("title") or "").lower()
        score = 0
        if needle == app_id or needle == app_name or needle == title:
            score = 100
        elif needle in app_name or needle in app_id:
            score = 80
        elif needle in title:
            score = 60
        if score > 0:
            if w.get("parent_id", -1) == -1:
                score += 10
            if w.get("activated"):
                score += 5
            if score > best_score:
                best_score = score
                best_win = w
    return best_win


def window_action(
    action: str,
    window: Optional[str] = None,
    window_id: Optional[int] = None,
    app: Optional[str] = None,
    wayland_socket: Optional[str] = None,
    include_atspi: bool = True,
) -> Dict[str, Any]:
    """
    Execute a window management action on a target window (or active window if omitted):
    minimize, unminimize, maximize, unmaximize, restore, fullscreen, unfullscreen,
    focus, activate, close, minimize_all, toggle_minimize, toggle_maximize.
    """
    act = (action or "").strip().lower()
    if act not in SUPPORTED_ACTIONS:
        return {
            "ok": False,
            "error": f"Unknown window action '{action}'. Valid: {sorted(SUPPORTED_ACTIONS)}",
        }

    snap = list_windows(wayland_socket=wayland_socket, include_atspi=False)
    if not snap.get("ok"):
        return snap
    if not snap.get("multiwindow_supported"):
        return {
            "ok": False,
            "multiwindow_supported": False,
            "compositor": snap.get("compositor"),
            "error": snap.get("warning") or "Active compositor does not support window minimize/maximize",
        }

    sock = _display_status().get("socket") if not wayland_socket else wayland_socket

    if act in ("minimize_all", "minimize-all"):
        res = run_toplevel_ctl("minimize-all", wayland_socket=sock)
        updated = list_windows(wayland_socket=sock, include_atspi=include_atspi)
        return {
            "ok": bool(res.get("ok")),
            "action": "minimize_all",
            "affected_ids": res.get("affected_ids", []),
            "count": updated.get("count", 0),
            "minimized_count": updated.get("minimized_count", 0),
            "windows": updated.get("windows", []),
        }

    win_list = snap.get("windows") or []
    target = find_window(query=window, window_id=window_id, app=app, windows=win_list)
    if not target:
        desc = f"id={window_id}" if window_id is not None else (window or app or "active window")
        return {"ok": False, "error": f"No matching window found for '{desc}'", "windows": win_list}

    resolved_act = act
    if act == "toggle_minimize":
        resolved_act = "unminimize" if target.get("minimized") else "minimize"
    elif act == "toggle_maximize":
        resolved_act = "unmaximize" if target.get("maximized") else "maximize"

    ctl_res = run_toplevel_ctl(resolved_act, selector=f"id:{target['id']}", wayland_socket=sock)
    updated = list_windows(wayland_socket=sock, include_atspi=include_atspi)
    updated_target = find_window(window_id=target["id"], windows=updated.get("windows", []))
    return {
        "ok": bool(ctl_res.get("ok")),
        "action": resolved_act,
        "target": updated_target or target,
        "active_window": updated.get("active_window"),
        "windows": updated.get("windows", []),
        "error": ctl_res.get("error"),
    }
