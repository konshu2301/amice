# Changelog

All notable changes to `amice` are documented in this file.
Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Security
- **serde_json 1.0.157**: Fixes RUSTSEC-2026-0649, -0650 (stack overflow parsing untrusted input) and -0659.
- **Screenshot Write Hardening (`src/desk/ctl.rs`)**: Output files are created with `O_NOFOLLOW` (mode 0600), so a symlink swapped in after path validation cannot redirect the write.
- **Keyring Unlock File (`src/display.rs`)**: `.unlock` permissions are repaired to 0600 if an older install left them wider. Note: encryption at rest still depends on the keyring directory being protected.

## [0.5.0] - 2026-12-06

### Added
- **Screenshot by Element (`src/mcp_server.rs`, `src/mcp_server/args.rs`)**: `display_screenshot` accepts `ref=eN` to crop to that element's on-screen box (ignored when `crop` is set).
- **Expandable Text Previews (`src/snapshot.rs`)**: Listings cap a text block at 300 characters and show its ref and a `[+K]` hidden-character count; `ref` + `text=true` reads one block up to 1,500 characters.
- **Continuous Integration (`.github/workflows/ci.yml`, `deny.toml`)**: GitHub Actions runs a locked release build, the test suite, advisory clippy and `cargo-deny` (advisories, licenses, bans, sources).
- **Status Notice (`README.md`)**: Marked as an alpha prototype with its current limits.

### Changed
- **Prose Extraction (`src/cdp.rs`)**: `div` and `span` text now counts as prose, full prose text is kept, and unreadable iframes flag a partial read.
- **Scroll (`src/mcp_server.rs`)**: `scroll` moves the pointer to the given `x`,`y` first.

## [0.4.10] - 2026-12-03

### Security
- **Screenshot Path Restriction (`src/paths.rs`, `src/mcp_server.rs`)**: `output_path` must end in `.png`, rejects `..` and symlink targets, sends relative paths to `storage/logs`, and only allows absolute paths under logs or the temp dir. The deepest existing ancestor is canonicalized and the verified real path is used.
- **No Zero-Key Keyring (`src/display.rs`)**: `keyring_secret` now fails if `/dev/urandom` fails or the secret cannot be saved, instead of falling back to 32 zero bytes.
- **Safe `shell_join` Quoting (`src/display.rs`)**: Single-quotes every character that is not inert, so `&`, `;`, `|`, `*`, `~`, backticks and `#` can no longer slip through.

### Fixed
- **Process Reaping (`src/display.rs`)**: Helper, a11y and compositor children are now reaped, so they no longer linger as zombies under `amice mcp`.
- **Auto-Cleanup on Desk Exit (`src/display.rs`)**: When the desk exits on its own (window closed, crash, kill), the helpers (dbus, keyring, notify, a11y), state file and sockets are torn down as `stop` would.
- **Pixmap Allocation (`src/desk/ui.rs`, `src/desk/apps.rs`)**: Dynamic-size `Pixmap::new(..).unwrap()` calls now use `pixmap_or_blank`, which clamps to at least 1x1 and falls back to a blank 1x1 instead of panicking.
- **Font Errors (`src/desk/ui.rs`)**: A missing or invalid TTF font now prints a clear error and exits instead of panicking.

### Changed
- Added a proprietary `LICENSE` and `license-file`/`publish = false` in `Cargo.toml`.
- Updated `pin-project-lite` to 0.2.19 (0.2.18 was yanked); applied `cargo clippy --fix` (style only).

## [0.4.9] - 2026-12-02

### Security
- **Keyring-Backed Browser Encryption (`src/launcher.rs`, `src/desk/apps.rs`, `README.md`)**: Switched Chromium/Electron launches from `--password-store=basic` to `--password-store=gnome-libsecret` against the isolated unlocked keyring under `storage/keyrings/`.

## [0.4.8] - 2026-12-02

### Security
- **Headless Private Keyring Unlock (`src/display.rs`)**: Added `keyring_secret` and `spawn_helper_with_stdin` to start `gnome-keyring-daemon --unlock` with `AMICE_KEYRING_PASS` or a `0o600` `.unlock` key and default collection `login`, preventing `gcr-prompter` hangs when Secret Service is used headlessly.

## [0.4.7] - 2026-12-02

### Security
- **Restrict CDP Origins (`src/launcher.rs`)**: Removed `--remote-allow-origins=*` from Chromium/Electron remote debugging flags so browser webpages cannot open WebSocket connections to `127.0.0.1:9222+`, while native `amice` CDP clients remain unaffected.

