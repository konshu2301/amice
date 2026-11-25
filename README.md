# amice v0.3.5

**A Universal, Sandbox-Preserving Agent-Desktop Runtime Environment — Native Rust Control Plane + GTK3 Layer-Shell Desktop.**

---

## Overview

`amice` provides autonomous AI coding assistants, computer-use agents, and automation frameworks with a clean, dedicated desktop operating environment.

Unlike traditional browser-only automation or fragile vision-based screenshot loops, `amice` pairs a **native Rust control plane (`native/`, compiled binary `bin/amice`)** with a **GTK3 Layer-Shell interactive desktop (`window/shell.py`)**: an **isolated nested Wayland stacking compositor (`labwc`, with `cage` fallback)**, **direct Wayland multi-window/input/screencopy protocols (`wayland-client`)**, a **private D-Bus session, Keyring, and built-in Rust notification daemon (`zbus`)**, a **unified window-aware UI & color inspector (CDP WebSockets + pure-Rust AT-SPI2 + in-memory RGB pixel sampling)**, and a **9 ms stdio `rmcp` MCP server**.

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
- **Background Layer-Shell Desktop (`window/shell.py`)**: Anchors cleanly beneath application windows (`GtkLayerShell.Layer.BOTTOM` under `labwc`), surfacing automatically whenever windows float or minimize:
  - **Top Search Bar**: Instant real-time filtering across all installed applications.
  - **Category Pills**: Quick category filtering (`All`, `Development`, `Internet`, `Office`, `Graphics`, `Media`, `System`, `Utilities`).
  - **App Grid (App List)**: Responsive multi-column grid of application tiles with real system icons.
  - **Live Running-Windows Strip**: Dedicated pill bar above the stationary Dock displaying active, maximized (`[□]`), and minimized (`[—]`) windows for one-click focus/restore/minimize toggling.
  - **Stationary Bottom Dock**: Centered pinned favorite launchers paired with the 9-dots "Show Applications" toggle.
- **Compositor Multi-Window Sensing & Control (`window/wm.py`, `bin/amice-toplevel`)**: Direct `zwlr_foreign_toplevel_manager_v1` integration supporting `minimize`, `unminimize`, `maximize`, `unmaximize`, `restore`, `fullscreen`, `focus`, `close`, and `minimize_all`, while sensing `minimized`, `maximized`, `activated`, `visible`, `occluded`, and centered floating screen bounding boxes.
- **100% AT-SPI2 Semantic Accessibility**: All shell buttons, dock icons, running-window pills, app tiles, and search entries export full accessibility nodes, allowing agents to click icons or type in search semantically via `display_insta_click()`.

### 5. Multi-Engine Unified Inspector & Semantic Input
- **Window-Aware Unified Routing (`inspector/unified.py`)**: Automatically targets the active foreground window (falling back to the desktop shell when all app windows are minimized), shifts centered floating window coordinates into global screen space, blocks/warns on minimized targets instead of issuing stale blind clicks, and merges button/layout color extraction (`theme`, `background`, `surface`, `accent`, `foreground`, `border`) directly alongside text and coordinate discovery:
  - **CDP Inspector (`inspector/cdp.py`)**: High-speed DOM tree extraction, CSS computed color resolution, bounding box computation, tab lifecycle management, and off-screen element auto-scroll for web browsers.
  - **AT-SPI2 Inspector (`inspector/atspi.py`)**: Universal Linux accessibility tree inspection for native GTK, Qt, Gecko, and Electron applications, filtering out unmapped `INT32_MIN` widget sentinel extents and paired with in-memory `grim` PPM compositor pixel sampling for native widget and window layout colors.
- **Off-Screen Auto-Scroll**: When clicking elements marked `in_viewport: false`, `amice` automatically scrolls the target into the center of the viewport before dispatching pointer events.
- **Pure Wayland Virtual Input (`input/driver.py`)**: Direct virtual pointer and keyboard automation using Wayland protocols (`wlrctl`, `wtype`), keeping the host mouse and keyboard completely undisturbed.

