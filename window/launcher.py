"""
window.launcher - Extensible, sandbox-safe application launcher and profile manager.

Architecture:
1. AppSpec & RuntimeType:
   - Declarative data model representing an application's runtime family (Chromium,
     Electron, Gecko, Qt, GTK, Tauri/WebKit, Generic), debugging protocol (CDP, AT-SPI, WebKit),
     userData directory layout, and default flags.
2. Dynamic Runtime Detection:
   - Dynamic runtime inspection: automatically detects runtime family by inspecting
     framework directory assets, shared libraries, and ELF symbol markers.
   - Dynamic registration API: callers can register or customize application profiles via register_app().
3. Isolation & Security:
   - In-project storage (<project_root>/storage/profiles/<app>/) with automated cleanup
     of stale Singleton locks.
   - Dedicated SecretService / GNOME Keyring binding on isolated private D-Bus bus.
4. Wayland Nesting:
   - Dedicated socket binding (wayland-1), clean display isolation.
"""

import json
import os
import re
import shutil
import socket
import subprocess
from dataclasses import dataclass, field
from enum import Enum
from pathlib import Path
from typing import Dict, List, Optional, Set, Tuple


PROJECT_ROOT = Path(__file__).resolve().parent.parent
STORAGE_DIR = PROJECT_ROOT / "storage"
PROFILES_DIR = STORAGE_DIR / "profiles"
SESSIONS_DIR = STORAGE_DIR / "sessions"
KEYRINGS_DIR = STORAGE_DIR / "keyrings"


class RuntimeType(str, Enum):
    CHROMIUM = "chromium"
    ELECTRON = "electron"
    GECKO = "gecko"
    QT = "qt"
    GTK = "gtk"
    TAURI_WEBKIT = "tauri_webkit"
    GENERIC = "generic"


@dataclass
class AppSpec:
    """Declarative specification for an application's execution profile."""
    name: str
    runtime: RuntimeType = RuntimeType.GENERIC
    debug_protocol: Optional[str] = None  # "cdp", "atspi", "webkit", None
    supports_cdp: bool = True
    user_data_subdir: Optional[str] = None  # Subdirectory inside profile (e.g. custom config subpath)
    default_flags: List[str] = field(default_factory=list)
    env_overrides: Dict[str, str] = field(default_factory=dict)


APPS_CONFIG_FILE = Path(__file__).parent / "apps.json"
USER_APPS_CONFIG_FILE = STORAGE_DIR / "apps.json"


def load_app_registry() -> Dict[str, AppSpec]:
    """
    Load application specifications from external JSON configuration files.
    Merges default overrides from window/apps.json and project overrides from storage/apps.json.
    """
    registry: Dict[str, AppSpec] = {}

    for config_path in [APPS_CONFIG_FILE, USER_APPS_CONFIG_FILE]:
        if config_path.exists():
            try:
                data = json.loads(config_path.read_text(encoding="utf-8"))
                for name, item in data.items():
                    runtime_val = item.get("runtime", "generic")
                    try:
                        runtime = RuntimeType(runtime_val)
                    except ValueError:
                        runtime = RuntimeType.GENERIC

                    registry[name.lower()] = AppSpec(
                        name=name.lower(),
                        runtime=runtime,
                        debug_protocol=item.get("debug_protocol"),
                        supports_cdp=item.get("supports_cdp", True),
                        user_data_subdir=item.get("user_data_subdir"),
                        default_flags=item.get("default_flags", []),
                        env_overrides=item.get("env_overrides", {})
                    )
            except Exception:
                pass

    return registry


# Active registry initialized from declarative JSON configuration
APP_REGISTRY: Dict[str, AppSpec] = load_app_registry()


