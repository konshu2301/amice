"""
mcp.server - FastMCP server for amice v0.2.0.

Exposes tools for the agent to:
- Manage the isolated nested Wayland display (cage)
- Inspect UI elements across apps via AT-SPI2 and Chrome DevTools Protocol
- Perform precision mouse and keyboard automation without interrupting the host desktop
"""

import json
import os
import shlex
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any, Dict, List, Optional

try:
    from mcp.server.fastmcp import FastMCP
except ImportError:
    try:
        from mcp.server.mcpserver import MCPServer as FastMCP
    except ImportError:
        FastMCP = None

from window import display
from inspector.unified import UnifiedInspector
from input.driver import WaylandInputDriver


PROJECT_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_VERSION = "0.2.0"


def get_version() -> str:
    """Return the package version from repo VERSION file."""
    ver_file = PROJECT_ROOT / "VERSION"
    if ver_file.is_file():
        val = ver_file.read_text(encoding="utf-8").strip()
        if val:
            return val
    return DEFAULT_VERSION


AMICE_INSTRUCTIONS = """amice provides an isolated nested Wayland display session (labwc / cage) for the agent.
Apps launched inside the display run in a dedicated sandbox with an isolated GNOME Keyring,
private D-Bus session, and separate profiles stored under <project_root>/storage/.

Agent Workflow:
1. Search / discover installed applications: display_search(query="browser")
2. Launch target app: display_launch("<app_name>") or display_search(query="...", launch_first=True)
3. Check display & window states: display_status(), display_windows()
4. Manage multiple windows: display_window(action="minimize|unminimize|maximize|unmaximize|restore|focus|close|minimize_all", window="...")
5. Inspect UI elements (active foreground window by default): display_elements(query="...")
6. Interact semantically: display_insta_click(name="...", text="...")
7. Direct input if needed: display_click(x, y), display_type("..."), display_key("...")
"""

if FastMCP:
    mcp = FastMCP("amice", instructions=AMICE_INSTRUCTIONS)
else:
    mcp = None


def _get_driver() -> WaylandInputDriver:
    return WaylandInputDriver()


def _get_inspector() -> UnifiedInspector:
    return UnifiedInspector()


def display_status() -> Dict[str, Any]:
    """Return the active amice display state, compositor, window summary, and metadata."""
    st = display.status()
    st["version"] = get_version()
    if st.get("running"):
        from window.wm import list_windows
        win_snap = list_windows(wayland_socket=st.get("socket"), include_atspi=False)
        st["windows"] = {
            "multiwindow_supported": win_snap.get("multiwindow_supported", False),
            "count": win_snap.get("count", 0),
            "minimized_count": win_snap.get("minimized_count", 0),
            "maximized_count": win_snap.get("maximized_count", 0),
            "active_window": win_snap.get("active_window"),
            "list": win_snap.get("windows", []),
        }
    return st


def display_windows() -> Dict[str, Any]:
    """
    Sense all open compositor windows and their states:
    id, app_id, app, title, minimized, maximized, activated, fullscreen, visible, occluded, and bbox.
    """
    from window.wm import list_windows
    return list_windows(include_atspi=True)


def display_window(
    action: str,
    window: str = "",
    window_id: Optional[int] = None,
    app: str = "",
) -> Dict[str, Any]:
    """
    Manage multi-window state inside the amice display.
    Actions:
    - 'minimize', 'unminimize', 'maximize', 'unmaximize', 'restore'
    - 'fullscreen', 'unfullscreen', 'focus' (or 'activate'), 'close'
    - 'minimize_all', 'toggle_minimize', 'toggle_maximize'
    """
    from window.wm import window_action
    return window_action(
        action=action,
        window=window or None,
        window_id=window_id,
        app=app or None,
    )


