# amice v0.4.1

**A Universal, Sandbox-Preserving Agent-Desktop Runtime Environment — Single Pure-Rust Binary (`amice`) Combining the Control Plane, MCP Server, and Nested Wayland Compositor.**

---

## Overview

`amice` provides autonomous AI coding assistants, computer-use agents, and automation frameworks with a clean, dedicated desktop operating environment.

Unlike traditional browser-only automation or fragile vision-based screenshot loops, `amice` runs a **100% pure-Rust single-crate architecture** (`bin/amice`) with zero Python, GTK, `labwc`, `winit`, or external CLI helper dependencies:

- **Integrated Nested Wayland Compositor & Shell (`src/desk/`, invoked via `amice desk`)**: Built on Smithay 0.7 running directly on `wayland-client` + `wayland-egl` + hardware OpenGL ES. Renders rounded desktop corners, server-side window decorations, an integrated Dock synced with GNOME favorites & running windows, real-time App Grid & Search Bar filtered by `OnlyShowIn`/`NotShowIn`, GPU-resident textures, wallpaper (`assets/wallpaper.jpg`), SVG pointer (`assets/amice_pointer.svg`), liquid-glass perimeter control frame (`assets/liquid_glass_frame.svg`), and keystroke HUD card.
- **Native Control Plane & MCP Server (`src/`, invoked via `amice mcp` / `bin/amice-mcp`)**: Official `rmcp` stdio MCP server optimized for both large and compact (2B) models, direct Unix-socket compositor control plane (`ctl-<socket>.sock` & `desk-<socket>.json`), private D-Bus / GNOME Keyring supervision & `zbus` notification daemon, and unified UI/color inspection (CDP WebSockets + pure-Rust AT-SPI2 + raw compositor RGB sampling).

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
- **Search Bar Pipeline (`display_search`)**: Direct programmatic pipeline querying the live compositor app catalog (with offline `amice desk --apps` fallback).
- **XDG Catalog Discovery**: Scans user (`~/.local/share/applications`), system (`/usr/share/applications`), Snap (`/var/lib/snapd/desktop/applications`), and Flatpak catalogs (`OnlyShowIn`/`NotShowIn`/`TryExec` aware).
- **Multi-Field Weighted Scoring**: Ranks applications by matching query against display `Name`, `GenericName` (e.g. "Web Browser", "Text Editor"), `Exec` command, desktop file stem, `Keywords`, `Categories`, and descriptions.
- **Direct Launch Option**: `display_search(query="...", launch_first=True)` finds the top match and launches it directly, waiting until the window maps.

### 4. Interactive Desktop Shell & Multi-Window Management
- **Integrated Rust Compositor Shell (`src/desk/ui.rs`, `src/desk/state.rs`)**: GPU-composited desktop rendered inside `amice desk` beneath client windows:
  - **Top Search Bar**: Instant real-time filtering across installed desktop applications with live directory reload.
  - **Category Pills**: Quick category filtering (`All`, `Development`, `Internet`, `Office`, `Graphics`, `Media`, `System`, `Utilities`).
  - **App Grid (App List)**: Responsive multi-column grid of application tiles with SVG/PNG/JPEG system icons and `OnlyShowIn`/`NotShowIn` filtering.
  - **Unified Bottom Dock**: Centered floating pill dock displaying real icons for host GNOME favorites, optional custom pins (`storage/dock.json`), active and minimized windows (with status pills), and the 9-dots "Show Applications" toggle.
- **Agent-Control Perimeter Lock**: Gated liquid-glass frame gradient & host input lock (`display_control` `"take"` / `"release"`, with transient auto-lease during input/automation calls).
- **Compositor Multi-Window Sensing & Control (`src/wm.rs`, `src/client.rs`)**: Direct state & Unix-socket control (`desk-<socket>.json` + `ctl-<socket>.sock`) supporting `minimize`, `unminimize`, `maximize`, `unmaximize`, `restore`, `fullscreen`, `focus`, `close`, and `minimize_all`, while sensing `minimized`, `maximized`, `activated`, `visible`, `occluded`, `has_ssd`, and exact screen bounding boxes.
- **Interactive Shell Inspection**: All Dock buttons, search bar, categories, and App Grid tiles are exposed directly through `display_elements()` and `display_insta_click()`.