def register_app(name: str, spec: AppSpec, persist: bool = False):
    """
    Dynamically register or customize an application profile.
    If persist=True, saves the profile to storage/apps.json.
    """
    APP_REGISTRY[name.lower()] = spec
    if persist:
        USER_APPS_CONFIG_FILE.parent.mkdir(parents=True, exist_ok=True)
        current = {}
        if USER_APPS_CONFIG_FILE.exists():
            try:
                current = json.loads(USER_APPS_CONFIG_FILE.read_text(encoding="utf-8"))
            except Exception:
                current = {}
        current[name.lower()] = {
            "runtime": spec.runtime.value,
            "debug_protocol": spec.debug_protocol,
            "supports_cdp": spec.supports_cdp,
            "user_data_subdir": spec.user_data_subdir,
            "default_flags": spec.default_flags,
            "env_overrides": spec.env_overrides
        }
        USER_APPS_CONFIG_FILE.write_text(json.dumps(current, indent=2), encoding="utf-8")


def ensure_storage_dirs():
    PROFILES_DIR.mkdir(parents=True, exist_ok=True)
    SESSIONS_DIR.mkdir(parents=True, exist_ok=True)
    KEYRINGS_DIR.mkdir(parents=True, exist_ok=True)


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
                snap_name = y.parent.parent.name
                break

    if not snap_yaml.exists():
        return None

    try:
        yaml_text = snap_yaml.read_text(errors="ignore")
        match = re.search(rf"(?m)^  {re.escape(snap_name)}:\n(?:    .*\n)*?    command: (.+)$", yaml_text)
        if not match:
            match = re.search(r"(?m)^    command: (.+)$", yaml_text)
        if not match:
            return None

        cmd_line = match.group(1).strip()
        tokens = cmd_line.split()
        current_dir = snap_yaml.parent.parent

        for token in reversed(tokens):
            if "$SNAP/" in token:
                rel = token.replace("$SNAP/", "").replace("${SNAP}/", "").strip("\"'")
                target = current_dir / rel.lstrip("/")
                if target.exists():
                    return str(target)

        first_token = tokens[0].strip("\"'")
        target = current_dir / first_token.lstrip("/")
        if target.exists():
            return str(target)
    except Exception:
        pass

    return None


def resolve_desktop_entry(name_query: str) -> Optional[List[str]]:
    """
    Look up standard XDG .desktop application entries across system and user directories.
    Resolves human app names, desktop file stems, or TryExec binaries to their executable command.
    """
    search_dirs = [
        Path.home() / ".local/share/applications",
        Path("/usr/share/applications"),
        Path("/var/lib/snapd/desktop/applications"),
        Path("/var/lib/flatpak/exports/share/applications"),
    ]
    q = name_query.lower().strip().replace(" ", "").replace("-", "").replace("_", "")
    candidates = []
    for d in search_dirs:
        if not d.exists():
            continue
        for df in d.glob("*.desktop"):
            try:
                text = df.read_text(errors="ignore")
                name_m = re.search(r"(?m)^Name=(.+)$", text)
                exec_m = re.search(r"(?m)^Exec=([^\n]+)$", text)
                try_m = re.search(r"(?m)^TryExec=([^\n]+)$", text)
                if not exec_m:
                    continue
                app_name = name_m.group(1).strip() if name_m else df.stem
                try_exec = try_m.group(1).strip() if try_m else ""
                raw_exec = exec_m.group(1).strip()
                clean_args = re.sub(r"%[a-zA-Z]", "", raw_exec).strip().split()
                if not clean_args:
                    continue

                stem_clean = df.stem.lower().replace("-", "").replace("_", "").replace(".", "")
                app_clean = app_name.lower().replace(" ", "").replace("-", "").replace("_", "")
                try_clean = try_exec.lower().replace("-", "").replace("_", "")

                score = 0
                if q == stem_clean or q == app_clean or q == try_clean:
                    score = 100
                elif stem_clean.endswith(q) or app_clean == q or try_clean == q:
                    score = 90
                elif q in stem_clean or q in app_clean or q in try_clean:
                    score = 60
                elif stem_clean in q or app_clean in q or (try_clean and try_clean in q):
                    score = 50

                if score > 0:
                    candidates.append((score, clean_args))
            except Exception:
                pass

    if candidates:
        candidates.sort(key=lambda x: -x[0])
        return candidates[0][1]
    return None


