# amice v0.4.0

**A Universal, Sandbox-Preserving Agent-Desktop Runtime Environment — 100% Pure-Rust Control Plane (`amice`) + Nested Wayland Compositor & Shell (`amice-desk`).**

---

## Overview

`amice` provides autonomous AI coding assistants, computer-use agents, and automation frameworks with a clean, dedicated desktop operating environment.

Unlike traditional browser-only automation or fragile vision-based screenshot loops, `amice` runs a **100% pure-Rust desktop & control architecture** with zero Python, GTK, `labwc`, `winit`, or external CLI helper dependencies:

- **Nested Wayland Compositor & Shell (`desk/`, compiled binary `bin/amice-desk`)**: Dedicated Smithay 0.7 Wayland compositor running directly on `wayland-client` + `wayland-egl` + hardware OpenGL ES (`AMD Radeon` / Mesa, while leaving child apps full GPU access). Renders rounded desktop corners, server-side window decorations, an integrated Dock synced with GNOME favorites & running windows, real-time App Grid & Search Bar filtered by desktop rules (`OnlyShowIn`/`NotShowIn`), GPU-resident textures, and a keystroke HUD card (`~32.7 MB` PSS, `~0.13%` idle CPU).
- **Native Rust Control Plane & MCP Server (`native/`, compiled binary `bin/amice`)**: Direct `rmcp` stdio MCP server (`~6 MB` PSS, zero Python runtime), direct `wayland-client` protocols (`zwlr_foreign_toplevel_manager_v1`, `zwlr_virtual_pointer_manager_v1`, `zwp_virtual_keyboard_manager_v1`, `zwlr_screencopy_manager_v1`), private D-Bus / GNOME Keyring supervision & `zbus` notification daemon, and unified UI/color inspection (CDP WebSockets + pure-Rust AT-SPI2 + in-memory framebuffer sampling).

---

## Core Architectural Guarantees

### 1. Strict Sandbox Preservation & Security
- **Zero Sandbox Bypass**: Never uses `--no-sandbox` or sandbox relaxation flags. Full Linux kernel user namespaces, Zygote processes, and Snap/AppArmor confinement profiles remain 100% active by executing native package launchers without stripping confinement wrappers.
- **Zero Host Credential Pollution**: Runs a dedicated SecretService / GNOME Keyring daemon attached to an isolated private D-Bus bus for native apps, keeping passwords, auth tokens, and encryption keys inside `<project_root>/storage/keyrings/`. Confined Snap/Flatpak launchers automatically connect to the user systemd session bus for scope tracking while keeping isolated profiles.
- **In-Project Persistent Storage**: All application configurations, browser profiles, session caches, and state files are dynamically mapped and reused under `<project_root>/storage/profiles/<app>/` (with reverse-DNS ID isolation for Flatpak applications).

### 2. Universal Dynamic Framework Discovery (Zero Hardcoded App Names)
- **Zero Static App Mentions**: Contains zero hardcoded application name strings or static executable mappings.
- **Technology & Framework-Level Classification**: Read-only inspection of binary headers, dynamic ELF shared libraries, framework directory structures, and recursive shell wrapper scripts:
  - **Gecko**: Detects `libxul.so`, `omni.ja`, `dependentlibs.list`, `platform.ini`, or ELF symbols `libxul.so` / `XRE_main`. Configures native Wayland flags, isolated profiles, and forced accessibility tree export.
  - **Chromium / Web Engines**: Detects engine helpers (`chrome-sandbox`, `chrome_crashpad_handler`, `v8_context_snapshot.bin`, `resources.pak`) or ELF symbols `ChromeMain` / `libcontent`. Configures remote debugging protocols (CDP), Ozone Wayland, and user-data directories.
  - **Electron**: Detects unpacked `resources/app` directories, `resources/app.asar`, or ELF symbol `ELECTRON_RUN_AS_NODE`. Configures Ozone Wayland and routes UI accessibility to AT-SPI2.
  - **Qt / KDE**: Detects `qt.conf`, `plugins/platforms`, or dynamic ELF linking to `libQt6`, `libQt5`, `QtCore`, or `QApplication`. Sets `-platform wayland` and forces accessibility bridging.
  - **GTK / Libadwaita**: Detects dynamic ELF linking to `libgtk-4`, `libgtk-3`, or `gtk_init`. Sets Wayland backend and accessibility variables.
  - **Tauri / WebKit**: Detects `tauri.conf.json` or dynamic linking to `libwebkit2gtk` / `webkit_web_view`. Bridges WebKit remote inspector.
  - **Generic**: Standard Wayland platform configuration with zero assumptions.
