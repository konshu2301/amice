"""
window.shell - Native desktop shell (Dock & App List) for the amice isolated display.

Provides an interactive graphical desktop environment inside cage:
1. Search Bar: Real-time search filter connected to the desktop search pipeline.
2. Category Filters: Category pills (All, Internet, Development, Office, Graphics, Media, Utilities, System).
3. App List (App Grid): Responsive grid of all installed applications with real system icons and names.
4. Floating Bottom Dock: Centered dock with pinned application favorites and the 9-dots "Show Applications" toggle.
5. 100% AT-SPI2 Accessible: Full accessibility hierarchy so agents can discover and click dock icons,
   app grid tiles, and the search bar semantically via display_elements() and display_insta_click().
"""

import json
import os
import subprocess
from pathlib import Path
from typing import Any, Dict, List, Optional

import gi
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk, Gdk, GdkPixbuf, GLib

try:
    gi.require_version("GtkLayerShell", "0.1")
    from gi.repository import GtkLayerShell
except Exception:
    GtkLayerShell = None

from window.launcher import (
    STORAGE_DIR,
    prepare_command,
    get_installed_applications,
    search_applications,
)
from window.display import register_launched_app
from window.wm import list_windows as wm_list_windows, window_action as wm_window_action

DOCK_CONFIG_FILE = STORAGE_DIR / "dock.json"
ASSETS_DIR = Path(__file__).resolve().parent / "assets"
DEFAULT_WALLPAPER_FILE = ASSETS_DIR / "wallpaper_tahoe_blue.png"


def resolve_wallpaper_path() -> Optional[Path]:
    """Return custom wallpaper under storage/wallpaper.* or the bundled Tahoe Blue wallpaper."""
    for ext in ("png", "jpg", "jpeg", "webp"):
        cand = STORAGE_DIR / f"wallpaper.{ext}"
        if cand.is_file():
            return cand
    if DEFAULT_WALLPAPER_FILE.is_file():
        return DEFAULT_WALLPAPER_FILE
    return None

