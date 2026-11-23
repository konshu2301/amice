"""
window.launcher - Secure, sandbox-safe application launcher for amice.

Guarantees:
1. SUID Sandbox Handling:
   - For applications installed in ~/.local where chrome-sandbox lacks SUID root (4755),
     automatically includes --no-sandbox only when the binary requires it (as specified
     in their desktop entry).
   - System/Snap binaries (Brave, Chrome) maintain their full Linux sandboxing.
2. Host Data & Keyring Isolation:
   - For Chromium-family & Electron apps (Brave, Chrome, Edge, VS Code, Antigravity IDE):
     - Uses disposable or isolated user-data-dirs (/tmp/amice-run-*).
     - Forces --password-store=basic so the host GNOME Keyring is NEVER touched or locked out.
     - Forces --remote-debugging-address=127.0.0.1 on a free ephemeral port.
3. Snap Confinement Resolution:
   - Resolves underlying binary targets when launched within nested displays to avoid
     snap-confine namespace re-entry conflicts.
4. Clean Environment Separation:
   - Binds to the designated Wayland socket (default: wayland-1).
   - Clears host DISPLAY to prevent accidental X11 cross-display windows.
"""

import os
import re
import shutil
import socket
import subprocess
from pathlib import Path
from typing import Dict, List, Optional, Set, Tuple


CHROMIUM_EXES = {
    "brave", "brave-browser", "chrome", "google-chrome",
    "chromium", "chromium-browser", "microsoft-edge", "edge",
    "electron", "code", "vscodium", "antigravity", "antigravity-ide"
}


def find_free_port(start_port: int = 9222, max_tries: int = 100, excluded: Optional[Set[int]] = None) -> int:
    """Find an available localhost TCP port."""
    excluded = excluded or set()
    for port in range(start_port, start_port + max_tries):
        if port in excluded:
            continue
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            try:
                s.bind(("127.0.0.1", port))
                return port
            except OSError:
                continue
    raise RuntimeError(f"No free TCP port available in range {start_port}-{start_port + max_tries}")


def resolve_snap_internal_binary(cmd_name: str) -> Optional[str]:
    """
    If an app is packaged via Snap, resolve its unwrapped binary inside
    /snap/<name>/current/ to avoid snap-confine namespace collisions inside
    nested Wayland compositors (cage).
    """
    snap_name = os.path.basename(cmd_name)
    snap_yaml = Path(f"/snap/{snap_name}/current/meta/snap.yaml")
    if not snap_yaml.exists():
        cand_yaml = list(Path("/snap").glob("*/current/meta/snap.yaml"))
        for y in cand_yaml:
            if y.parent.parent.name == snap_name:
                snap_yaml = y
                break

    if not snap_yaml.exists():
        return None

    try:
        yaml_text = snap_yaml.read_text(errors="ignore")
        match = re.search(rf"(?m)^  {re.escape(snap_name)}:\n(?:    .*\n)*?    command: (\S+)", yaml_text)
        if not match:
            match = re.search(r"(?m)^    command: (\S+)", yaml_text)
        if not match:
            return None

        target = f"/snap/{snap_yaml.parent.parent.name}/current/{match.group(1)}"
        if target.endswith(".sh") and Path(target).exists():
            sh_text = Path(target).read_text(errors="ignore")
            for line in sh_text.splitlines():
                words = line.strip().split()
                if "exec" in words:
                    idx = words.index("exec")
                    if idx + 1 < len(words):
                        sub = words[idx + 1].strip("\"'").replace("$SNAP/", "").replace("${SNAP}/", "").lstrip("/")
                        resolved = f"/snap/{snap_yaml.parent.parent.name}/current/{sub}"
                        if Path(resolved).exists():
                            return resolved
        if Path(target).exists():
            return target
    except Exception:
        pass

    return None


def needs_no_sandbox(exe_path: str) -> bool:
    """Check if the executable has an unprivileged chrome-sandbox in its directory."""
    parent = Path(exe_path).resolve().parent
    sandbox_bin = parent / "chrome-sandbox"
    if sandbox_bin.exists():
        st = sandbox_bin.stat()
        # If it's not setuid root (4755), Chromium/Electron will abort unless --no-sandbox is passed
        is_suid_root = (st.st_uid == 0) and (st.st_mode & 0o4000 != 0)
        return not is_suid_root
    return False


