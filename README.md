# amice v0.4.10

**A Universal, Sandbox-Preserving Agent-Desktop Runtime Environment — Single Pure-Rust Binary (`amice`) Combining the Control Plane, MCP Server, and Nested Wayland Compositor.**

> **Status: alpha prototype.** Works end to end on the author's machine, but it has no integration tests or CI, no hardened sandbox, and has not been tested across distros or GPUs. Not for production use, sensitive data, or untrusted agents. Expect breaking changes before 1.0.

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
- **Zero Host Credential Pollution**: Runs a dedicated SecretService / GNOME Keyring daemon attached to an isolated private D-Bus bus for native apps that support Secret Service, keeping their passwords, auth tokens, and encryption keys inside `<project_root>/storage/keyrings/`. Chromium and Electron apps launch with `--password-store=gnome-libsecret` backed by the auto-unlocked `login` keyring in `<project_root>/storage/keyrings/` (via `--unlock`), keeping browser encryption keys out of `<project_root>/storage/profiles/<app>/` without `gcr-prompter` hangs. Confined Snap/Flatpak launchers automatically connect to the user systemd session bus for scope tracking while keeping isolated profiles.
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
- **Search Bar Pipeline (`display_apps`)**: Direct programmatic pipeline querying the live compositor app catalog (with offline `amice desk --apps` fallback).
- **XDG Catalog Discovery**: Scans user (`~/.local/share/applications`), system (`/usr/share/applications`), Snap (`/var/lib/snapd/desktop/applications`), and Flatpak catalogs (`OnlyShowIn`/`NotShowIn`/`TryExec` aware).
- **Multi-Field Weighted Scoring**: Ranks applications by matching query against display `Name`, `GenericName` (e.g. "Web Browser", "Text Editor"), `Exec` command, desktop file stem, `Keywords`, `Categories`, and descriptions.
- **Direct Launch Option**: `display_apps(action="launch", query="...")` launches an app by name, desktop ID or command, waiting until the window maps.

### 4. Interactive Desktop Shell & Multi-Window Management
- **Integrated Rust Compositor Shell (`src/desk/ui.rs`, `src/desk/state.rs`)**: GPU-composited desktop rendered inside `amice desk` beneath client windows:
  - **Top Search Bar**: Instant real-time filtering across installed desktop applications with live directory reload.
  - **Category Pills**: Quick category filtering (`All`, `Development`, `Internet`, `Office`, `Graphics`, `Media`, `System`, `Utilities`).
  - **App Grid (App List)**: Responsive multi-column grid of application tiles with SVG/PNG/JPEG system icons and `OnlyShowIn`/`NotShowIn` filtering.
  - **Unified Bottom Dock**: Centered floating pill dock displaying real icons for host GNOME favorites, optional custom pins (`storage/dock.json`), active and minimized windows (with status pills), and the 9-dots "Show Applications" toggle.
- **Agent-Control Perimeter Lock**: Gated liquid-glass frame gradient & host input lock (`display_session` `"take"` / `"release"`, with transient auto-lease during input/automation calls).
- **Compositor Multi-Window Sensing & Control (`src/wm.rs`, `src/client.rs`)**: Direct state & Unix-socket control (`desk-<socket>.json` + `ctl-<socket>.sock`) supporting `minimize`, `unminimize`, `maximize`, `unmaximize`, `restore`, `fullscreen`, `focus`, `close`, and `minimize_all`, while sensing `minimized`, `maximized`, `activated`, `visible`, `occluded`, `has_ssd`, and exact screen bounding boxes.
- **Interactive Shell Inspection**: All Dock buttons, search bar, categories, and App Grid tiles are exposed directly through `display_elements` and `display_act`.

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
├── VERSION                     # Single source of truth for semantic version (0.4.10)
├── CHANGELOG.md                # Release notes following Keep a Changelog + SemVer
├── README.md                   # Complete architectural guide & documentation
├── Cargo.toml                  # Unified Rust binary crate (control plane, MCP server, compositor)
├── assets/                     # Pointer SVG (`amice_pointer.svg`), liquid-glass frame (`liquid_glass_frame.svg`), & wallpaper (`wallpaper.jpg`)
├── src/                        # Single-crate source (`main.rs`, `mcp_server.rs`, `mcp_server/`, `snapshot.rs`, `display.rs`, `client.rs`, `wm.rs`, `inspector.rs`, `cdp.rs`, `atspi_client.rs`, `colors.rs`, `launcher.rs`, `paths.rs`, `desk/`)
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

