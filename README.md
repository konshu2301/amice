# amice v0.0.1

A universal, sandbox-safe agent-desktop runtime environment with complete layout and control mapping.

## Core Architectural Guarantees

1. **Strict Sandbox Preservation & In-Project Isolation**:
   - Zero `--no-sandbox` flags. Linux kernel namespaces, Zygote processes, and AppArmor profiles remain 100% active.
   - Dedicated SecretService / GNOME Keyring daemon running on a private persistent D-Bus session with storage strictly inside `<project_root>/storage/keyrings/`.
   - Host configuration and credentials (`~/.config`, `~/.local/share/keyrings`) are never touched or modified.

2. **Universal Dynamic Runtime Engine**:
   - Zero hardcoded application names or static binary paths.
   - Dynamic runtime discovery: inspects ELF shared libraries, symbols (`QApplication`, `libgtk`, `XRE_main`, `ELECTRON_RUN_AS_NODE`, `libwebkit2gtk`, `ChromeMain`), package framework layouts, and recursive shell wrappers.
   - Universal XDG desktop entry resolution: standard search across system and user application directories.
   - Native Desktop Search Pipeline (`display_search` / `display_search_apps`): acts as the pipeline for the system search bar, dynamically discovering, ranking, and launching applications across user, system, Snap, and Flatpak catalogs without needing shell commands (`snap list`, `dpkg`, `find`).
   - First-class support for all major desktop and web GUI runtime families:
     - **Chromium / Web Engines**: Remote debugging protocol (CDP) for high-speed DOM extraction, viewport tracking, auto-scroll, and tab lifecycle management.
     - **Electron**: Automated Ozone Wayland configuration and accessibility tree routing.
     - **Gecko**: Native Wayland flags, isolated profile directories, and AT-SPI2 DOM export.
     - **Qt / KDE**: Native Wayland platform bridge and full AT-SPI2 accessibility tree export.
     - **GTK / Libadwaita**: Wayland backend and accessibility bridge.
     - **Tauri / WebKit**: WebKitGTK inspector integration.

3. **Isolated Nested Display & Input Automation**:
   - Isolated Wayland compositor (`cage`) running on dedicated nested sockets.
   - Pure Wayland virtual pointer and keyboard navigation via `wlrctl` and `wtype`.
   - Headless notification daemon implementing `org.freedesktop.Notifications` to prevent compositor crashes and capture application notifications.
   - Coordinate-free, semantic automation with automatic off-screen target scrolling into viewport center.

## Directory Structure
```
amice-v0.0.1/
├── README.md
├── window/             # Session management & sandboxed execution
│   ├── display.py      # Wayland nested compositor lifecycle & private D-Bus
│   ├── launcher.py     # Universal runtime detector, desktop resolution & sandbox launcher
│   ├── keyring.py      # Isolated in-project SecretService / GNOME Keyring daemon
│   ├── notify.py       # Isolated headless notification daemon
│   └── apps.json       # Optional user override registry (defaults to empty)
├── inspector/          # Layout & UI extraction engine
│   ├── unified.py      # Unified inspector router
│   ├── atspi.py        # Universal Linux AT-SPI2 accessibility inspector
│   └── cdp.py          # Browser DOM tree, viewport & tab inspector
├── input/              # Virtual pointer & keyboard drivers
│   └── driver.py       # High-precision Wayland pointer & keyboard automation
└── mcp/                # FastMCP tools interface
    └── server.py       # MCP tool definitions
```