def display_search(
    query: str = "",
    category: str = "",
    limit: int = 20,
    launch_first: bool = False,
    refresh: bool = False
) -> Dict[str, Any]:
    """
    Search installed desktop applications like the system search bar.
    Acts as an application discovery and launch pipeline:
    - Queries all standard XDG application catalogs (~/.local/share/applications, /usr/share/applications, Snaps, Flatpaks).
    - Ranks results by matching query against Name, GenericName, Keywords, Categories, Executable command, and Comments.
    - If query is empty, lists all installed launchable applications on the machine.
    - If launch_first=True, immediately launches the top matching application into the isolated amice display.
    """
    from window.launcher import search_applications, get_installed_applications
    all_apps = get_installed_applications(force_refresh=refresh)
    matches = search_applications(query=query, category=category, limit=limit, force_refresh=refresh)
    res: Dict[str, Any] = {
        "ok": True,
        "query": query,
        "count": len(matches),
        "total_installed": len(all_apps),
        "applications": matches
    }
    if launch_first and matches:
        top_app = matches[0]
        launch_res = display_launch(top_app["exec"])
        res["launched"] = launch_res
        res["launched_app"] = top_app["name"]
    return res


def display_search_apps(
    query: str = "",
    category: str = "",
    limit: int = 20,
    launch_first: bool = False,
    refresh: bool = False
) -> Dict[str, Any]:
    """Alias for display_search application discovery and launch pipeline."""
    return display_search(query=query, category=category, limit=limit, launch_first=launch_first, refresh=refresh)


def _parse_command(command: str) -> List[str]:
    """Parse a command string, defaulting to the amice desktop shell entrypoint when blank."""
    stripped = (command or "").strip()
    if not stripped or stripped == "shell":
        return [sys.executable, "-m", "window.shell"]
    return shlex.split(stripped)


def display_start(command: str = "") -> Dict[str, Any]:
    """Start the nested amice Wayland display compositor (defaults to Desktop Shell with Dock & App List)."""
    return display.start(command=_parse_command(command))


def display_launch(command: str) -> Dict[str, Any]:
    """
    Launch an application in the amice display.
    If the display is not running, starts the display with this application.
    """
    cmd = _parse_command(command)
    st = display.status()
    if not st.get("running"):
        return display.start(command=cmd)

    # If display is already running, spawn the app in the existing display environment
    from window.launcher import prepare_command, resolve_host_dbus_address
    host_bus = resolve_host_dbus_address()
    private_bus = st.get("bus", {}).get("address")
    private_a11y = st.get("a11y", {}).get("address")
    argv, env, meta = prepare_command(
        cmd,
        wayland_socket=st.get("socket", "wayland-1"),
        host_bus=host_bus,
        private_bus=private_bus,
        private_a11y=private_a11y,
    )
    proc_env = os.environ.copy()
    proc_env.update(env)
    proc_env["AMICE_HOST_DBUS_ADDRESS"] = host_bus
    if private_bus:
        proc_env["AMICE_PRIVATE_DBUS_ADDRESS"] = private_bus
    if private_a11y:
        proc_env["AMICE_PRIVATE_A11Y_ADDRESS"] = private_a11y
    proc_env.pop("DISPLAY", None)

    display.LOGS_DIR.mkdir(parents=True, exist_ok=True)
    with open(display.LOGS_DIR / "apps.out", "ab") as app_log:
        proc = subprocess.Popen(
            argv,
            env=proc_env,
            stdin=subprocess.DEVNULL,
            stdout=app_log,
            stderr=app_log,
            start_new_session=True,
        )
    display.register_launched_app(argv, meta)
    return {
        "ok": True,
        "pid": proc.pid,
        "app": meta.get("app"),
        "profile_dir": meta.get("profile_dir"),
        "socket": st.get("socket"),
        "debug_port": meta.get("debug_port"),
        "debug_protocol": meta.get("debug_protocol"),
    }


def display_stop() -> Dict[str, Any]:
    """Terminate the amice display session, private bus, and running apps."""
    return display.stop()