## [0.4.6] - 2026-12-02

### Added
- **Hierarchical Parent-Opener Clicking (`src/cdp.rs`, `src/inspector.rs`, `src/mcp_server.rs`)**: Automatically resolve and click parent opener chains (`<details>`, `aria-controls`, `aria-labelledby`) when a target ref is collapsed, then click the revealed element.

### Fixed
- **Cross-Page Refs, Shadow DOM & Same-Origin Iframes (`src/cdp.rs`, `src/inspector.rs`, `src/mcp_server.rs`)**: Persist monotonic `ref_floor` across MCP restarts, block clicks on `[covered]` elements with overlay details, and pierce Shadow DOM and same-origin `<iframe>` boundaries for traversal, coordinates, and hit-testing.

## [0.4.5] - 2026-12-02

### Fixed
- **Snapshot Scope, Paging & Diff Accuracy (`src/snapshot.rs`)**: Match numeric section headings (e.g. `"2024"`) by name before ref lookup, report `nothing past skip=N` when paging past end, suppress focus-only diffs with `none` empty flags, and track cycle-safe `opener_chain` links.

## [0.4.4] - 2026-12-02

### Fixed
- **Safe Atomic MCP Config Install (`src/main.rs`)**: `amice install` validates existing `mcp_config.json` before touching files (refusing to overwrite unparseable JSON) and writes updates via temp file + atomic rename.

## [0.4.3] - 2026-12-02

- `display_act` steps: `at:[x,y]`, `to:[x,y]`, `scroll:[dx,dy]` replace `x/y/x2/y2/dx/dy` in the schema (old flat fields, `close` and `steps` are still accepted but hidden). Tool and instruction text no longer repeats field descriptions.

- Native trees drop a label that only repeats its button's name (Calculator: 62 → 41 elements). `display_elements` is marked read-only. Zero-match `find` and app searches now give a hint.

- Errors now set MCP `isError`. Unknown parameters are reported as an `ignored: …` line instead of silently dropped (top level and per `display_act` step).
- `display_apps`: compact `name · id` lines, pinned first (`*`), `skip=` paging with a `… N more` hint, `detail="full"` for exec/description/categories.

### Added
- **Ref-Based Screen Snapshots (`src/snapshot.rs`, `src/cdp.rs`, `src/inspector.rs`)**: A hierarchical window tree with stable refs (`e34`), built from the browser DOM when CDP is available and from the AT-SPI/shell tree otherwise. Views: default, `outline`, `map`, `screen`, section/ref scope, `find`/`role`, and `changes` (diff). The CLI gained `amice look`.
- **Action Replies Report What Changed (`src/mcp_server.rs`)**: Clicks, key presses, scrolls, tab changes, window actions and launches return a screen diff or the resulting screen state, so the model does not need a second look call.
- **Short Tab Handles (`display_tabs`)**: `list` returns `t1`, `t2`, ... and `switch`/`close` accept them (full CDP target ids still work).

### Changed
- **BREAKING: Tool Surface 22 -> 7 (`src/mcp_server.rs`, `src/mcp_server/args.rs`, `src/mcp_server/format.rs`)**: `tools/list` shrank from 16,875 B to 8,409 B and the instructions from 1,637 B to 1,385 B (measured on the debug build against the 0.4.2 prebuilt binary). Old name -> new call:
  - `display_start` / `display_stop` / `display_control` / `display_status` -> `display_session(action=start|stop|take|release|status)`
  - `display_window` / `display_windows` / `display_debug` -> `display_windows(action=list|status|debug|focus|minimize|...)`
  - `display_launch` / `display_search` / `display_applist` / `display_dock` -> `display_apps(action=launch|search|dock|pin|unpin)`
  - `display_click` / `display_insta_click` / `display_move` / `display_drag` / `display_scroll` / `display_type` / `display_key` / `display_batch` -> `display_act(steps=[...])` (a single step is a one-element list; a failed step stops the rest)
  - `display_elements`, `display_screenshot`, `display_tabs` keep their names.
- **`display_elements` `colors` / `coords` Merged Into `detail`**: `detail="colors"`, `"coords"` or `"colors,coords"`.
- **Compact Text Replies**: Status, windows, debug, control, tabs, apps and dock now return one-line text instead of JSON; errors use `error: ... · hint: ...`. `display_debug` no longer repeats the window list and `dock` marks running apps with `*` instead of dumping every window.
- **Slimmer Tool Schemas**: A single `slim_schema` transform strips `"default": null`, integer `format` and `"minimum": 0` from every argument schema (nullable types are kept).
- **`mcp_server.rs` Split**: Argument structs and alias normalizers moved to `mcp_server/args.rs`, text renderers to `mcp_server/format.rs` (pure move).