- **Read-Only Wrapper Unwrapping**: Dynamically parses wrapper scripts and Snap metadata (`meta/snap.yaml`) solely for runtime detection (`$SNAP`, `$HERE`, `$DIR`), while executing original launchers intact so AppArmor and Snap/Flatpak runtime library mounts are preserved.

### 3. Desktop Search & Discovery Pipeline
- **Search Bar Pipeline (`display_search` / `display_search_apps`)**: Direct programmatic pipeline matching the system search bar.
- **XDG Catalog Discovery**: Scans user (`~/.local/share/applications`), system (`/usr/share/applications`), Snap (`/var/lib/snapd/desktop/applications`), and Flatpak catalogs.
- **Multi-Field Weighted Scoring**: Ranks applications by matching query against display `Name`, `GenericName` (e.g. "Web Browser", "Text Editor"), `Exec` command, desktop file stem, `Keywords`, `Categories`, and descriptions.
- **Direct Launch Option**: `display_search(query="...", launch_first=True)` finds the top match and immediately launches it in a single operation.

### 4. Interactive Desktop Shell & Multi-Window Management
- **Integrated Rust Compositor Shell (`desk/src/ui.rs`, `desk/src/state.rs`)**: GPU-composited desktop rendered inside `amice-desk` beneath client windows:
  - **Top Search Bar**: Instant real-time filtering across installed desktop applications with live directory reload.
  - **Category Pills**: Quick category filtering (`All`, `Development`, `Internet`, `Office`, `Graphics`, `Media`, `System`, `Utilities`).
  - **App Grid (App List)**: Responsive multi-column grid of application tiles with SVG/PNG/JPEG system icons and `OnlyShowIn`/`NotShowIn` filtering.
  - **Unified Bottom Dock**: Centered floating pill dock displaying real icons for host GNOME favorites, optional custom pins (`storage/dock.json`), active and minimized windows (with status pills), and the 9-dots "Show Applications" toggle.
- **Compositor Multi-Window Sensing & Control (`native/src/wm.rs`, `native/src/desk.rs`)**: Direct `zwlr_foreign_toplevel_manager_v1` integration paired with exact compositor state publishing (`desk-<socket>.json`) supporting `minimize`, `unminimize`, `maximize`, `unmaximize`, `restore`, `fullscreen`, `focus`, `close`, and `minimize_all`, while sensing `minimized`, `maximized`, `activated`, `visible`, `occluded`, and exact screen bounding boxes.
- **Interactive Shell Inspection**: All Dock buttons, search bar, categories, and App Grid tiles are exposed directly through `display_elements()` and `display_insta_click()`.

### 5. Multi-Engine Unified Inspector & Semantic Input
- **Window-Aware Unified Routing (`native/src/inspector.rs`)**: Automatically targets the active foreground window (falling back to the `amice-desk` shell when all app windows are minimized), shifts window coordinates into global screen space, blocks/warns on minimized targets instead of issuing stale blind clicks, and merges button/layout color extraction (`theme`, `background`, `surface`, `accent`, `foreground`, `border`) directly alongside text and coordinate discovery:
  - **CDP Inspector (`native/src/cdp.rs`)**: High-speed DOM tree extraction via pooled `tokio-tungstenite` WebSockets, CSS computed color resolution, bounding box computation, tab lifecycle management, and off-screen element auto-scroll for web browsers.
  - **AT-SPI2 Inspector (`native/src/atspi_client.rs`)**: Pure-Rust `zbus` accessibility tree inspection for native GTK, Qt, Gecko, and Electron applications, filtering out unmapped `INT32_MIN` widget sentinel extents and paired with in-memory `zwlr_screencopy` pixel sampling for native widget and window layout colors.