def display_dock(
    action: str = "list",
    launch: str = "",
    add: str = "",
    remove: str = "",
) -> Dict[str, Any]:
    """
    Inspect or interact with the desktop dock.
    Actions:
    - 'list': return all pinned dock applications with icons, categories, and command line metadata.
    - 'launch': launch a dock item by application name into the display.
    - 'add': pin an application to the dock by name.
    - 'remove': unpin an application from the dock by name.
    """
    from window.shell import load_dock_config, DOCK_CONFIG_FILE
    from window.launcher import search_applications

    items = load_dock_config()

    if action == "list" and not launch and not add and not remove:
        return {
            "ok": True,
            "count": len(items),
            "dock": items,
            "has_app_grid_button": True
        }
    elif action == "launch" or launch:
        target_name = (launch or "").lower().strip()
        matched = None
        for it in items:
            if target_name in it["name"].lower() or target_name == it["id"].lower():
                matched = it
                break
        if not matched:
            matches = search_applications(target_name, limit=1)
            if matches:
                matched = matches[0]
        if not matched:
            return {"ok": False, "error": f"Application '{launch}' not found in dock"}
        return display_launch(matched["exec"])
    elif action == "add" or add:
        target = add.strip()
        if not target:
            return {"ok": False, "error": "Specify 'add' application name to pin"}
        matches = search_applications(target, limit=1)
        if not matches:
            return {"ok": False, "error": f"Cannot find application '{target}' to pin"}
        new_app = matches[0]
        if not any(it["id"] == new_app["id"] for it in items):
            items.append(new_app)
            DOCK_CONFIG_FILE.write_text(json.dumps(items, indent=2), encoding="utf-8")
        return {"ok": True, "pinned": new_app["name"], "dock_count": len(items)}
    elif action == "remove" or remove:
        target = remove.strip()
        if not target:
            return {"ok": False, "error": "Specify 'remove' application name to unpin"}
        tgt = target.lower()
        filtered = [it for it in items if tgt != it["name"].lower() and tgt != it["id"].lower()]
        DOCK_CONFIG_FILE.write_text(json.dumps(filtered, indent=2), encoding="utf-8")
        return {"ok": True, "removed": target, "dock_count": len(filtered)}
    else:
        return {"ok": False, "error": f"Unknown dock action '{action}'"}


def display_applist(
    category: str = "",
    query: str = "",
    limit: int = 50
) -> Dict[str, Any]:
    """
    Query the complete desktop application list / grid.
    Returns installed applications filtered by category or search query with icons, roles, and commands.
    """
    from window.launcher import search_applications, get_installed_applications
    if not query and not category:
        all_apps = get_installed_applications()
        return {
            "ok": True,
            "total": len(all_apps),
            "count": min(len(all_apps), limit),
            "applications": all_apps[:limit]
        }
    matches = search_applications(query=query, category=category, limit=limit)
    return {
        "ok": True,
        "query": query,
        "category": category,
        "count": len(matches),
        "applications": matches
    }


def display_elements(
    app: str = "",
    query: str = "",
    limit: int = 60,
    in_viewport_only: bool = False,
    include_colors: bool = True,
) -> Dict[str, Any]:
    """
    Inspect and list interactive UI elements from the target or active foreground window.
    Includes window state sensing (minimized, maximized, activated), button/element colors
    (background, foreground, border, theme), and overall window layout_colors by default
    (set include_colors=False for geometry-only inspection).
    """
    inspector = _get_inspector()
    ctx = inspector.inspect_with_context(
        app_name=app or None,
        query=query.strip() or None,
        in_viewport_only=in_viewport_only,
        include_colors=include_colors,
    )
    items = ctx.get("elements", [])
    res: Dict[str, Any] = {
        "ok": True,
        "count": len(items),
        "elements": items[:limit],
        "window": ctx.get("window"),
        "active_window": ctx.get("active_window"),
    }
    if include_colors and "layout_colors" in ctx:
        res["layout_colors"] = ctx["layout_colors"]
    if ctx.get("minimized"):
        res["minimized"] = True
        res["warning"] = ctx.get("warning")
    return res