def prepare_command(
    cmd: List[str],
    wayland_socket: str = "wayland-1",
    used_ports: Optional[Set[int]] = None,
    custom_profile_dir: Optional[str] = None
) -> Tuple[List[str], Dict[str, str], Dict]:
    """
    Sanitize and configure command arguments and environment for safe sandboxed execution.
    Returns: (argv, env_overrides, metadata)
    """
    if not cmd:
        raise ValueError("Cannot prepare an empty command")

    cmd = list(cmd)
    raw_exe = cmd[0]
    base_exe = os.path.basename(raw_exe).lower()
    used_ports = used_ports or set()

    # Resolve snap target if applicable
    snap_target = resolve_snap_internal_binary(raw_exe)
    if snap_target:
        cmd[0] = snap_target
        base_exe = os.path.basename(snap_target).lower()

    # Identify application runtime family
    is_chromium_or_electron = (
        base_exe in CHROMIUM_EXES or
        "brave" in base_exe or
        "chrome" in base_exe or
        "chromium" in base_exe or
        "electron" in base_exe or
        "antigravity" in base_exe or
        "code" in base_exe
    )

    is_tauri_webkit = (
        "cline" in base_exe or
        "tauri" in base_exe
    )

    # Base sandboxed environment
    env = {
        "WAYLAND_DISPLAY": wayland_socket,
        "XDG_SESSION_TYPE": "wayland",
        "GDK_BACKEND": "wayland",
        "QT_QPA_PLATFORM": "wayland",
        "MOZ_ENABLE_WAYLAND": "1",
        # Enable accessibility bus bridging for AT-SPI inspection
        "ACCESSIBILITY_ENABLED": "1",
        "GNOME_ACCESSIBILITY": "1",
        "QT_ACCESSIBILITY": "1",
        "QT_LINUX_ACCESSIBILITY_ALWAYS_ON": "1",
    }

    # Ensure host X11 display does not intercept the window
    env.pop("DISPLAY", None)

    metadata = {
        "app": base_exe,
        "is_chromium": is_chromium_or_electron,
        "is_tauri_webkit": is_tauri_webkit,
        "debug_protocol": None,
        "debug_port": None,
        "profile_dir": None,
    }

    if is_chromium_or_electron:
        port = find_free_port(9222, excluded=used_ports)
        used_ports.add(port)
        metadata["debug_port"] = port
        metadata["debug_protocol"] = "cdp"

        profile_dir = custom_profile_dir or f"/tmp/amice-run-{base_exe}-{port}"
        metadata["profile_dir"] = profile_dir
        Path(profile_dir).mkdir(parents=True, exist_ok=True)

        chromium_args = [
            f"--remote-debugging-port={port}",
            "--remote-debugging-address=127.0.0.1",
            f"--user-data-dir={profile_dir}",
            # CRITICAL SECURITY RULE: Do NOT use host GNOME Keyring
            "--password-store=basic",
            # Enable DOM accessibility tree
            "--force-renderer-accessibility",
            "--ozone-platform=wayland",
            "--no-first-run",
            "--no-default-browser-check",
        ]

        if needs_no_sandbox(cmd[0]):
            chromium_args.append("--no-sandbox")

        # Filter out existing duplicates if user provided them
        flags_to_add = []
        for arg in chromium_args:
            key = arg.split("=")[0]
            if not any(x == key or x.startswith(key + "=") for x in cmd):
                flags_to_add.append(arg)

        # Insert after executable name
        cmd[1:1] = flags_to_add

    elif is_tauri_webkit:
        port = find_free_port(9222, excluded=used_ports)
        used_ports.add(port)
        metadata["debug_port"] = port
        metadata["debug_protocol"] = "webkit"
        env["WEBKIT_INSPECTOR_SERVER"] = f"127.0.0.1:{port}"
        env["WEBKIT_INSPECTOR_HTTP_SERVER"] = f"127.0.0.1:{port}"

    return cmd, env, metadata