- **Off-Screen Auto-Scroll**: When clicking elements marked `in_viewport: false`, `amice` automatically scrolls the target into the center of the viewport before dispatching pointer events.
- **Pure Wayland Virtual Input (`native/src/wayland.rs`, `desk/src/wlr.rs`)**: Direct virtual pointer and keyboard automation over Wayland protocols, keeping the host mouse and keyboard completely undisturbed.

### 6. Headless Session D-Bus & Notification Daemon
- **Session Bus (`dbus-daemon --fork`)**: Dedicated persistent private bus for all child processes in the display.
- **Agent Notifier (`native/src/display.rs`)**: Built-in Rust `zbus` `org.freedesktop.Notifications` service inside `bin/amice notify`, logging alerts to `<project_root>/storage/logs/notifications.jsonl`.

---

## Directory Structure

```
amice/
├── VERSION                     # Single source of truth for semantic version (0.4.0)
├── CHANGELOG.md                # Release notes following Keep a Changelog + SemVer
├── README.md                   # Complete architectural guide & documentation
├── assets/                     # Pointer SVG (`amice_pointer.svg`), liquid-glass frame (`liquid_glass_frame.svg`), & fallback wallpaper (`wallpaper.jpg`)
├── desk/                       # Pure-Rust nested Wayland compositor & desktop shell (`amice-desk`)
│   ├── Cargo.toml              # Smithay, wayland-client/egl, tiny-skia, ttf-parser, resvg, png, zune-jpeg
│   └── src/                    # Host Wayland/EGL backend, compositor state, shell UI, JSON, app sync, wlr
├── native/                     # Primary Rust control plane & rmcp MCP server (`amice`)
│   ├── Cargo.toml              # Rust dependencies (rmcp, wayland-client, atspi, zbus, goblin, tokio-tungstenite)
│   └── src/                    # Native WM, virtual input, screencopy/colors, CDP, AT-SPI2, launcher, desk bridge
├── bin/                        # Compiled binaries (`amice`, `amice-desk`) & MCP wrapper (`amice-mcp`)
└── storage/                    # Strictly isolated in-project runtime storage (gitignored)
    ├── dock.json               # Pinned dock application configuration
    ├── display.json            # Active display runtime state & PIDs
    ├── keyrings/               # Isolated GNOME Keyring storage
    ├── profiles/               # Per-app sandboxed user data & profiles
    └── logs/                   # Notifications, compositor logs, screenshots
```

---

## MCP Tool Reference

The `amice` server exposes a rich suite of MCP tools for agent automation:

### Desktop Lifecycle, Multi-Window & Search
| Tool | Arguments | Description |
|---|---|---|
| `display_status` | *none* | Return active compositor, display PID, Wayland socket, D-Bus bus, and live window summary. |
| `display_windows` | *none* | Sense all open windows with `minimized`, `maximized`, `activated`, `fullscreen`, `visible`, `occluded`, and `bbox`. |
| `display_window` | `action`, `window=""`, `window_id=None`, `app=""` | Run `minimize`, `unminimize`, `maximize`, `unmaximize`, `restore`, `fullscreen`, `focus`, `close`, `minimize_all`, `toggle_minimize`, `toggle_maximize`. |
| `display_start` | `command=""` | Start the nested Wayland display (defaults to Desktop Shell with Dock & App List). |
| `display_stop` | *none* | Gracefully terminate the nested display, private bus, and child applications. |
| `display_launch` | `command` | Launch an application by human name, command, or desktop entry. |
| `display_search` | `query=""`, `category=""`, `limit=20`, `launch_first=False`, `refresh=False` | Universal search pipeline for installed applications (acts as search bar pipeline). |
| `display_search_apps` | *(same as above)* | Alias for `display_search`. |
| `display_dock` | `action="list"`, `launch=""`, `add=""`, `remove=""` | Inspect or manipulate pinned dock applications. |
| `display_applist` | `category=""`, `query=""`, `limit=50` | Query the full catalog of applications in the grid. |