def detect_runtime_from_binary(exe_path: str) -> RuntimeType:
    """Dynamically inspect an executable file to determine its runtime family."""
    try:
        snap_tgt = resolve_snap_internal_binary(exe_path)
        p = snap_tgt or shutil.which(exe_path) or exe_path
        path = Path(p).resolve()

        # Unwrap shell wrapper scripts recursively
        for _ in range(5):
            if not path.is_file():
                break
            try:
                with open(path, "r", errors="ignore") as f:
                    first = f.readline()
                    if not first.startswith("#!"):
                        break
                    lines = [first] + f.readlines(4096)

                vars_dict = {"SNAP": "", "DIR": str(path.parent)}
                for par in [path] + list(path.parents):
                    if (par / "meta/snap.yaml").exists():
                        vars_dict["SNAP"] = str(par)
                        break

                for line in lines:
                    m_var = re.match(r'^(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)=["\']?(.*?)["\']?$', line.strip())
                    if m_var:
                        k, v = m_var.groups()
                        for vk, vv in vars_dict.items():
                            v = v.replace(f"${vk}", vv).replace(f"${{{vk}}}", vv)
                        vars_dict[k] = v

                found = None
                for line in lines:
                    line_s = line.strip()
                    if not line_s or line_s.startswith("#"):
                        continue
                    m_exec = re.search(r'^\s*exec\s+([^\s;]+)', line)
                    if m_exec:
                        found = m_exec.group(1).strip("\"'")
                        break
                    m_bin = re.search(r'([\"\'\$\w\.\-\/]+(?:-bin|\.bin|\.real|\.elf|\.x86_64)[\"\'\$\w\.\-\/]*)', line)
                    if m_bin:
                        found = m_bin.group(1).strip("\"'")
                        break

                if found:
                    for vk, vv in vars_dict.items():
                        found = found.replace(f"${vk}", vv).replace(f"${{{vk}}}", vv)
                    cand_p = Path(found)
                    if not cand_p.is_absolute():
                        cand_p = (path.parent / found).resolve()
                    if cand_p.exists() and cand_p != path:
                        path = cand_p
                    else:
                        break
                else:
                    break
            except Exception:
                break

        parent = path.parent
        # 1. Gecko runtime markers
        if (
            (parent / "libxul.so").exists() or
            (parent / "omni.ja").exists() or
            (parent / "dependentlibs.list").exists() or
            (parent / "platform.ini").exists()
        ):
            return RuntimeType.GECKO

        # 2. Electron runtime markers
        if (
            (parent / "resources" / "app.asar").exists() or
            (parent.parent / "resources" / "app.asar").exists() or
            (parent / "resources" / "app").is_dir() or
            (parent.parent / "resources" / "app").is_dir()
        ):
            return RuntimeType.ELECTRON

        # 3. Chromium runtime markers
        if (
            (parent / "chrome-sandbox").exists() or
            (parent / "chrome_crashpad_handler").exists() or
            (parent / "v8_context_snapshot.bin").exists() or
            (parent / "resources.pak").exists()
        ):
            return RuntimeType.CHROMIUM

        # 4. Qt runtime markers
        if (
            (parent / "qt.conf").exists() or
            (parent.parent / "bin" / "qt.conf").exists() or
            (parent / "plugins" / "platforms").exists()
        ):
            return RuntimeType.QT

        # 5. Tauri / WebKit markers
        if (parent / "tauri.conf.json").exists():
            return RuntimeType.TAURI_WEBKIT

        # 6. ELF header & symbol inspection
        try:
            with open(path, "rb") as f:
                data = f.read(500000)
                if b"libxul.so" in data or b"XRE_main" in data:
                    return RuntimeType.GECKO
                if b"ELECTRON_RUN_AS_NODE" in data or b"app.asar" in data:
                    return RuntimeType.ELECTRON
                if (
                    b"libQt6" in data or
                    b"libQt5" in data or
                    b"QtCore" in data or
                    b"QApplication" in data
                ):
                    return RuntimeType.QT
                if b"libgtk-3" in data or b"libgtk-4" in data or b"gtk_init" in data:
                    return RuntimeType.GTK
                if b"libwebkit2gtk" in data or b"webkit_web_view" in data:
                    return RuntimeType.TAURI_WEBKIT
                if b"ChromeMain" in data or b"libcontent" in data:
                    return RuntimeType.CHROMIUM
        except Exception:
            pass

    except Exception:
        pass

    return RuntimeType.GENERIC