### Fixed
- **Stale Tool Names In Hints**: Error hints that pointed at removed tools (`display_insta_click`, `display_click`, `display_key`, `display_type`, `display_window`) now name `display_act` / `display_windows`.

## [0.4.2] - 2026-11-29

### Added
- **Shell Search `Ctrl+A` Selection (`src/desk/ui.rs`, `src/desk/state.rs`, `src/desk/ctl.rs`)**: Added `select_all_search` / `search_all_selected` support in `ShellUi` so `Ctrl+A` followed by typing or `BackSpace` replaces the current search text cleanly.
- **Screenshot Coordinate Scale Metadata (`src/desk/ctl.rs`, `src/client.rs`)**: Included `display_width`, `display_height`, and `coord_note` whenever `crop` or `max_width` scales PNG output relative to compositor display dimensions.

### Changed
- **Drop Unused `wlr` Compositor Protocols (`src/desk/wlr.rs`, `src/desk/state.rs`, `src/desk/mod.rs`)**: Removed unused `zwlr_foreign_toplevel_manager_v1`, `zwlr_screencopy_manager_v1`, `zwlr_virtual_pointer_manager_v1`, and `zwp_virtual_keyboard_manager_v1` handlers and moved `ToplevelSnapshot` inline into `src/desk/state.rs`.
- **Small-Model Visual & Non-CDP Guidance (`src/mcp_server.rs`)**: Updated `AMICE_INSTRUCTIONS` to require visual inspection before/after drawing in `0`-element apps, recommend 1:1 unscaled screenshots for pixel measurement, and document Firefox/non-CDP keyboard URL navigation.

### Fixed
- **Non-CDP `display_tabs` Error & Firefox Fallback Hint (`src/mcp_server.rs`)**: Added an explicit `"error": "No CDP browser tab available"` field and actionable `ctrl+l` -> `display_type` -> `Return` hint when `display_tabs(action="navigate")` runs against Firefox or other non-CDP browsers.

## [0.4.1] - 2026-11-29

### Added
- **Pointer Drag & Multi-Point Strokes (`src/desk/ctl.rs`, `src/client.rs`, `src/mcp_server.rs`)**: Added compositor `button_down` (`down`) / `button_up` (`up`) IPC ops, client `pointer_drag` / `pointer_stroke` / `pointer_button` / `pointer_move_with` / `pointer_click_with` helpers, and the `display_drag` MCP tool (`22` tools total).
- **High-Throughput & Compact Batching (`display_batch`)**: Added `drag`, `stroke` (with `points`, `close`, `steps`), `clicks` (multi-point stamps), `down`, and `up` actions, plus `fast=true` (skips glide animation with `10ms` inter-step pacing) and `compact=true` (returns compact `{ok, total, succeeded}` summaries with failures only on error).
- **Cropped/Scaled & Optional Inline Screenshots (`display_screenshot`)**: Added compositor-side RGBA `crop` and `max_width` downscaling (`prepare_png_rgba`), plus optional `inline_image=true` MCP PNG attachment.
- **Empty-Element Recovery Hints (`display_elements`)**: Added actionable recovery hints when `display_elements` returns `0` matches (distinguishing active `query`/`role` filters from windows exposing no AT-SPI nodes).

### Changed
- **Bounded Status Payload (`src/display.rs`)**: Stripped the duplicate `meta` array from `display_status_with_windows` and capped `apps` to the last `8` entries alongside `apps_total`.
- **Updated MCP Instructions**: Documented `display_drag`, fast/compact `display_batch` strokes/clicks, and `crop`/`max_width`/`inline_image` screenshot usage in `AMICE_INSTRUCTIONS`.