### 5. Multi-Engine Unified Inspector & Semantic Input
- **Window-Aware Unified Routing (`src/inspector.rs`)**: Automatically targets the active foreground window (falling back to the `amice-desk` shell when all app windows are minimized), shifts window coordinates into global screen space, blocks/warns on minimized targets instead of issuing stale blind clicks, and merges button/layout color extraction (`theme`, `background`, `surface`, `accent`, `foreground`, `border`) directly alongside text and coordinate discovery:
  - **CDP Inspector (`src/cdp.rs`)**: High-speed DOM tree extraction via pooled `tokio-tungstenite` WebSockets, CSS computed color resolution, bounding box computation, `Page.navigate` & tab lifecycle management, and off-screen element auto-scroll for web browsers.
  - **AT-SPI2 Inspector (`src/atspi_client.rs`)**: Pure-Rust `zbus` accessibility tree inspection for native GTK, Qt, Gecko, and Electron applications, paired with raw compositor framebuffer pixel sampling (`src/colors.rs`) for native widget and window layout colors.
- **Off-Screen Auto-Scroll**: When clicking elements marked `in_viewport: false`, `amice` automatically scrolls the target into the center of the viewport before dispatching pointer events.
- **Direct Compositor Virtual Input (`src/client.rs`, `src/desk/ctl.rs`)**: Smooth eased pointer movement, ASCII + dynamic XKB Unicode text injection, in-memory key HUD cards, and key combos over the compositor control socket without touching host input devices.

### 6. Headless Session D-Bus & Notification Daemon
- **Session Bus (`dbus-daemon --fork`)**: Dedicated persistent private bus for all child processes in the display.
- **Agent Notifier (`src/display.rs`)**: Built-in Rust `zbus` `org.freedesktop.Notifications` service inside `bin/amice notify`, logging alerts to `<project_root>/storage/logs/notifications.jsonl`.

---

## Directory Structure

```
amice/
├── VERSION                     # Single source of truth for semantic version (0.4.1)
├── CHANGELOG.md                # Release notes following Keep a Changelog + SemVer
├── README.md                   # Complete architectural guide & documentation
├── Cargo.toml                  # Unified Rust binary crate (control plane, MCP server, compositor)
├── assets/                     # Pointer SVG (`amice_pointer.svg`), liquid-glass frame (`liquid_glass_frame.svg`), & wallpaper (`wallpaper.jpg`)
├── src/                        # Single-crate source (`main.rs`, `mcp_server.rs`, `display.rs`, `client.rs`, `wm.rs`, `inspector.rs`, `cdp.rs`, `atspi_client.rs`, `colors.rs`, `launcher.rs`, `paths.rs`, `desk/`)
├── bin/                        # Compiled single binary (`amice`) & auto-building MCP wrapper (`amice-mcp`)
└── storage/                    # Strictly isolated in-project runtime storage (gitignored)
    ├── dock.json               # Pinned dock application configuration
    ├── display.json            # Active display runtime state & PIDs
    ├── keyrings/               # Isolated GNOME Keyring storage
    ├── profiles/               # Per-app sandboxed user data & profiles
    └── logs/                   # Notifications, compositor logs, screenshots
```

---

## MCP Tool Reference

The `amice` server exposes 22 self-described MCP tools tuned for reliable agent automation (including compact small-model schemas, high-throughput batching, alias normalization, launch readiness waits, and recovery hints):