def resolve_app_spec(exe_path: str) -> AppSpec:
    """Resolve an AppSpec from the declarative registry or dynamic inspection."""
    base_name = Path(exe_path).name.lower()

    # 1. Exact match in registry (if user explicitly provided overrides)
    if base_name in APP_REGISTRY:
        return APP_REGISTRY[base_name]

    # 2. Prefix match in registry
    for reg_name, spec in APP_REGISTRY.items():
        if base_name.startswith(reg_name):
            return spec

    # 3. Dynamic runtime detection
    runtime = detect_runtime_from_binary(exe_path)
    if runtime == RuntimeType.CHROMIUM:
        return AppSpec(name=base_name, runtime=runtime, debug_protocol="cdp", supports_cdp=True)
    elif runtime == RuntimeType.GECKO:
        return AppSpec(name=base_name, runtime=runtime, debug_protocol="atspi", supports_cdp=False)
    elif runtime == RuntimeType.ELECTRON:
        return AppSpec(name=base_name, runtime=runtime, debug_protocol="atspi", supports_cdp=False)
    elif runtime == RuntimeType.QT:
        return AppSpec(name=base_name, runtime=runtime, debug_protocol="atspi", supports_cdp=False)
    elif runtime == RuntimeType.GTK:
        return AppSpec(name=base_name, runtime=runtime, debug_protocol="atspi", supports_cdp=False)
    elif runtime == RuntimeType.TAURI_WEBKIT:
        return AppSpec(name=base_name, runtime=runtime, debug_protocol="webkit")
    else:
        return AppSpec(name=base_name, runtime=RuntimeType.GENERIC, debug_protocol="atspi")


