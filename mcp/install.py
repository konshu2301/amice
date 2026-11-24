"""
mcp.install - Register amice MCP server with Antigravity (mcp_config.json).

Creates/updates ~/.local/bin/amice-connector delegating to this repository's
bin/amice-mcp entrypoint and ensures ~/.gemini/config/mcp_config.json mounts
the `amice` server cleanly.
"""

import json
import os
import stat
from pathlib import Path
from typing import Dict, Any


PROJECT_ROOT = Path(__file__).resolve().parent.parent
BIN_MCP = PROJECT_ROOT / "bin" / "amice-mcp"
CONNECTOR_PATH = Path.home() / ".local" / "bin" / "amice-connector"
MCP_CONFIG_PATH = Path.home() / ".gemini" / "config" / "mcp_config.json"


def install_connector(connector_path: Path = CONNECTOR_PATH) -> Path:
    """Write executable user connector forwarding directly to repo bin/amice-mcp."""
    connector_path.parent.mkdir(parents=True, exist_ok=True)
    script = (
        "#!/usr/bin/env bash\n"
        f"# amice MCP connector -> {PROJECT_ROOT}\n"
        f'exec "{BIN_MCP}" "$@"\n'
    )
    connector_path.write_text(script, encoding="utf-8")
    mode = connector_path.stat().st_mode
    connector_path.chmod(mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return connector_path


def register_mcp_config(
    config_path: Path = MCP_CONFIG_PATH,
    command_path: Path = CONNECTOR_PATH,
) -> Dict[str, Any]:
    """Ensure `amice` server entry exists and is enabled inside Antigravity mcp_config.json."""
    config_path.parent.mkdir(parents=True, exist_ok=True)
    data: Dict[str, Any] = {}
    if config_path.exists():
        try:
            data = json.loads(config_path.read_text(encoding="utf-8"))
        except Exception:
            data = {}

    servers = data.setdefault("mcpServers", {})
    servers["amice"] = {
        "command": str(command_path),
        "disabled": False,
    }
    config_path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
    return {"ok": True, "config_path": str(config_path), "entry": servers["amice"]}


def main() -> None:
    os.chmod(BIN_MCP, BIN_MCP.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    conn = install_connector()
    reg = register_mcp_config(command_path=conn)
    print(json.dumps({"ok": True, "amice_mcp": str(BIN_MCP), "connector": str(conn), **reg}, indent=2))


if __name__ == "__main__":
    main()