### Fixed
- **Private AT-SPI Bus Isolation (`src/display.rs`, `src/launcher.rs`, `src/atspi_client.rs`)**: Provisioned a per-desktop accessibility runtime directory (`a11y-<pid>` with custom `bus.conf` and `org.a11y.Bus.service`), removed host `AT_SPI_BUS_ADDRESS` fallbacks so host apps never leak into `amice`, added `text box`/`switch`/`terminal` roles, and matched accessibility apps by PID lineage (`pids_related`).
- **CDP & Compositor Surface Coordinate Alignment (`src/desk/state.rs`, `src/cdp.rs`, `src/inspector.rs`)**: Exported window `pid` and `surface_origin` in `desk-<socket>.json` and mapped CDP coordinates via `viewport_metrics` (`devicePixelRatio`, `innerWidth`, `innerHeight`) and `page_origin` / `css_to_screen`.
- **Clean Stop & Stale State Purge (`src/display.rs`)**: Polled `desk_pid` exit on `display_stop` and cleaned up `desk-wayland-*.json`, `ctl-wayland-*.sock`, `state-wayland-*.json`, and temporary `a11y-*` directories so subsequent launches never read stale compositor state.

## [0.4.0] - 2026-11-28

### Added
- **Agent Control Lock & Perimeter Gradient**: Added `display_control` (`take`, `release`, `status`), transient auto-lease gating, host input restriction while automated, and the liquid-glass perimeter overlay (`assets/liquid_glass_frame.svg`) paired with `assets/wallpaper.jpg` and green `assets/amice_pointer.svg`.
- **Small-Model-Tuned MCP Server (`src/mcp_server.rs`)**: Added parameter descriptions on every tool field, forgiving action/key/URL aliases, automatic window & CDP readiness waits inside `display_launch`, `submit` support and missing-element recovery suggestions in `display_insta_click`, compact app/element payloads (`in_viewport_only=true`, `limit=30` defaults, `role` filtering), and removed redundant `display_search_apps`.

### Changed
- **Unified Single-Crate Binary**: Merged `desk/` and `native/` into one Rust crate (`Cargo.toml` -> `bin/amice` with `amice desk` subcommand) and unified desktop app metadata around a single `DesktopEntry` model and `serde_json`.
- **Direct Compositor Control Plane**: Retired redundant Wayland protocol clients (`wayland.rs`, `hud.rs`, 6 crates), `labwc`/`cage` fallbacks, duplicate XDG `.desktop` scanning, and per-window AT-SPI tree walks by routing input, window ops, app queries, in-memory key HUD cards, and raw framebuffer pixel sampling directly over `amice-desk`'s `ctl-<socket>.sock` & `desk-<socket>.json`.
- **Previous Consolidation**: Retired legacy Python modules (`window/`, `input/`, `inspector/`, `mcp/`), C helpers (`bin/amice-toplevel`, `window/src/amice_toplevel.c`), `bin/wlrctl`, and `labwc` patches/binaries.

### Fixed
- Restored full US `wl_keyboard::keymap` to focused Wayland clients after temporary Unicode XKB keymap injection (`inject_unicode_chars`), fixing lost spaces/ASCII characters in mixed strings.
- Switched browser tab navigation (`display_tabs(action="navigate")`) to CDP `Page.navigate` so `data:` and cross-origin URLs load reliably from privileged `chrome://newtab/` pages.
- Honored client-side decoration requests in `XdgDecorationHandler` while keeping server-side decorations for non-CSD clients.

## [0.3.9] - 2026-11-27

### Added
- Pure-Rust nested Wayland compositor and interactive desktop shell (`desk/`, compiled binary `bin/amice-desk`) built on Smithay 0.7 + direct `wayland-client`/`wayland-egl` host backend (`desk/src/host.rs`), custom rounded-corner GLES rendering, SSD window decorations, Dock, App Grid, search bar, keystroke HUD card, clipboard/primary selection, `wlr-screencopy`, `zwlr_foreign_toplevel_manager_v1`, virtual pointer/keyboard protocols, and GNOME favorites/wallpaper sync.

### Changed
- Replaced `serde`/`serde_json`, `fontdue`, `image`, `winit`, `smithay-client-toolkit`, `x11rb`, `x11-dl`, `wayland-cursor`, and `xcursor` in `desk/` with project-specific JSON (`desk/src/json.rs`), `ttf-parser` + `tiny-skia` glyph cache, PNG/JPEG decoders + separable triangle resizer, GPU-resident shell textures (`TextureBuffer` / `SolidColorBuffer`), and fd-polled idle wait (`32.65 MB` PSS, `0.13%` idle CPU, `5.3 MB` binary, `123` crates in `desk/Cargo.lock`).

## [0.3.8] - 2026-11-27

### Added
- Native compositor state bridge (`native/src/desk.rs`): reads exact `amice-desk` window geometry (`desk-<socket>.json`) and clickable shell elements (`display_wm`/`inspector.rs`), adds `amice launch` CLI subcommand, and selects `amice-desk` when installed (`native/src/display.rs`).
- Host desktop sync (`window/hostsync.py`): mirrors host GNOME favorites and wallpaper into the nested desktop shell and watches XDG application directories via GIO.