SHELL_CSS = b"""
* {
    transition: none;
    font-family: "SF Pro", "SF Pro Text", "SF Pro Display", sans-serif;
    font-weight: 400;
}

window {
    background-color: #091326;
    background-image: none;
}

scrolledwindow, scrolledwindow > viewport, viewport, flowbox, flowboxchild {
    background-color: transparent;
    background-image: none;
    border: none;
    box-shadow: none;
}

undershoot, overshoot {
    background: none;
    background-image: none;
    box-shadow: none;
}

flowboxchild {
    padding: 0;
    margin: 0;
}

scrollbar {
    background-color: transparent;
    background-image: none;
    border: none;
    margin: 2px;
}

scrollbar slider {
    background-color: rgba(147, 197, 253, 0.28);
    background-image: none;
    border-radius: 4px;
    min-width: 6px;
}

scrollbar slider:hover {
    background-color: rgba(147, 197, 253, 0.50);
}

.search-container {
    padding: 16px 24px 8px 24px;
    background-color: transparent;
}

entry.search-bar {
    background-color: rgba(15, 23, 42, 0.62);
    background-image: none;
    color: #f0f6ff;
    caret-color: #60a5fa;
    border-radius: 24px;
    border: 1px solid rgba(147, 197, 253, 0.26);
    padding: 10px 20px;
    font-size: 15px;
    box-shadow: none;
}

entry.search-bar:focus {
    border: 1px solid #60a5fa;
    background-color: rgba(15, 23, 42, 0.78);
}

.category-bar {
    padding: 6px 20px 12px 20px;
    background-color: transparent;
}

button.category-pill {
    background-color: rgba(15, 23, 42, 0.56);
    background-image: none;
    color: #cbd5e1;
    border-radius: 14px;
    border: 1px solid rgba(147, 197, 253, 0.20);
    padding: 4px 12px;
    font-size: 12px;
    box-shadow: none;
    text-shadow: none;
}

button.category-pill:hover {
    background-color: rgba(30, 58, 138, 0.62);
    color: #ffffff;
}

button.category-pill:checked, button.category-pill.active {
    background-color: #38bdf8;
    background-image: none;
    color: #061224;
    border-color: #7dd3fc;
    font-weight: bold;
}

button.category-pill:checked label, button.category-pill.active label {
    color: #061224;
}

.grid-scroll {
    background-color: transparent;
    background-image: none;
    border: none;
}

button.app-tile {
    background-color: rgba(15, 23, 42, 0.54);
    background-image: none;
    border: none;
    outline: none;
    border-radius: 14px;
    padding: 12px 8px;
    margin: 4px;
    box-shadow: none;
    text-shadow: none;
}

button.app-tile:hover {
    background-color: rgba(30, 58, 138, 0.58);
    border: none;
}

button.app-tile:active {
    background-color: rgba(37, 99, 235, 0.55);
}

button.app-tile:focus {
    border: none;
    outline: none;
}

.app-title {
    color: #eef6ff;
    font-size: 12px;
    margin-top: 6px;
    font-weight: 500;
}

.dock-outer {
    padding-bottom: 16px;
    background-color: transparent;
}

.dock-container {
    background-color: rgba(13, 21, 40, 0.66);
    background-image: none;
    border-radius: 28px;
    border: 1px solid rgba(147, 197, 253, 0.24);
    padding: 8px 16px;
    box-shadow: none;
}

.win-strip-container {
    background-color: rgba(13, 21, 40, 0.66);
    background-image: none;
    border-radius: 18px;
    border: 1px solid rgba(147, 197, 253, 0.22);
    padding: 4px 10px;
    box-shadow: none;
}

button.dock-button {
    background-color: transparent;
    background-image: none;
    border: none;
    border-radius: 18px;
    padding: 6px;
    margin: 0 3px;
    box-shadow: none;
}

button.dock-button:hover {
    background-color: rgba(96, 165, 250, 0.22);
}

button.dock-button:active {
    background-color: rgba(96, 165, 250, 0.36);
}

.dock-separator {
    background-color: rgba(147, 197, 253, 0.25);
    min-width: 1px;
    margin: 6px 6px;
}

button.win-pill {
    background-color: rgba(15, 23, 42, 0.64);
    background-image: none;
    color: #e2e8f0;
    border: 1px solid rgba(147, 197, 253, 0.20);
    border-radius: 14px;
    padding: 4px 10px;
    margin: 2px 2px;
    font-size: 11px;
    box-shadow: none;
    text-shadow: none;
}

button.win-pill:hover {
    background-color: rgba(30, 58, 138, 0.64);
}

button.win-pill.active {
    border-color: #38bdf8;
    background-color: rgba(29, 78, 216, 0.56);
    color: #ffffff;
    font-weight: bold;
}

button.win-pill.minimized {
    background-color: rgba(10, 16, 32, 0.58);
    border-style: dashed;
    color: #94a3b8;
}
"""


def load_dock_config() -> List[Dict[str, Any]]:
    """Load pinned dock items from storage/dock.json or dynamically populate defaults."""
    STORAGE_DIR.mkdir(parents=True, exist_ok=True)
    if DOCK_CONFIG_FILE.exists():
        try:
            return json.loads(DOCK_CONFIG_FILE.read_text(encoding="utf-8"))
        except Exception:
            pass

    # Discover functional roles dynamically on the machine
    default_roles = ["browser", "terminal", "code", "files", "calculator", "settings"]
    dock_items = []
    seen = set()
    for role in default_roles:
        matches = search_applications(role, limit=1)
        if matches and matches[0]["id"] not in seen:
            dock_items.append(matches[0])
            seen.add(matches[0]["id"])

    try:
        DOCK_CONFIG_FILE.write_text(json.dumps(dock_items, indent=2), encoding="utf-8")
    except Exception:
        pass

    return dock_items