def display_insta_click(
    app: str = "",
    name: str = "",
    action: str = "click",
    text: str = "",
    nth: int = 0
) -> Dict[str, Any]:
    """
    Perform a high-level semantic action on a UI element found by name.
    Actions:
    - 'click': click the element
    - 'double_click': double click the element
    - 'set_text': click to focus, clear existing text, and type new text
    - 'type': click to focus and append text
    """
    inspector = _get_inspector()
    driver = _get_driver()

    ctx = inspector.inspect_with_context(
        app_name=app if app else None,
        query=name,
        include_colors=False,
    )
    if ctx.get("minimized"):
        return {
            "ok": False,
            "minimized": True,
            "window": ctx.get("window"),
            "error": ctx.get("warning") or f"Target window '{app}' is minimized",
        }

    matches = ctx.get("elements", [])
    if not matches:
        return {"ok": False, "error": f"Element '{name}' not found in active application"}

    target = matches[min(nth, len(matches) - 1)]

    # If element is offscreen, auto-scroll it into view before clicking
    if target.get("in_viewport") is False:
        try:
            inspector.scroll_into_view(target, app_name=app if app else None)
            time.sleep(0.05)
        except Exception:
            pass

    cx, cy = target["center"]

    if action == "click":
        driver.click("left", cx, cy)
    elif action == "double_click":
        driver.double_click(cx, cy)
    elif action == "set_text":
        driver.click("left", cx, cy)
        time.sleep(0.05)
        driver.key_combo("ctrl+a")
        time.sleep(0.03)
        driver.key_combo("backspace")
        time.sleep(0.03)
        driver.type_text(text)
    elif action == "type":
        driver.click("left", cx, cy)
        time.sleep(0.05)
        driver.type_text(text)
    else:
        return {"ok": False, "error": f"Unknown action '{action}'"}

    return {
        "ok": True,
        "target": target.get("name"),
        "role": target.get("role"),
        "action": action,
        "clicked_at": [cx, cy]
    }


def display_scroll(dy: int = 10, dx: int = 0) -> Dict[str, Any]:
    """Scroll vertically (dy, positive=down, negative=up) or horizontally (dx)."""
    driver = _get_driver()
    driver.scroll(dy=dy, dx=dx)
    return {"ok": True, "scrolled": {"dy": dy, "dx": dx}}


def display_screenshot(output_path: str = "") -> Dict[str, Any]:
    """
    Capture a screenshot of the amice nested Wayland display.
    Saves to output_path or defaults to <project_root>/storage/logs/screenshot.png.
    """
    st = display.status()
    if not st.get("running"):
        return {"ok": False, "error": "Display is not running"}

    from window.launcher import STORAGE_DIR
    target_path = Path(output_path) if output_path else (STORAGE_DIR / "logs" / "screenshot.png")
    target_path.parent.mkdir(parents=True, exist_ok=True)

    socket = st.get("socket", "wayland-1")
    env = os.environ.copy()
    env["WAYLAND_DISPLAY"] = socket

    grim_bin = shutil.which("grim") or "grim"
    try:
        subprocess.run([grim_bin, str(target_path)], env=env, check=True, capture_output=True)
        return {"ok": True, "path": str(target_path), "size": target_path.stat().st_size}
    except Exception as e:
        return {"ok": False, "error": f"Screenshot failed via grim: {e}"}


def display_tabs(
    action: str = "list",
    target_id: str = "",
    url: str = ""
) -> Dict[str, Any]:
    """
    Manage browser tabs for CDP-enabled browser applications.
    Actions: 'list', 'switch', 'new', 'close', 'navigate'.
    """
    inspector = _get_inspector()
    if action == "list":
        return {"ok": True, "tabs": inspector.list_tabs()}
    elif action == "switch":
        ok = inspector.switch_tab(target_id)
        return {"ok": ok, "target_id": target_id}
    elif action == "new":
        tab = inspector.new_tab(url or "about:blank")
        return {"ok": True, "tab": tab}
    elif action == "close":
        ok = inspector.close_tab(target_id or None)
        return {"ok": ok, "target_id": target_id}
    elif action == "navigate":
        if not url:
            return {"ok": False, "error": "Missing url argument"}
        ok = inspector.navigate(url)
        return {"ok": ok, "navigated_to": url}
    else:
        return {"ok": False, "error": f"Unknown tab action '{action}'"}


def display_type(text: str) -> Dict[str, Any]:
    """Type arbitrary text string directly into the active display window."""
    driver = _get_driver()
    driver.type_text(text)
    return {"ok": True, "typed": text}


def display_key(combo: str) -> Dict[str, Any]:
    """Execute a key combo (e.g. 'Return', 'Escape', 'ctrl+c', 'BackSpace')."""
    driver = _get_driver()
    driver.key_combo(combo)
    return {"ok": True, "combo": combo}