### Desktop Lifecycle, Multi-Window & Search
| Tool | Arguments | Description |
|---|---|---|
| `display_status` | *none* | Return active compositor, display PID, Wayland socket, agent-control mode, and live window summary. |
| `display_windows` | *none* | Sense all open windows with `minimized`, `maximized`, `activated`, `fullscreen`, `visible`, `occluded`, and `bbox`. |
| `display_window` | `action`, `window=""`, `window_id=None`, `app=""` | Run `focus`, `minimize`, `unminimize`, `maximize`, `unmaximize`, `restore`, `fullscreen`, `unfullscreen`, `close`, `minimize_all`, `toggle_minimize`, `toggle_maximize`. |
| `display_control` | `action="status"` | Lock (`take`), unlock (`release`), or inspect (`status`) agent control mode and liquid-glass gradient. |
| `display_start` | `command=""` | Start the nested Wayland display (defaults to Desktop Shell with Dock & App Grid). |
| `display_stop` | *none* | Gracefully terminate the nested display, private bus, and child applications. |
| `display_launch` | `command` | Launch an application by name, desktop ID, or command, waiting for its window and CDP readiness. |
| `display_search` | `query=""`, `category=""`, `limit=15`, `launch_first=False`, `refresh=False` | Search installed desktop apps with optional immediate launch of the top match. |
| `display_dock` | `action="list"`, `launch=""`, `add=""`, `remove=""` | List, launch, pin (`add`), or unpin (`remove`) dock applications. |
| `display_applist` | `category=""`, `query=""`, `limit=25` | Query the catalog of applications in the App Grid. |

### UI Inspection & Semantic Interaction
| Tool | Arguments | Description |
|---|---|---|
| `display_elements` | `app=""`, `query=""`, `role=""`, `limit=30`, `in_viewport_only=True`, `include_colors=True` | Inspect visible UI elements on the target or foreground window with window state, button colors, and layout colors. |
| `display_insta_click` | `name`, `app=""`, `action="click"`, `text=""`, `submit=False`, `nth=0` | Locate element by name, auto-scroll into view, and click/type (returning available elements if missing). |
| `display_tabs` | `action="list"`, `target_id=""`, `url=""` | Manage browser tabs (`list`, `navigate`, `new`, `switch`, `close`). |
| `display_scroll` | `dy=10`, `dx=0` | Scroll vertically (`dy`, positive=down) or horizontally (`dx`). |
| `display_screenshot` | `output_path=""`, `crop=None`, `max_width=None`, `inline_image=False` | Capture display PNG screenshot directly from the compositor with optional `crop`, `max_width` downscale, and `inline_image` attachment. |

### Direct Input Automation
| Tool | Arguments | Description |
|---|---|---|
| `display_type` | `text` | Type string (ASCII or Unicode) into focused control via compositor. |
| `display_key` | `combo` | Send key combo (e.g. `'Return'`, `'Escape'`, `'ctrl+a'`, `'BackSpace'`). |
| `display_click` | `x=None`, `y=None`, `button="left"` | Move and click mouse button at absolute display coordinates. |
| `display_move` | `x`, `y` | Move pointer smoothly to absolute coordinates `(x, y)` on the display. |
| `display_drag` | `x1, y1, x2, y2`, `button="left"`, `steps=12` | Press button at `(x1, y1)`, drag smoothly across intermediate steps, and release at `(x2, y2)`. |
| `display_batch` | `steps`, `fast=False`, `compact=True` | Execute action sequence (`click`, `move`, `drag`, `stroke`, `clicks`, `down`, `up`, `type`, `key`, `wait`, `insta_click`) with optional non-gliding `fast` mode and compact output. |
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
# Build unified single-crate release binary
cargo build --release && cp target/release/amice bin/amice

# Register ~/.local/bin/amice-connector and ~/.gemini/config/mcp_config.json automatically
./bin/amice install

# Or invoke the stdio MCP entrypoint directly
./bin/amice-mcp

# Or start / inspect the nested desktop from CLI
./bin/amice start
./bin/amice status
./bin/amice stop
```