class IconResolver:
    """Resolves and caches desktop application icons via Gtk.IconTheme and GdkPixbuf."""

    def __init__(self, size: int = 48):
        self.size = size
        self.theme = Gtk.IconTheme.get_default()
        for icon_dir in [
            Path.home() / ".local/share/icons",
            Path("/var/lib/flatpak/exports/share/icons"),
            Path.home() / ".local/share/flatpak/exports/share/icons",
            Path("/usr/share/pixmaps"),
        ]:
            if icon_dir.exists():
                self.theme.append_search_path(str(icon_dir))
        self.cache: Dict[str, Optional[GdkPixbuf.Pixbuf]] = {}

    def resolve(self, icon_name_or_path: str, size: Optional[int] = None) -> GdkPixbuf.Pixbuf:
        sz = size or self.size
        cache_key = f"{icon_name_or_path}_{sz}"
        if cache_key in self.cache:
            res = self.cache[cache_key]
            if res:
                return res

        pix = None
        if icon_name_or_path:
            if icon_name_or_path.startswith("/"):
                p = Path(icon_name_or_path)
                if p.exists():
                    try:
                        pix = GdkPixbuf.Pixbuf.new_from_file_at_scale(str(p), sz, sz, True)
                    except Exception:
                        pass
            else:
                try:
                    pix = self.theme.load_icon(icon_name_or_path, sz, Gtk.IconLookupFlags.FORCE_SIZE)
                except Exception:
                    # Try stripping common extensions
                    clean_name = Path(icon_name_or_path).stem
                    try:
                        pix = self.theme.load_icon(clean_name, sz, Gtk.IconLookupFlags.FORCE_SIZE)
                    except Exception:
                        pass

        if not pix:
            # Fallback icon
            try:
                pix = self.theme.load_icon("application-x-executable", sz, Gtk.IconLookupFlags.FORCE_SIZE)
            except Exception:
                pix = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, True, 8, sz, sz)
                pix.fill(0x313244FF)

        self.cache[cache_key] = pix
        return pix


