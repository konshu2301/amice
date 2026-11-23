# amice v0.0.1 (Architecture & Roadmap)

A clean, sandbox-safe agent-desktop runtime environment with complete layout and control mapping.

## Goals

1. **Strict Sandbox Preservation**:
   - Zero `--no-sandbox` flags. Keep Linux user namespaces and AppArmor profiles fully functional.
   - Run apps with `--password-store=basic` and isolated disposable profiles (`/tmp/amice-run-*`) to ensure host GNOME keyrings and credentials are never touched.

2. **Unified UI & Layout Mapping**:
   - Multi-tier inspector:
     - **AT-SPI2**: GTK, Qt, native desktop widgets.
     - **CDP (Chrome DevTools Protocol)**: Chromium, Brave, Electron (DOM hierarchy, bounding boxes, attributes).
     - **WebKit Inspector**: WebKitGTK / Tauri applications (e.g. Cline).
   - Exact pixel bounding boxes `(x, y, width, height)` and center target coordinates `(x, y)` for high-precision interactions.

3. **Isolated Nested Display**:
   - Wayland compositor (`cage`) running on an isolated virtual socket (`wayland-1`).
   - Pure headless/nested virtual pointer and keyboard navigation via Wayland protocols (`wlrctl`, `wtype`).
   - Clean startup and teardown of private D-Bus sessions and accessibility registries.

## Directory Structure
```
amice-v0.0.1/
├── README.md
├── window/             # Process management & sandboxed execution
│   ├── display.py    # Wayland nested compositor lifecycle
│   └── launcher.py   # Secure app launching & argument normalizer
├── inspector/        # Layout & button extraction engine
│   ├── atspi.py      # Native AT-SPI2 widget extractor
│   ├── cdp.py        # Chromium CDP DOM tree & box model extractor
│   └── webkit.py     # WebKitGTK inspector bridge
├── input/            # Virtual pointer & keyboard drivers
│   └── driver.py     # wlrctl & wtype high-precision input
└── mcp/              # FastMCP tools interface
    └── server.py     # MCP tool definitions
```
