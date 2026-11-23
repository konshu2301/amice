"""
mcp.server - FastMCP server for amice v0.0.1.

Exposes tools for the agent to:
- Manage the isolated nested Wayland display (cage)
- Inspect UI elements across apps via AT-SPI2 and Chrome DevTools Protocol
- Perform precision mouse and keyboard automation without interrupting the host desktop
"""

import json
import os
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


AMICE_INSTRUCTIONS = """amice provides an isolated nested Wayland display session (cage) for the agent.
Apps launched inside the display run in a dedicated sandbox with an isolated GNOME Keyring,
private D-Bus session, and separate profiles stored under <project_root>/storage/.

Agent Workflow:
1. Check display status: display_status()
2. Launch target app: display_launch("claude-desktop") or display_launch("brave")
3. Inspect UI elements: display_elements(query="...")
4. Interact semantically: display_insta_click(name="...", text="...")
5. Direct input if needed: display_click(x, y), display_type("..."), display_key("...")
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
    """Return the active amice display state, running PID, socket, and metadata."""
    return display.status()


def display_start(command: str = "") -> Dict[str, Any]:
    """Start the nested amice Wayland display compositor."""
    cmd = command.split() if command.strip() else None
    return display.start(command=cmd)


def display_launch(command: str) -> Dict[str, Any]:
    """
    Launch an application in the amice display.
    If the display is not running, starts the display with this application.
    """
    cmd = command.split() if command.strip() else ["gnome-terminal", "--wait"]
    st = display.status()
    if not st.get("running"):
        return display.start(command=cmd)
    
    # If display is already running, spawn the app in the existing display environment
    from window.launcher import prepare_command
    argv, env, meta = prepare_command(cmd)
    cage_env = os.environ.copy()
    cage_env.update(env)
    cage_env["WAYLAND_DISPLAY"] = st.get("socket", "wayland-1")
    if st.get("bus", {}).get("address"):
        cage_env["DBUS_SESSION_BUS_ADDRESS"] = st["bus"]["address"]

    proc = subprocess.Popen(argv, env=cage_env, start_new_session=True)
    return {
        "ok": True,
        "pid": proc.pid,
        "app": meta.get("app"),
        "socket": st.get("socket"),
        "debug_protocol": meta.get("debug_protocol")
    }


def display_stop() -> Dict[str, Any]:
    """Terminate the amice display session, private bus, and running apps."""
    return display.stop()


def display_elements(
    app: str = "",
    query: str = "",
    limit: int = 60,
    in_viewport_only: bool = False,
) -> Dict[str, Any]:
    """
    Inspect and list interactive UI elements from the active application.
    Returns names, roles, center coordinates, bounding boxes, and viewport visibility.
    """
    inspector = _get_inspector()
    if query.strip():
        items = inspector.find_elements(query, app_name=app if app else None)
    else:
        items = inspector.inspect_elements(app_name=app if app else None)

    if in_viewport_only:
        items = [it for it in items if it.get("in_viewport", True)]

    return {
        "ok": True,
        "count": len(items),
        "elements": items[:limit]
    }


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

    matches = inspector.find_elements(name, app_name=app if app else None)
    if not matches:
        return {"ok": False, "error": f"Element '{name}' not found in active application"}

    target = matches[min(nth, len(matches) - 1)]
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
    """Inspect active amice display targets, ports, and control routes."""
    st = display.status()
    if not st.get("running"):
        return {"ok": True, "running": False}

    meta = st.get("meta", [{}])[0]
    return {
        "ok": True,
        "running": True,
        "pid": st.get("pid"),
        "socket": st.get("socket"),
        "app": meta.get("app"),
        "debug_protocol": meta.get("debug_protocol"),
        "debug_port": meta.get("debug_port"),
        "bus": st.get("bus", {}).get("address"),
        "profile_dir": meta.get("profile_dir"),
        "keyring_dir": st.get("keyring", {}).get("dir")
    }


# Register tools if FastMCP is available
if mcp:
    mcp.tool()(display_status)
    mcp.tool()(display_start)
    mcp.tool()(display_launch)
    mcp.tool()(display_stop)
    mcp.tool()(display_elements)
    mcp.tool()(display_insta_click)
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