def display_click(
    x: Optional[int] = None,
    y: Optional[int] = None,
    button: str = "left"
) -> Dict[str, Any]:
    """Click mouse button at specific (x, y) coordinates or current position."""
    driver = _get_driver()
    driver.click(button=button, x=x, y=y)
    return {"ok": True, "clicked": [x, y], "button": button}


def display_move(x: int, y: int) -> Dict[str, Any]:
    """Move pointer to absolute coordinates (x, y) on the display."""
    driver = _get_driver()
    driver.move_to(x, y)
    return {"ok": True, "moved_to": [x, y]}


def display_batch(steps: List[Dict[str, Any]]) -> Dict[str, Any]:
    """
    Execute multiple automation steps sequentially.
    Step formats:
    - {"action": "click", "x": 100, "y": 200}
    - {"action": "type", "text": "hello"}
    - {"action": "key", "combo": "Return"}
    - {"action": "wait", "duration": 0.5}
    - {"action": "insta_click", "name": "Send", "action": "click"}
    """
    driver = _get_driver()
    results = []
    for step in steps:
        act = step.get("action")
        if act == "click":
            driver.click(button=step.get("button", "left"), x=step.get("x"), y=step.get("y"))
            results.append({"step": step, "ok": True})
        elif act == "move":
            driver.move_to(step["x"], step["y"])
            results.append({"step": step, "ok": True})
        elif act == "type":
            driver.type_text(step["text"])
            results.append({"step": step, "ok": True})
        elif act == "key":
            driver.key_combo(step["combo"])
            results.append({"step": step, "ok": True})
        elif act == "wait":
            time.sleep(float(step.get("duration", 0.2)))
            results.append({"step": step, "ok": True})
        elif act == "insta_click":
            res = display_insta_click(
                app=step.get("app", ""),
                name=step.get("name", ""),
                action=step.get("click_action", "click"),
                text=step.get("text", "")
            )
            results.append({"step": step, "result": res})
        time.sleep(0.05)

    return {"ok": True, "results": results}


def display_debug() -> Dict[str, Any]:
    """Inspect active amice display targets, ports, windows, and control routes."""
    st = display.status()
    if not st.get("running"):
        return {"ok": True, "running": False}

    from window.wm import list_windows
    win_snap = list_windows(wayland_socket=st.get("socket"), include_atspi=False)

    metas = st.get("meta", [{}])
    meta = metas[-1] if metas else {}
    return {
        "ok": True,
        "running": True,
        "compositor": st.get("compositor", "cage"),
        "pid": st.get("pid"),
        "socket": st.get("socket"),
        "app": meta.get("app"),
        "debug_protocol": meta.get("debug_protocol"),
        "debug_port": meta.get("debug_port"),
        "bus": st.get("bus", {}).get("address"),
        "profile_dir": meta.get("profile_dir"),
        "keyring_dir": st.get("keyring", {}).get("dir"),
        "active_window": win_snap.get("active_window"),
        "windows": win_snap.get("windows", []),
        "apps_meta": metas,
    }


# Register tools if FastMCP is available
if mcp:
    mcp.tool()(display_status)
    mcp.tool()(display_windows)
    mcp.tool()(display_window)
    mcp.tool()(display_search)
    mcp.tool()(display_search_apps)
    mcp.tool()(display_start)
    mcp.tool()(display_launch)
    mcp.tool()(display_stop)
    mcp.tool()(display_dock)
    mcp.tool()(display_applist)
    mcp.tool()(display_elements)
    mcp.tool()(display_insta_click)
    mcp.tool()(display_scroll)
    mcp.tool()(display_screenshot)
    mcp.tool()(display_tabs)
    mcp.tool()(display_type)
    mcp.tool()(display_key)
    mcp.tool()(display_click)
    mcp.tool()(display_move)
    mcp.tool()(display_batch)
    mcp.tool()(display_debug)


if __name__ == "__main__":
    if mcp:
        mcp.run()
    else:
        print("FastMCP not installed, testing direct tool calls:")
        print("display_status():", json.dumps(display_status(), indent=2))