The `amice` server exposes 7 tools. Replies are compact one-line text; errors set MCP `isError` and read `error: ... · hint: ...`, and unknown parameters are reported as an `ignored: …` line instead of being dropped. Actions return what changed on screen (a screen diff or the new screen state), so a separate look call is rarely needed.

| Tool | Main arguments | Description |
|---|---|---|
| `display_session` | `action=status\|start\|stop\|take\|release`, `command` | Display lifecycle and agent input control. `stop` closes all apps; `take` locks host input to the agent (liquid-glass frame) and `release` returns it. |
| `display_windows` | `action=list\|status\|debug\|focus\|minimize\|unminimize\|maximize\|unmaximize\|restore\|fullscreen\|unfullscreen\|close\|minimize_all`, `window` | List windows with state and bounds, or act on one (window id, or title/app substring; empty = active window). |
| `display_apps` | `action=search\|launch\|dock\|pin\|unpin`, `query`, `category`, `limit`, `skip`, `detail` | Search installed apps (pinned first, pageable), launch one and wait for its window, and manage the Dock. |
| `display_elements` | `app`, `in`, `ref`, `find`, `role`, `text`, `detail`, `depth`, `limit`, `skip`, `changes` | Read the active window as a compact tree with stable refs (`e34`): screen + page map by default, plus scoped views, search, and diffs. Read-only. |
| `display_act` | `steps=[{action, ref\|name\|at, ...}]`, `fast` | Run input steps in order: `click`, `double_click`, `type`, `set_text`, `key`, `scroll`, `move`, `drag`, `stroke`, `clicks`, `down`, `up`, `wait` (`duration` in seconds). A failed step stops the rest. |
| `display_screenshot` | `crop=[x,y,w,h]`, `max_width`, `inline_image`, `output_path` | PNG screenshot from the compositor (click coordinates use the full display size). |
| `display_tabs` | `action=list\|navigate\|new\|switch\|close`, `target_id`, `url` | Browser tabs via CDP, with short handles `t1`, `t2`, … (Chromium-based browsers only). |

---

## Agent Usage Workflows

### 1. Application Discovery & Launching
```python
display_apps(action="search", query="browser")
display_apps(action="launch", query="Files")              # waits for the window, returns its screen tree
display_apps(action="launch", query="Visual Studio Code")
```

### 2. Semantic UI Interaction
```python
display_elements()                                        # screen + page map, refs like e34
display_elements(find="Search")                           # locate by visible text
display_act(steps=[{"action": "click", "ref": "e7"}])     # off-screen elements are scrolled into view
display_act(steps=[
    {"action": "set_text", "name": "Address and search bar", "text": "https://github.com"},
    {"action": "key", "combo": "Return"},
])
```

### 3. Browser Tabs (CDP)
```python
display_tabs(action="list")                               # t1, t2, ...
display_tabs(action="new", url="https://news.ycombinator.com")
display_tabs(action="switch", target_id="t2")
display_tabs(action="close", target_id="t2")
```

### 4. Multi-Window Management
```python
display_windows()                                         # all windows with minimized/maximized/active state
display_windows(action="maximize", window="firefox")
display_windows(action="focus", window="chromium")
display_windows(action="minimize_all")                    # back to the desktop shell
```

### 5. Dock & App Grid
```python
display_apps(action="dock")                               # running apps are marked with *
display_apps(action="pin", query="Files")
display_apps(category="Development")                      # browse the app grid by category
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
