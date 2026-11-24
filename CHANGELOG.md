# Changelog

All notable changes to `amice` are documented in this file.
Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and [Semantic Versioning](https://semver.org/).

## [0.2.0] - 2026-11-25

### Added
- Multi-window compositing (`labwc` primary stacking compositor with `cage` fallback) and `zwlr_foreign_toplevel_manager_v1` integration via `amice-toplevel` (`window/wm.py`, `display_windows`, `display_window`).
- Live Running-Windows Strip and stationary bottom Dock on a background `GtkLayerShell` layer with bundled `window/assets/wallpaper_tahoe_blue.png` desktop wallpaper and dark-glass theme (`window/shell.py`).
- Minimized window awareness across `display_elements` and `display_insta_click`, blocking stale clicks with actionable state metadata (`inspector/unified.py`).
- Unified button and window layout color detection merged directly into `inspector/unified.py` and `inspector/cdp.py`:
  - Browser DOM CSS color resolution, RGBA ancestor alpha compositing, gradient stops, border color, and page theme/background extraction.
  - In-memory `grim -t ppm -` compositor pixel sampling for native GTK, Qt, Electron, Firefox, and shell elements (`background`, `foreground`, `border`, `theme`) plus window `layout_colors` (`theme`, `background`, `surface`, `accent`, `palette`).
  - Enabled by default on `display_elements(..., include_colors=True)` with `include_colors=False` opt-out for geometry-only inspection and click actions.
- Stdio MCP server wrapper (`bin/amice-mcp`) using isolated Python (`-I`) and Antigravity MCP installer (`mcp/install.py`).
- Single-source `VERSION` file reported in `display_status()["version"]` and `CHANGELOG.md`.

### Changed
- Unified D-Bus/AT-SPI session routing and per-app launcher isolation (`window/display.py`, `window/launcher.py`).
- Redirected launched application stdout/stderr to `storage/logs/apps.out` and isolated subprocess `stdin=subprocess.DEVNULL` to keep MCP stdio JSON-RPC streams clean (`mcp/server.py`, `window/display.py`, `window/keyring.py`, `window/notify.py`).

### Fixed
- Filtered unmapped `INT32_MIN` (`<= -100000`) AT-SPI coordinates and prioritized `in_viewport` nodes (`inspector/atspi.py`).
- Expanded GTK4/Libadwaita CSD header detection depth so Libadwaita windows accurately report `has_ssd=False` and exact screen bounding boxes (`inspector/atspi.py`).
- Updated D-Bus activation environment on nested display startup and filtered generic vendor tokens during window metadata matching (`window/display.py`, `window/wm.py`).

## [0.1.0] - 2026-11-25

### Added
- Initial nested Wayland runtime with `cage`, private D-Bus & GNOME Keyring, unified `CdpInspector` + `AtspiInspector`, desktop shell Dock/App List/Search Bar, virtual input drivers (`wlrctl`/`wtype`), and FastMCP server tools.