### UI Inspection & Semantic Interaction
| Tool | Arguments | Description |
|---|---|---|
| `display_elements` | `app=""`, `query=""`, `limit=60`, `in_viewport_only=False`, `include_colors=True` | Inspect interactive UI elements on the target or foreground window with window-state sensing, button colors, and layout colors. |
| `display_insta_click` | `name`, `app=""`, `action="click"`, `text=""`, `nth=0` | Locate element by name, auto-scroll into view, block/warn if minimized, and click/type. |
| `display_tabs` | `action="list"`, `target_id=""`, `url=""` | Manage browser tabs (`list`, `switch`, `new`, `close`, `navigate`). |
| `display_scroll` | `dy=10`, `dx=0` | Scroll pointer vertically (`dy`, positive=down) or horizontally (`dx`). |
| `display_screenshot` | `output_path=""` | Capture display screenshot natively via `zwlr_screencopy` to specified path or `storage/logs/`. |

### Direct Input Automation
| Tool | Arguments | Description |
|---|---|---|
| `display_type` | `text` | Type string into focused control via virtual keyboard. |
| `display_key` | `combo` | Send key combo (e.g. `'Return'`, `'Escape'`, `'ctrl+a'`, `'BackSpace'`). |
| `display_click` | `x=None`, `y=None`, `button="left"` | Move and click mouse button at absolute display coordinates. |
| `display_move` | `x`, `y` | Move pointer to absolute coordinates `(x, y)` on the display. |
| `display_batch` | `steps` | Execute sequence of actions (`click`, `type`, `key`, `wait`, `insta_click`). |
| `display_debug` | *none* | Inspect running sockets, debug protocols, and control routes. |

---

## Agent Usage Workflows

### 1. Application Discovery & Launching
```python
# Search for installed applications matching "browser"
result = display_search(query="browser")

# Pipeline: Search and immediately launch the top result into the display
display_search(query="terminal", launch_first=True)

# Or launch directly by human name or command
display_launch("Files")
display_launch("Visual Studio Code")
```

### 2. Semantic UI Interaction with Auto-Scroll
```python
# Discover interactive elements on screen
elements = display_elements(limit=30)

# Click an element semantically by name (auto-scrolls into center if off-screen)
display_insta_click(name="Search", action="click")

# Type text into an input box
display_insta_click(name="Address and search bar", action="set_text", text="https://github.com")

# Press Enter
display_key("Return")
```

### 3. Browser Multi-Tab Lifecycle (CDP)
```python
# List open browser tabs
tabs = display_tabs(action="list")

# Open a new tab
new_tab = display_tabs(action="new", url="https://news.ycombinator.com")

# Switch active tab
display_tabs(action="switch", target_id=new_tab["tab"]["id"])

# Close tab
display_tabs(action="close", target_id=new_tab["tab"]["id"])
```

### 4. Multi-Window Management & State Sensing
```python
# Inspect all open windows with minimized/maximized/active/occluded states
wins = display_windows()

# Maximize, unmaximize, minimize, or switch focus between windows
display_window(action="maximize", app="firefox")
display_window(action="minimize", app="firefox")
display_window(action="focus", app="chromium")

# Minimize all windows to inspect/use the desktop shell or restore from the dock
display_window(action="minimize_all")
```

### 5. Dock & App Grid Management
```python
# Query current dock configuration
dock = display_dock(action="list")

# Launch an app from the dock
display_dock(launch="Files")

# Query the full application list grid for development tools
dev_apps = display_applist(category="Development")
```

---

## Prerequisites & Building

### System Dependencies (Ubuntu / Debian)
```bash
sudo apt update
sudo apt install -y cargo rustc pkg-config libwayland-dev libegl-dev libxkbcommon-dev dbus-x11 gnome-keyring at-spi2-core
```

### Build, Register & Run
```bash
# Build native control plane and nested compositor
cargo build --release --manifest-path native/Cargo.toml && cp native/target/release/amice bin/amice
cargo build --release --manifest-path desk/Cargo.toml && cp desk/target/release/amice-desk bin/amice-desk

# Register ~/.local/bin/amice-connector and ~/.gemini/config/mcp_config.json automatically
./bin/amice install

# Or invoke the stdio MCP entrypoint directly
./bin/amice-mcp

# Or start / inspect the nested desktop from CLI
./bin/amice start
./bin/amice status
./bin/amice stop
```