class WallpaperCanvas(Gtk.DrawingArea):
    """Cached aspect-fill desktop wallpaper renderer with toggleable App Grid scrim."""

    def __init__(self, scrim_alpha: float = 0.36):
        super().__init__()
        self._scrim_alpha = scrim_alpha
        self._src_path: Optional[Path] = None
        self._src_mtime: Optional[float] = None
        self._src_pixbuf: Optional[GdkPixbuf.Pixbuf] = None
        self._cached_pixbuf: Optional[GdkPixbuf.Pixbuf] = None
        self._cached_key = None
        self.set_hexpand(True)
        self.set_vexpand(True)
        self.connect("draw", self._on_draw)

    def set_scrim(self, enabled: bool):
        alpha = 0.36 if enabled else 0.0
        if alpha != self._scrim_alpha:
            self._scrim_alpha = alpha
            self.queue_draw()

    def _ensure_source(self):
        path = resolve_wallpaper_path()
        if not path:
            self._src_path = None
            self._src_pixbuf = None
            return
        try:
            mtime = path.stat().st_mtime
        except OSError:
            return
        if path != self._src_path or mtime != self._src_mtime or self._src_pixbuf is None:
            try:
                self._src_pixbuf = GdkPixbuf.Pixbuf.new_from_file(str(path))
                self._src_path = path
                self._src_mtime = mtime
                self._cached_key = None
            except Exception:
                self._src_pixbuf = None

    def _get_scaled_pixbuf(self, width: int, height: int) -> Optional[GdkPixbuf.Pixbuf]:
        self._ensure_source()
        if not self._src_pixbuf or width <= 0 or height <= 0:
            return None
        key = (width, height, self._src_path, self._src_mtime)
        if key == self._cached_key and self._cached_pixbuf is not None:
            return self._cached_pixbuf

        sw = self._src_pixbuf.get_width()
        sh = self._src_pixbuf.get_height()
        scale = max(width / sw, height / sh)
        scaled_w = max(width, int(round(sw * scale)))
        scaled_h = max(height, int(round(sh * scale)))
        scaled = self._src_pixbuf.scale_simple(scaled_w, scaled_h, GdkPixbuf.InterpType.BILINEAR)
        crop_x = max(0, (scaled_w - width) // 2)
        crop_y = max(0, (scaled_h - height) // 2)
        self._cached_pixbuf = scaled.new_subpixbuf(crop_x, crop_y, width, height)
        self._cached_key = key
        return self._cached_pixbuf

    def _on_draw(self, widget, cr) -> bool:
        alloc = self.get_allocation()
        w, h = alloc.width, alloc.height
        pix = self._get_scaled_pixbuf(w, h)
        if pix is not None:
            Gdk.cairo_set_source_pixbuf(cr, pix, 0, 0)
            cr.paint()
        else:
            cr.set_source_rgb(0.04, 0.11, 0.26)
            cr.paint()

        if self._scrim_alpha > 0.0:
            cr.set_source_rgba(0.03, 0.05, 0.11, self._scrim_alpha)
            cr.rectangle(0, 0, w, h)
            cr.fill()
        return False


class DesktopShellWindow(Gtk.Window):
    """
    Main desktop shell window displaying Search Bar, Category Filters,
    App Grid, and Bottom Floating Dock.
    """

    CATEGORIES = [
        ("All", ""),
        ("Development", "Development"),
        ("Internet", "Network"),
        ("Office", "Office"),
        ("Graphics", "Graphics"),
        ("Media", "AudioVideo"),
        ("System", "System"),
        ("Utilities", "Utility"),
    ]

    def __init__(self):
        super().__init__(title="amice Shell")
        if GtkLayerShell and GtkLayerShell.is_supported():
            GtkLayerShell.init_for_window(self)
            GtkLayerShell.set_layer(self, GtkLayerShell.Layer.BOTTOM)
            for edge in (
                GtkLayerShell.Edge.TOP,
                GtkLayerShell.Edge.BOTTOM,
                GtkLayerShell.Edge.LEFT,
                GtkLayerShell.Edge.RIGHT,
            ):
                GtkLayerShell.set_anchor(self, edge, True)
            GtkLayerShell.set_exclusive_zone(self, 0)
            GtkLayerShell.set_keyboard_mode(self, GtkLayerShell.KeyboardMode.ON_DEMAND)
        else:
            self.set_default_size(1280, 720)
            self.set_position(Gtk.WindowPosition.CENTER)

        self.icon_resolver = IconResolver(size=48)
        self.dock_resolver = IconResolver(size=44)
        self.all_apps = get_installed_applications()
        self.current_category = ""
        self.app_grid_visible = True
        self._pending_scroll_dy = 0.0
        self._scroll_timer_id: Optional[int] = None
        self._dock_mtime: Optional[float] = None
        self._window_snapshot: Optional[tuple] = None

        self._setup_css()
        self._build_ui()
        self._populate_grid(self.all_apps)
        GLib.timeout_add_seconds(2, self._check_dock_reload)
        GLib.timeout_add(700, self._sync_windows)

        self.connect("key-press-event", self._on_key_press)
        self.connect("destroy", Gtk.main_quit)

    def _setup_css(self):
        settings = Gtk.Settings.get_default()
        if settings:
            settings.set_property("gtk-enable-animations", False)

        provider = Gtk.CssProvider()
        provider.load_from_data(SHELL_CSS)
        Gtk.StyleContext.add_provider_for_screen(
            Gdk.Screen.get_default(),
            provider,
            Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
        )

    def _build_ui(self):
        overlay = Gtk.Overlay()
        overlay.set_hexpand(True)
        overlay.set_vexpand(True)
        self.add(overlay)

        self.wallpaper = WallpaperCanvas(scrim_alpha=0.36)
        overlay.add(self.wallpaper)

        self.main_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=0)
        self.main_box.set_hexpand(True)
        self.main_box.set_vexpand(True)
        overlay.add_overlay(self.main_box)

        # 1. Top Section: Search Bar & Category Pills
        self.top_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        self.main_box.pack_start(self.top_box, False, False, 0)

        search_container = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL)
        search_container.get_style_context().add_class("search-container")
        self.top_box.pack_start(search_container, False, False, 0)

        # Centered Search Entry
        self.search_entry = Gtk.SearchEntry()
        self.search_entry.set_placeholder_text("Type to search")
        self.search_entry.get_style_context().add_class("search-bar")
        self.search_entry.set_hexpand(True)
        self.search_entry.set_halign(Gtk.Align.CENTER)
        self.search_entry.set_size_request(460, 42)
        self.search_entry.connect("search-changed", self._on_search_changed)
        self.search_entry.connect("activate", self._on_search_activate)
        self.search_entry.connect("changed", self._keep_pointer_visible)
        search_container.pack_start(self.search_entry, True, True, 0)

        # Category Pills
        cat_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        cat_box.get_style_context().add_class("category-bar")
        cat_box.set_halign(Gtk.Align.CENTER)
        self.top_box.pack_start(cat_box, False, False, 0)

        self.cat_buttons = []
        for label, cat_val in self.CATEGORIES:
            btn = Gtk.Button(label=label)
            btn.get_style_context().add_class("category-pill")
            if cat_val == "":
                btn.get_style_context().add_class("active")
            btn.connect("clicked", self._on_category_clicked, cat_val)
            cat_box.pack_start(btn, False, False, 0)
            self.cat_buttons.append((btn, cat_val))

        # 2. Middle Section: Scrollable App Grid (The App List)
        self.scrolled = Gtk.ScrolledWindow()
        self.scrolled.get_style_context().add_class("grid-scroll")
        self.scrolled.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        self.scrolled.set_kinetic_scrolling(False)
        self.scrolled.set_overlay_scrolling(False)
        self.scrolled.set_shadow_type(Gtk.ShadowType.NONE)
        self.scrolled.add_events(Gdk.EventMask.SCROLL_MASK | Gdk.EventMask.SMOOTH_SCROLL_MASK)
        self.scrolled.connect("scroll-event", self._on_scroll_event)
        self.main_box.pack_start(self.scrolled, True, True, 0)

        self.flowbox = Gtk.FlowBox()
        self.flowbox.set_hexpand(True)
        self.flowbox.set_valign(Gtk.Align.START)
        self.flowbox.set_margin_top(16)
        self.flowbox.set_margin_bottom(16)
        self.flowbox.set_margin_start(64)
        self.flowbox.set_margin_end(64)
        self.flowbox.set_max_children_per_line(8)
        self.flowbox.set_min_children_per_line(4)
        self.flowbox.set_selection_mode(Gtk.SelectionMode.NONE)
        self.flowbox.set_homogeneous(True)
        self.flowbox.set_row_spacing(12)
        self.flowbox.set_column_spacing(12)
        self.scrolled.add(self.flowbox)

        v_adj = self.scrolled.get_vadjustment()
        if v_adj:
            v_adj.set_step_increment(48)
            v_adj.set_page_increment(240)

        # 3. Bottom Section: Live Running Windows Strip + Stationary Floating Dock
        dock_outer = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        dock_outer.get_style_context().add_class("dock-outer")
        dock_outer.set_halign(Gtk.Align.CENTER)
        self.main_box.pack_end(dock_outer, False, False, 0)

        self.windows_strip = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        self.windows_strip.get_style_context().add_class("win-strip-container")
        self.windows_strip.set_halign(Gtk.Align.CENTER)
        self.windows_strip.set_no_show_all(True)
        dock_outer.pack_start(self.windows_strip, False, False, 0)

        self.dock_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        self.dock_box.get_style_context().add_class("dock-container")
        self.dock_box.set_halign(Gtk.Align.CENTER)
        dock_outer.pack_start(self.dock_box, False, False, 0)

        self._build_dock()

    def _check_dock_reload(self) -> bool:
        """Refresh dock buttons when storage/dock.json changes externally."""
        try:
            mtime = DOCK_CONFIG_FILE.stat().st_mtime if DOCK_CONFIG_FILE.exists() else None
            if mtime != self._dock_mtime:
                self._build_dock()
        except OSError:
            pass
        return True

    def _build_dock(self):
        # Clear existing dock buttons
        for child in self.dock_box.get_children():
            self.dock_box.remove(child)

        self._dock_mtime = DOCK_CONFIG_FILE.stat().st_mtime if DOCK_CONFIG_FILE.exists() else None
        dock_apps = load_dock_config()
        for app in dock_apps:
            btn = Gtk.Button()
            btn.get_style_context().add_class("dock-button")
            btn.set_tooltip_text(app["name"])
            pix = self.dock_resolver.resolve(app.get("icon", ""), size=44)
            img = Gtk.Image.new_from_pixbuf(pix)
            btn.add(img)
            # Accessible name for semantic automation
            accessible = btn.get_accessible()
            if accessible:
                accessible.set_name(app["name"])
            btn.connect("clicked", lambda _b, a: self.launch_app(a), app)
            self.dock_box.pack_start(btn, False, False, 0)

        # Separator before App Grid button
        sep = Gtk.Separator(orientation=Gtk.Orientation.VERTICAL)
        sep.get_style_context().add_class("dock-separator")
        self.dock_box.pack_start(sep, False, False, 0)

        # 9-dots "Show Applications" button
        grid_btn = Gtk.Button()
        grid_btn.get_style_context().add_class("dock-button")
        grid_btn.set_tooltip_text("Show Applications")
        grid_pix = self.dock_resolver.resolve("view-app-grid-symbolic", size=44)
        grid_img = Gtk.Image.new_from_pixbuf(grid_pix)
        grid_btn.add(grid_img)
        accessible = grid_btn.get_accessible()
        if accessible:
            accessible.set_name("Show Applications")
        grid_btn.connect("clicked", self._on_toggle_app_grid)
        self.dock_box.pack_start(grid_btn, False, False, 0)

        self.dock_box.show_all()
        self._sync_windows()

    def _sync_windows(self) -> bool:
        """Synchronize running and minimized window pills from compositor toplevel state."""
        try:
            snap = wm_list_windows(include_atspi=False)
            wins = snap.get("windows") or [] if snap.get("multiwindow_supported") else []
            key = tuple(
                (w.get("id"), w.get("title"), bool(w.get("minimized")), bool(w.get("maximized")), bool(w.get("activated")))
                for w in wins
            )
            if key == self._window_snapshot:
                return True
            self._window_snapshot = key

            for child in self.windows_strip.get_children():
                self.windows_strip.remove(child)

            if not wins:
                self.windows_strip.hide()
                return True

            for w in wins:
                raw_title = w.get("title") or w.get("app") or "Window"
                short_title = (raw_title[:16] + "…") if len(raw_title) > 17 else raw_title
                badges = []
                if w.get("minimized"):
                    badges.append("—")
                elif w.get("maximized"):
                    badges.append("□")
                label_text = f"{short_title} [{' '.join(badges)}]" if badges else short_title

                btn = Gtk.Button(label=label_text)
                ctx = btn.get_style_context()
                ctx.add_class("win-pill")
                if w.get("activated"):
                    ctx.add_class("active")
                if w.get("minimized"):
                    ctx.add_class("minimized")

                state_tags = [
                    name for name in ("minimized", "maximized", "activated") if w.get(name)
                ] or ["floating"]
                btn.set_tooltip_text(f"{raw_title} ({', '.join(state_tags)}) — click to toggle")
                acc = btn.get_accessible()
                if acc:
                    acc.set_name(f"Window: {raw_title} ({', '.join(state_tags)})")

                btn.connect("clicked", self._on_window_pill_clicked, w)
                self.windows_strip.pack_start(btn, False, False, 0)
                btn.show()

            self.windows_strip.show()
        except Exception:
            pass
        return True

    def _on_window_pill_clicked(self, button: Gtk.Button, win: Dict[str, Any]):
        """Focus/unminimize a window, or minimize it if already active."""
        act = "minimize" if (win.get("activated") and not win.get("minimized")) else "focus"
        wm_window_action(act, window_id=win.get("id"), include_atspi=False)
        self._window_snapshot = None
        self._sync_windows()

    def _populate_grid(self, apps: List[Dict[str, Any]]):
        # Clear current flowbox children
        for child in self.flowbox.get_children():
            self.flowbox.remove(child)

        for app in apps:
            btn = Gtk.Button()
            btn.get_style_context().add_class("app-tile")
            btn.set_tooltip_text(f"{app['name']}\n{app.get('comment', '')}")
            btn.set_size_request(105, 105)

            vbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
            vbox.set_halign(Gtk.Align.CENTER)
            vbox.set_valign(Gtk.Align.CENTER)

            pix = self.icon_resolver.resolve(app.get("icon", ""), size=48)
            img = Gtk.Image.new_from_pixbuf(pix)
            vbox.pack_start(img, False, False, 0)

            lbl = Gtk.Label(label=app["name"])
            lbl.get_style_context().add_class("app-title")
            lbl.set_ellipsize(3)  # Pango.EllipsizeMode.END
            lbl.set_max_width_chars(12)
            lbl.set_line_wrap(False)
            vbox.pack_start(lbl, False, False, 0)

            btn.add(vbox)

            # Set accessible name for AT-SPI inspection
            accessible = btn.get_accessible()
            if accessible:
                accessible.set_name(app["name"])

            btn.connect("clicked", lambda _b, a: self.launch_app(a), app)
            self.flowbox.add(btn)

        self.flowbox.show_all()

    def _keep_pointer_visible(self, entry: Gtk.SearchEntry):
        """GTK3 blanks the pointer over a GtkEntry while typing, until it moves.

        The amice pointer is the agent's cursor (and the keystroke card hangs off
        it), so put it back right after GTK hides it. GTK blanks the cursor of the
        entry's text-area GdkWindow, a child of the entry's own window, so the
        replacement cursor is set on the entry's window and all of its children.
        """
        def restore():
            try:
                root = entry.get_window()
                if root is None:
                    return False
                cursor = Gdk.Cursor.new_from_name(entry.get_display(), "default")
                stack = [root]
                while stack:
                    win = stack.pop()
                    win.set_cursor(cursor)
                    stack.extend(win.get_children())
            except Exception as exc:
                print(f"amice: keep-pointer-visible failed: {exc!r}", flush=True)
            return False

        GLib.idle_add(restore)

    def _on_search_changed(self, entry: Gtk.SearchEntry):
        text = entry.get_text().strip()
        matched = search_applications(query=text, category=self.current_category, limit=60)
        self._populate_grid(matched)

    def _on_search_activate(self, entry: Gtk.SearchEntry):
        text = entry.get_text().strip()
        matched = search_applications(query=text, category=self.current_category, limit=1)
        if matched:
            self.launch_app(matched[0])

    def _on_category_clicked(self, button: Gtk.Button, cat_val: str):
        self.current_category = cat_val
        for btn, c in self.cat_buttons:
            if c == cat_val:
                btn.get_style_context().add_class("active")
            else:
                btn.get_style_context().remove_class("active")

        text = self.search_entry.get_text().strip()
        matched = search_applications(query=text, category=self.current_category, limit=60)
        self._populate_grid(matched)

    def _on_scroll_event(self, widget, event):
        """Coalesce high-frequency scroll events into fixed-rate frame updates to prevent flicker."""
        v_adj = self.scrolled.get_vadjustment()
        if not v_adj:
            return False

        step = v_adj.get_step_increment() or 48.0
        if event.direction == Gdk.ScrollDirection.SMOOTH:
            ok, _dx, dy = event.get_scroll_deltas()
            if not ok:
                return False
            self._pending_scroll_dy += dy * step
        elif event.direction == Gdk.ScrollDirection.UP:
            self._pending_scroll_dy -= step
        elif event.direction == Gdk.ScrollDirection.DOWN:
            self._pending_scroll_dy += step
        else:
            return False

        if self._scroll_timer_id is None:
            self._scroll_timer_id = GLib.timeout_add(16, self._flush_scroll)
        return True

    def _flush_scroll(self) -> bool:
        self._scroll_timer_id = None
        dy = self._pending_scroll_dy
        self._pending_scroll_dy = 0.0
        if abs(dy) < 0.5:
            return False

        v_adj = self.scrolled.get_vadjustment()
        if v_adj:
            max_val = max(0.0, v_adj.get_upper() - v_adj.get_page_size())
            new_val = max(v_adj.get_lower(), min(max_val, v_adj.get_value() + dy))
            v_adj.set_value(new_val)
        return False

    def _on_toggle_app_grid(self, button: Gtk.Button):
        self.app_grid_visible = not self.app_grid_visible
        self.wallpaper.set_scrim(self.app_grid_visible)
        if self.app_grid_visible:
            self.top_box.show()
            self.scrolled.show()
            self.search_entry.grab_focus()
        else:
            self.top_box.hide()
            self.scrolled.hide()

    def launch_app(self, app: Dict[str, Any]):
        """Launch application into the amice Wayland display environment."""
        argv, env, meta = prepare_command(app["args"])
        cage_env = os.environ.copy()
        cage_env.update(env)
        # Ensure Wayland display socket is respected
        if "WAYLAND_DISPLAY" not in cage_env:
            cage_env["WAYLAND_DISPLAY"] = os.environ.get("WAYLAND_DISPLAY", "wayland-1")
        cage_env.pop("DISPLAY", None)

        try:
            logs_dir = STORAGE_DIR / "logs"
            logs_dir.mkdir(parents=True, exist_ok=True)
            with open(logs_dir / "apps.out", "ab") as app_log:
                proc = subprocess.Popen(
                    argv,
                    env=cage_env,
                    stdin=subprocess.DEVNULL,
                    stdout=app_log,
                    stderr=app_log,
                    start_new_session=True,
                )
            GLib.child_watch_add(GLib.PRIORITY_DEFAULT, proc.pid, lambda *_: None)
            register_launched_app(argv, meta)
        except Exception as e:
            dialog = Gtk.MessageDialog(
                transient_for=self,
                flags=0,
                message_type=Gtk.MessageType.ERROR,
                buttons=Gtk.ButtonsType.OK,
                text=f"Failed to launch {app['name']}",
            )
            dialog.format_secondary_text(str(e))
            dialog.run()
            dialog.destroy()

    def _on_key_press(self, widget, event):
        # Escape key toggles App Grid or clears search
        if event.keyval == Gdk.KEY_Escape:
            if self.search_entry.get_text():
                self.search_entry.set_text("")
                self._populate_grid(self.all_apps)
            else:
                self._on_toggle_app_grid(None)
            return True
        return False


def _attach_key_hud(win: "DesktopShellWindow") -> None:
    """Show the agent's keystrokes on an amice card under the pointer tile (window/hud.py).

    Optional: any failure only disables the card, never the shell.
    """
    try:
        from window.hud import KeyHud, hud_enabled

        if not hud_enabled():
            return
        hud = KeyHud()
        hud.show_all()
        win._key_hud = hud  # keep a reference alive for the lifetime of the shell
    except Exception as exc:
        print(f"amice: keystroke card disabled: {exc}", flush=True)


def run_shell():
    """Launch the amice Desktop Shell."""
    win = DesktopShellWindow()
    win.show_all()
    _attach_key_hud(win)
    Gtk.main()


if __name__ == "__main__":
    run_shell()