def prepare_command(
    cmd: List[str],
    wayland_socket: str = "wayland-1",
    used_ports: Optional[Set[int]] = None,
    session_id: Optional[str] = None,
    spec: Optional[AppSpec] = None,
) -> Tuple[List[str], Dict[str, str], Dict]:
    """
    Sanitize and configure command arguments and environment for safe sandboxed execution.
    All profiles and session data reside directly inside <project_root>/storage/.
    Returns: (argv, env_overrides, metadata)
    """
    if not cmd:
        raise ValueError("Cannot prepare an empty command")

    ensure_storage_dirs()

    cmd = list(cmd)
    raw_exe = cmd[0]

    # If raw command is not an existing file or on PATH, resolve via XDG desktop entries
    if not shutil.which(raw_exe) and not Path(raw_exe).exists():
        full_query = " ".join(cmd)
        resolved_cmd = resolve_desktop_entry(full_query)
        if resolved_cmd:
            cmd = resolved_cmd
            raw_exe = cmd[0]
        else:
            resolved_cmd = resolve_desktop_entry(raw_exe)
            if resolved_cmd:
                cmd = resolved_cmd + cmd[1:]
                raw_exe = cmd[0]

    used_ports = used_ports or set()

    # Resolve application specification
    app_spec = spec or resolve_app_spec(raw_exe)
    app_name = Path(raw_exe).name.lower()

    # In-project persistent profile directory for this application/session
    app_profile_name = f"{app_name}-{session_id}" if session_id else app_name
    profile_dir = PROFILES_DIR / app_profile_name
    profile_dir.mkdir(parents=True, exist_ok=True)

    # Clean up stale Singleton lock files from previous ungraceful exits
    for lock_path in profile_dir.glob("**/Singleton*"):
        try:
            lock_path.unlink()
        except OSError:
            pass

    # Resolve user data directory
    if app_spec.user_data_subdir:
        user_data_path = profile_dir / app_spec.user_data_subdir
        user_data_path.mkdir(parents=True, exist_ok=True)
    else:
        user_data_path = profile_dir

    # Base sandboxed environment
    env = {
        "WAYLAND_DISPLAY": wayland_socket,
        "XDG_SESSION_TYPE": "wayland",
        "GDK_BACKEND": "wayland",
        "QT_QPA_PLATFORM": "wayland",
        "CLUTTER_BACKEND": "wayland",
        "SDL_VIDEODRIVER": "wayland",
        "MOZ_ENABLE_WAYLAND": "1",
        "MOZ_ACCESSIBILITY": "1",
        "ELECTRON_OZONE_PLATFORM_HINT": "wayland",
        # Route application data home strictly inside project storage
        "XDG_DATA_HOME": str(STORAGE_DIR / "data"),
        "XDG_CONFIG_HOME": str(profile_dir / "config"),
        "XDG_CACHE_HOME": str(profile_dir / "cache"),
        "XDG_STATE_HOME": str(profile_dir / "state"),
        # Enable accessibility bus bridging for AT-SPI inspection
        "ACCESSIBILITY_ENABLED": "1",
        "GNOME_ACCESSIBILITY": "1",
        "QT_ACCESSIBILITY": "1",
        "QT_LINUX_ACCESSIBILITY_ALWAYS_ON": "1",
        "NO_AT_BRIDGE": "0",
        "AT_SPI_BUS_ADDRESS": os.environ.get("AT_SPI_BUS_ADDRESS", f"unix:path=/run/user/{os.getuid()}/at-spi/bus_0"),
    }
    env.update(app_spec.env_overrides)

    # Ensure host X11 display does not intercept the window
    env.pop("DISPLAY", None)

    metadata = {
        "app": app_name,
        "runtime": app_spec.runtime.value,
        "debug_protocol": app_spec.debug_protocol,
        "debug_port": None,
        "profile_dir": str(profile_dir),
        "session_id": session_id or "default"
    }

    # Apply runtime family flags
    if app_spec.runtime in (RuntimeType.CHROMIUM, RuntimeType.ELECTRON):
        flags = [
            f"--user-data-dir={user_data_path}",
            # Use the isolated in-project agent keyring
            "--password-store=gnome-libsecret",
            # Enable DOM accessibility tree
            "--force-renderer-accessibility",
            "--ozone-platform=wayland",
            "--enable-features=UseOzonePlatform,WaylandWindowDecorations",
        ]

        if app_spec.supports_cdp:
            port = find_free_port(9222, excluded=used_ports)
            used_ports.add(port)
            metadata["debug_port"] = port
            metadata["debug_protocol"] = "cdp"
            flags.extend([
                f"--remote-debugging-port={port}",
                "--remote-debugging-address=127.0.0.1",
                "--remote-allow-origins=*",
                "--no-first-run",
                "--no-default-browser-check",
            ])

        flags.extend(app_spec.default_flags)

        # Filter out existing duplicates if user provided them
        flags_to_add = []
        for arg in flags:
            key = arg.split("=")[0]
            if not any(x == key or x.startswith(key + "=") for x in cmd):
                flags_to_add.append(arg)

        # Insert after executable name
        cmd[1:1] = flags_to_add

    elif app_spec.runtime == RuntimeType.TAURI_WEBKIT:
        port = find_free_port(9222, excluded=used_ports)
        used_ports.add(port)
        metadata["debug_port"] = port
        metadata["debug_protocol"] = "webkit"
        env["WEBKIT_INSPECTOR_SERVER"] = f"127.0.0.1:{port}"
        env["WEBKIT_INSPECTOR_HTTP_SERVER"] = f"127.0.0.1:{port}"

    elif app_spec.runtime == RuntimeType.QT:
        # Guarantee native Wayland platform for Qt applications
        if "-platform" not in cmd:
            cmd[1:1] = ["-platform", "wayland"]
        if app_spec.default_flags:
            cmd.extend([f for f in app_spec.default_flags if f not in cmd])

    elif app_spec.runtime == RuntimeType.GECKO:
        flags = [
            "--profile", str(profile_dir),
            "--new-instance",
            "--no-default-browser-check",
        ]
        flags_to_add = [f for f in flags if f not in cmd]
        cmd[1:1] = flags_to_add
        env["MOZ_ENABLE_WAYLAND"] = "1"
        env["MOZ_ACCESSIBILITY"] = "1"

    return cmd, env, metadata