### 6. Headless Session D-Bus & Notification Daemon
- **Session Bus (`dbus-daemon --fork`)**: Dedicated persistent private bus for all child processes in the display.
- **Agent Notifier (`window/notify.py`)**: Implements `org.freedesktop.Notifications` to prevent desktop notification service crashes inside kiosk compositors, while logging all alerts to `<project_root>/storage/logs/notifications.jsonl`.

---

## Directory Structure

```
amice/
├── VERSION                     # Single source of truth for semantic version (0.3.5)
├── CHANGELOG.md                # Release notes following Keep a Changelog + SemVer
├── README.md                   # Complete architectural guide & documentation
├── native/                     # Primary Rust control plane & rmcp MCP server
│   ├── Cargo.toml              # Rust dependencies (rmcp, wayland-client, atspi, zbus, goblin)
│   └── src/                    # Native WM, virtual input, screencopy/colors, CDP, AT-SPI2, launcher
├── bin/                        # Compiled native binary (bin/amice), MCP wrapper (amice-mcp), helpers
├── window/                     # Session management, WM & desktop execution
│   ├── display.py              # Wayland compositor lifecycle (labwc/cage), D-Bus activation & keyring
│   ├── wm.py                   # Foreign-toplevel window manager & window-state/bbox sensor
│   ├── launcher.py             # Universal runtime detection, XDG search pipeline & sandbox launcher
│   ├── shell.py                # Native Desktop Shell (Window Strip + Dock + App Grid + Search Bar)
│   ├── hud.py                  # On-screen keystroke card (click-through overlay under the pointer)
│   ├── assets/                 # Desktop assets (wallpaper_tahoe_blue.png)
│   ├── keyring.py              # Isolated in-project SecretService / GNOME Keyring daemon
│   ├── notify.py               # Headless notification daemon (org.freedesktop.Notifications)
│   ├── protocols/              # Wayland protocol XML specifications
│   ├── src/                    # C helper sources (amice_toplevel.c)
│   └── apps.json               # Optional user override registry (defaults to empty {})
├── inspector/                  # Multi-engine layout & control inspection
│   ├── unified.py              # Window-aware unified inspector router
│   ├── atspi.py                # Universal Linux AT-SPI2 accessibility tree inspector
│   └── cdp.py                  # Chrome DevTools Protocol DOM & tab inspector
├── input/                      # Wayland virtual input automation
│   └── driver.py               # Semantic & coordinate pointer/keyboard driver (wlrctl, wtype)
├── mcp/                        # FastMCP tools interface
│   ├── server.py               # Stdio MCP tool definitions
│   └── install.py              # Antigravity connector & mcp_config.json installer
└── storage/                    # Strictly isolated in-project storage
    ├── dock.json               # Pinned dock application configuration
    ├── display.json            # Active display runtime state & PIDs
    ├── labwc/                  # Generated isolated labwc rc.xml & theme configuration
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
| `display_screenshot` | `output_path=""` | Capture display screenshot via `grim` to specified path or `storage/logs/`. |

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

## Prerequisites & Installation

### System Dependencies (Ubuntu / Debian)
```bash
sudo apt update
sudo apt install -y labwc cage wlrctl wtype grim dbus-x11 gnome-keyring python3-gi gir1.2-gtk-3.0 gir1.2-gtklayershell-0.1 gir1.2-atspi-2.0 libwayland-dev wayland-protocols
```

### Python Dependencies
```bash
pip install websocket-client
# FastMCP server dependency (optional, for MCP interface):
pip install fastmcp
```

### Starting & Registering the MCP Server
```bash
# Register ~/.local/bin/amice-connector and ~/.gemini/config/mcp_config.json automatically
python3 -m mcp.install

# Or invoke the stdio MCP entrypoint directly
./bin/amice-mcp

# Or start the desktop shell directly in the nested display
python3 -m window.display start
```