### Fixed
- Filtered desktop entries by `OnlyShowIn`/`NotShowIn` desktop environment rules and proper user `.desktop` shadowing (`window/launcher.py`, `window/shell.py`).

## [0.3.7] - 2026-11-25

### Fixed
- Overlay input pass-through (`window/hud.py`): enforced widget-level `input_shape_combine_region` on `realize`, `map`, and `size-allocate` so the full-output `KeyHud` layer-shell surface never intercepts Dock or Show Applications clicks on Wayland.
- Desktop app launching (`native/src/launcher.rs`, `window/launcher.py`): exported `XDG_CURRENT_DESKTOP=GNOME` so GNOME Control Center (`Settings`) launches cleanly under `labwc`, and aligned Python's Chromium/Electron launcher to `--password-store=basic` to prevent `gcr-prompter` keyring unlock deadlocks.

## [0.3.6] - 2026-11-25

### Changed
- Unified the bottom Dock (`window/shell.py`): removed the separate text-pill window strip and the 6 auto-seeded default dock apps, replacing them with real `44×44` application icons directly inside the Dock for all active and minimized (`idle`) windows alongside Cairo status pills (active cyan, floating blue, dimmed/dashed minimized), custom pins if explicitly configured, and the 9-dots **Show Applications** button.
- Updated `load_dock_config` and `display_dock` (`native/src/mcp_server.rs`) so `storage/dock.json` stays empty unless explicitly pinned and `display_dock(action="list")` reports live `running_windows` / `running_count`.

### Fixed
- Hardened window-to-icon resolution (`build_app_index`, `icon_name_for_window`) across snap IDs (`firefox_firefox`, `code_code`), reverse-DNS IDs (`org.gnome.Nautilus`), and daemon suffixes (`gnome-terminal-server`).

## [0.3.5] - 2026-11-25

### Added
- On-screen keystroke card (`window/hud.py`): the desktop shell tails the HUD feed and draws what the agent types on an amice card (the same purple rounded tile the pointer carries, colours read from `window/assets/amice_pointer.svg`) right below the pointer tile. Typed text appears as text, keys and shortcuts as key caps such as `[Ctrl] + [L]`; a burst of actions builds one card, which fades out shortly after the last one. The card is a click-through layer-shell OVERLAY surface, so it never takes pointer or keyboard input and is composited into screenshots. The shell attaches it best-effort (a failure only disables the card); set `AMICE_KEY_HUD=off` to turn it off.

## [0.3.4] - 2026-11-25

### Added
- Keystroke recording: `keyboard_type_text` and `keyboard_key_combo` (Wayland virtual keyboard, `native/src/wayland.rs`) now append every typed text, single key and shortcut to the HUD feed before sending it, and a fresh `display_start` clears the feed (`native/src/display.rs`). Writing the feed never affects keyboard input; `AMICE_KEY_HUD=off` disables it.

## [0.3.3] - 2026-11-25

### Added
- Keystroke HUD feed (`native/src/hud.rs`): a best-effort, append-only JSON-lines log of keystrokes (`text` and `keys` events) in a private tmpfs file, `$XDG_RUNTIME_DIR/amice/hud.jsonl` (override with `AMICE_HUD_FILE`). The directory and file are created `0700` / `0600` so typed text is never written into the project tree; the log restarts past 128 KB and each typed action is capped at 2000 characters. Key names map to key-cap labels (`Ctrl`, `Shift`, `↵`, `⌫`, `PgDn`, ...). Set `AMICE_KEY_HUD=off` to stop writing it. The feed is not connected to the keyboard engine yet.

## [0.3.2] - 2026-11-25

### Fixed
- Desktop shell: the amice pointer now stays visible while typing in the app search box. GTK3 blanks the pointer over a `GtkEntry` until it moves, which hid the agent's cursor; the shell now restores the cursor on the entry's window tree right after each edit (`_keep_pointer_visible` in `window/shell.py`).

## [0.3.1] - 2026-11-25

### Added
- amice pointer: the display's cursor is now the amice pointer (`window/assets/amice_pointer.svg`). `window/cursor_theme.py` renders it into an Xcursor theme under `storage/cursors/amice`, and `XCURSOR_THEME` / `XCURSOR_PATH` / `XCURSOR_SIZE` are passed to labwc and every launched app. Set `AMICE_CURSOR=off` to use the default cursor.
- Smooth pointer motion: `display_move`, `display_click` and the other click actions glide the virtual pointer to the target (eased, 140-520 ms) before pressing, so the cursor visibly travels to where the click lands. Set `AMICE_POINTER_SMOOTH=off` for instant moves. The last pointer position is kept in `storage/pointer.pos`.
- `display_screenshot` now includes the cursor; set `AMICE_SCREENSHOT_CURSOR=off` to leave it out.

### Fixed
- `display_start` treats `amice`, `default` and `desktop` as the default desktop shell, so a model passing the server name as `command` no longer leaves a blank display.

## [0.3.0] - 2026-11-25

### Added
- Native Rust control plane (`native/`, compiled binary `bin/amice`) replacing the Python/C hot paths while retaining the GTK3 Layer-Shell desktop shell (`window/shell.py`):
  - Official `rmcp` MCP stdio server exposing all 21 tools with ~`9 ms` cold start and zero Python venv dependencies (`native/src/mcp_server.rs`).
  - Direct Wayland protocol engine over `wayland-client` (`zwlr_foreign_toplevel_manager_v1`, `zwlr_virtual_pointer_manager_v1`, `zwp_virtual_keyboard_manager_v1`, `zwlr_screencopy_manager_v1`) replacing external `wlrctl`, `wtype`, `grim`, and `amice-toplevel` subprocesses (`native/src/wayland.rs`).
  - Zero-copy in-memory RGB color & layout engine over `zwlr_screencopy` SHM frames paired with pure-Rust async `atspi` (`zbus`) accessibility inspection and pooled `tokio-tungstenite` CDP RPC (`native/src/atspi_client.rs`, `native/src/cdp.rs`, `native/src/inspector.rs`).
  - Native ELF (`goblin`) framework detector & XDG launcher (`native/src/launcher.rs`), compositor/keyring supervisor + built-in `zbus` `org.freedesktop.Notifications` daemon (`native/src/display.rs`), and CLI subcommands (`mcp`, `notify`, `toplevel`, `install`, `status`, `start`, `stop`, `windows`, `search`, `elements`, `screenshot`, `version`).

### Fixed
- Propagated UTF-8 `LANG`/`LC_CTYPE` defaults (`resolve_utf8_lang()` falling back to `C.UTF-8`) into private `dbus-daemon` activation and launched app environments so `gnome-terminal` (`org.gnome.Terminal`) activates under sanitized MCP stdio hosts.
- Defaulted Chromium/Electron launches to `--password-store=basic` (unless overridden) so headless runs do not hang behind `gcr-prompter` keyring unlock dialogs.
- Enforced real `nix::poll::poll` deadlines with retry in `capture_screen_rgb` and bounded AT-SPI2 CDP fallback depth/node counts in `walk_node`.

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

## [0.0.1] - 2026-11-24

### Added
- Initial prototype: project structure and roadmap, with the core `window` module (`window/launcher.py`, `window/display.py`) for sandbox-safe app launching and nested Wayland display management; `window/display.py` also works as a CLI.
- Launch support for Antigravity IDE and Claude Desktop (native Wayland flags), with automatic suid sandbox detection.
- Persistent in-project storage (profiles, sessions) and an isolated agent keyring, backed by a persistent private D-Bus daemon so GNOME Keyring resolves for launched apps.
- Headless `AgentNotifier` notification daemon, preventing the `xfce4-notifyd` `wlr-layer-shell` crash.
- Declarative `AppSpec` launcher registry, then fully dynamic runtime and framework detection with no hardcoded apps (optional `apps.json` overrides) and XDG desktop-entry resolution for human app names.
- AT-SPI and CDP inspectors behind a unified inspector, a Wayland semantic input driver and a FastMCP server. AT-SPI is the default, with graceful fallback; dynamic CDP is enabled only for Chromium browsers.
- CDP element discovery: accessible-name computation, hyperlink context fallback, wrapper filtering and control-priority ranking, full content blocks, paragraph snippets and static-text resolution; `in_viewport_only` option on `display_elements`.
- Private AT-SPI bus launcher so Qt accessibility trees translate fully; GTK4 Wayland window-relative extents and `Atspi.Text` support.
- Snap and Flatpak support: native snap execution without sandbox exclusions, stale Wayland socket cleanup, Firefox profile/instance isolation with the snap AT-SPI bridge, and a drawio profile.
- Universal desktop search pipeline tool (`display_search`).

### Fixed
- Element lookups route through the unified inspector instead of a hardcoded AT-SPI path.
