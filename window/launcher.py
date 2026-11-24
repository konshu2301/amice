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
import time
from dataclasses import dataclass, field
from enum import Enum
from pathlib import Path
from typing import Any, Dict, List, Optional, Set, Tuple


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


def unwrap_executable(cmd_name: str) -> Tuple[str, Optional[str]]:
    """
    Universally unwrap packaged application commands (Snaps, shell wrappers, desktop scripts)
    to their real underlying executable binary to bypass containerization/tracking crashes
    and ensure seamless connection to the private D-Bus bus, AgentKeyring, and profiles.
    Returns: (real_executable_path, snap_dir_or_None)
    """
    p = shutil.which(cmd_name) or cmd_name
    orig_path = Path(p)
    app_base = orig_path.name
    path = orig_path.resolve() if orig_path.is_absolute() or shutil.which(cmd_name) else orig_path

    snap_dir = None
    for par in [path] + list(path.parents):
        if (par / "meta/snap.yaml").exists():
            snap_dir = par
            break

    if not snap_dir:
        stem = app_base.split("-")[0].split("_")[0]
        for cand_name in [app_base, path.name, stem]:
            cand = Path("/snap") / cand_name / "current"
            if (cand / "meta/snap.yaml").exists():
                snap_dir = cand
                break

    if snap_dir:
        snap_yaml = snap_dir / "meta/snap.yaml"
        try:
            yt = snap_yaml.read_text(errors="ignore")
            s_name = snap_dir.name if snap_dir.name != "current" else snap_dir.parent.name
            m = re.search(rf"(?m)^  {re.escape(s_name)}:\n(?:    .*\n)*?    command: (.+)$", yt)
            if not m:
                m = re.search(r"(?m)^    command: (.+)$", yt)
            if m:
                c_line = m.group(1).strip()
                tokens = c_line.split()
                for token in reversed(tokens):
                    if "$SNAP/" in token or "${SNAP}/" in token:
                        rel = token.replace("$SNAP/", "").replace("${SNAP}/", "").strip("\"'")
                        t = snap_dir / rel.lstrip("/")
                        if t.exists():
                            path = t
                            break
                    else:
                        t = snap_dir / token.strip("\"'").lstrip("/")
                        if t.exists():
                            path = t
                            break
        except Exception:
            pass

    for _ in range(5):
        if not path.is_file():
            break
        try:
            with open(path, "r", errors="ignore") as f:
                first = f.readline()
                if not first.startswith("#!"):
                    break
                lines = [first] + f.readlines(65536)

            vars_dict = {
                "SNAP": str(snap_dir) if snap_dir else "",
                "HERE": str(path.parent),
                "DIR": str(path.parent),
            }
            for line in lines:
                m_var = re.match(r'^(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)=["\']?(.*?)["\']?$', line.strip())
                if m_var:
                    k, v = m_var.groups()
                    if "`" not in v and "$(" not in v:
                        for vk, vv in vars_dict.items():
                            v = v.replace(f"${vk}", vv).replace(f"${{{vk}}}", vv)
                        vars_dict[k] = v

            found = None
            for line in lines:
                line_s = line.strip()
                if not line_s or line_s.startswith("#"):
                    continue
                # Skip shell I/O redirection commands (e.g. 'exec < /dev/null', 'exec 2> ...')
                if re.search(r'^\s*exec\s+\d*[<>]', line):
                    continue
                m_exec = re.search(r'^\s*exec\s+(?:-[a-zA-Z]+\s+\S+\s+)?([^\s;<>&]+)', line)
                if m_exec:
                    found = m_exec.group(1).strip("\"'")
                    break
                m_bin = re.search(r'([\"\'\$\w\.\-\/]+(?:-bin|\.bin|\.real|\.elf|\.x86_64)[\"\'\$\w\.\-\/]*)', line)
                if m_bin:
                    found = m_bin.group(1).strip("\"'")
                    break
                m_here = re.search(r'(\$HERE/[^\s"\'\)]+)', line)
                if m_here:
                    found = m_here.group(1).strip("\"'")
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

    return str(path), str(snap_dir) if snap_dir else None


def resolve_snap_internal_binary(cmd_name: str) -> Optional[str]:
    """
    If an app is packaged via Snap, resolve its unwrapped binary inside
    /snap/<name>/current/ for dynamic runtime inspection.
    """
    real_path, snap_dir = unwrap_executable(cmd_name)
    return real_path if snap_dir else None


def is_snap_command(cmd_name: str) -> bool:
    """Return True if cmd_name is packaged/invoked as a Snap application."""
    if not cmd_name:
        return False
    p = shutil.which(cmd_name) or cmd_name
    if "/snap/" in str(p) or "/snap/" in str(cmd_name):
        return True
    try:
        resolved = Path(p).resolve()
        if resolved.name == "snap" or str(resolved) == "/usr/bin/snap":
            return True
    except Exception:
        pass
    _, snap_dir = unwrap_executable(cmd_name)
    return bool(snap_dir)


def is_flatpak_command(cmd_name: str) -> bool:
    """Return True if cmd_name invokes Flatpak."""
    return Path(cmd_name).name.lower() == "flatpak"


def _extract_flatpak_app_id(cmd: List[str]) -> Optional[str]:
    """Extract the reverse-DNS application ID from a flatpak run command."""
    for tok in cmd[1:]:
        if tok == "run" or tok.startswith("-") or tok.startswith("@@"):
            continue
        if "." in tok:
            return tok.lower()
    return None


def _has_profile_files(path: Path) -> bool:
    """Return True if the profile directory contains any actual files."""
    if not path.is_dir():
        return False
    try:
        return next((p for p in path.rglob("*") if p.is_file()), None) is not None
    except Exception:
        return False


def resolve_profile_dir(app_name: str, session_id: Optional[str] = None) -> Path:
    """
    Universally map application identifiers to persistent profile directories,
    ensuring existing stored profiles with actual data are seamlessly reused
    across desktop entry aliases and sessions.
    """
    clean_name = re.sub(r"[^a-zA-Z0-9._-]", "-", app_name.lower()).strip("-") or "app"
    target_name = f"{clean_name}-{session_id}" if session_id else clean_name
    exact = PROFILES_DIR / target_name
    if _has_profile_files(exact):
        return exact

    base_exact = PROFILES_DIR / clean_name
    if _has_profile_files(base_exact):
        return base_exact

    short_stem = clean_name.split("-")[0].split("_")[0]
    if short_stem and short_stem != clean_name:
        cand_stem = PROFILES_DIR / (f"{short_stem}-{session_id}" if session_id else short_stem)
        if _has_profile_files(cand_stem):
            return cand_stem
        cand_base_stem = PROFILES_DIR / short_stem
        if _has_profile_files(cand_base_stem):
            return cand_base_stem

    # Check boundary-matched stored profile names (e.g. '<stem>-desktop' or '<stem>-app')
    if PROFILES_DIR.exists():
        for p in sorted(PROFILES_DIR.iterdir()):
            if not _has_profile_files(p):
                continue
            pname = p.name.lower()
            if (
                pname == clean_name
                or pname.startswith(f"{clean_name}-")
                or clean_name.startswith(f"{pname}-")
            ):
                return p

    target = PROFILES_DIR / target_name
    target.mkdir(parents=True, exist_ok=True)
    return target


def _get_active_display_context() -> Dict[str, Any]:
    """Read active amice display state (private D-Bus, AT-SPI, used CDP ports) if alive."""
    state_file = STORAGE_DIR / "display.json"
    if not state_file.exists():
        return {}
    try:
        data = json.loads(state_file.read_text(encoding="utf-8"))
        pid = data.get("pid", 0)
        if pid > 0:
            os.kill(pid, 0)
            return data
    except Exception:
        pass
    return {}


_APP_CATALOG_CACHE: Dict[str, Any] = {"timestamp": 0.0, "apps": []}


def get_desktop_search_dirs() -> List[Path]:
    """Return standard XDG desktop entry search directories in priority order."""
    dirs = [
        Path.home() / ".local/share/applications",
        Path("/usr/local/share/applications"),
        Path("/usr/share/applications"),
        Path("/var/lib/snapd/desktop/applications"),
        Path("/var/lib/flatpak/exports/share/applications"),
        Path.home() / ".local/share/flatpak/exports/share/applications",
    ]
    xdg_data = os.environ.get("XDG_DATA_DIRS", "")
    if xdg_data:
        for p in xdg_data.split(":"):
            if p.strip():
                cand = Path(p.strip()) / "applications"
                if cand not in dirs:
                    dirs.append(cand)
    return [d for d in dirs if d.exists()]


def parse_desktop_file(file_path: Path) -> Optional[Dict[str, Any]]:
    """Parse an XDG .desktop file and extract clean metadata and executable args."""
    try:
        content = file_path.read_text(errors="ignore")
    except Exception:
        return None

    lines = content.splitlines()
    in_entry = False
    data = {}
    for line in lines:
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("[") and line.endswith("]"):
            in_entry = (line == "[Desktop Entry]")
            continue
        if in_entry and "=" in line:
            k, v = line.split("=", 1)
            k = k.strip()
            # Preserve primary keys only (skip localized Name[fr] unless base missing)
            if "[" in k:
                continue
            if k not in data:
                data[k] = v.strip()

    if data.get("Type", "Application") != "Application":
        return None
    if not data.get("Exec") or not data.get("Name"):
        return None
    if data.get("NoDisplay", "").lower() == "true" or data.get("Hidden", "").lower() == "true":
        return None

    raw_exec = data.get("Exec", "")
    clean_exec = re.sub(r"%[a-zA-Z]", "", raw_exec).strip()
    cmd_tokens = clean_exec.split()
    if not cmd_tokens:
        return None

    return {
        "id": file_path.stem,
        "name": data.get("Name", file_path.stem),
        "generic_name": data.get("GenericName", ""),
        "comment": data.get("Comment", ""),
        "exec": clean_exec,
        "command": cmd_tokens[0],
        "args": cmd_tokens,
        "icon": data.get("Icon", ""),
        "wm_class": data.get("StartupWMClass", ""),
        "categories": [c for c in data.get("Categories", "").split(";") if c],
        "keywords": [k for k in data.get("Keywords", "").split(";") if k],
        "terminal": data.get("Terminal", "").lower() == "true",
        "desktop_file": str(file_path)
    }


def get_installed_applications(force_refresh: bool = False) -> List[Dict[str, Any]]:
    """
    Return all installed, launchable applications across system and user XDG catalogs.
    Deduplicates entries and caches in memory.
    """
    now = time.time()
    if not force_refresh and _APP_CATALOG_CACHE["apps"] and (now - _APP_CATALOG_CACHE["timestamp"] < 15.0):
        return _APP_CATALOG_CACHE["apps"]

    apps = {}
    for d in get_desktop_search_dirs():
        for p in d.glob("*.desktop"):
            entry = parse_desktop_file(p)
            if entry:
                key = entry["name"].lower()
                if key not in apps:
                    apps[key] = entry

    app_list = list(apps.values())
    _APP_CATALOG_CACHE["timestamp"] = now
    _APP_CATALOG_CACHE["apps"] = app_list
    return app_list


def search_applications(
    query: str = "",
    category: str = "",
    limit: int = 20,
    force_refresh: bool = False
) -> List[Dict[str, Any]]:
    """
    Universal search pipeline for installed desktop applications.
    Scores candidates by matching query against name, generic_name, binary command,
    desktop stem, keywords, categories, and description.
    """
    all_apps = get_installed_applications(force_refresh=force_refresh)
    q = query.lower().strip()
    q_norm = q.replace(" ", "").replace("-", "").replace("_", "")
    is_short = len(q) <= 2

    results = []
    for app in all_apps:
        categories = [c.lower() for c in app.get("categories", [])]
        if category and not any(category.lower() in c for c in categories):
            continue

        if not q:
            results.append((100, app))
            continue

        name = app.get("name", "").lower()
        name_norm = name.replace(" ", "").replace("-", "").replace("_", "")
        gen_name = app.get("generic_name", "").lower()
        comment = app.get("comment", "").lower()
        cmd = Path(app.get("command", "")).name.lower()
        stem = app.get("id", "").lower()
        wm_class = app.get("wm_class", "").lower()
        keywords = [k.lower() for k in app.get("keywords", [])]

        score = 0
        # 1. Name matches
        if q == name or q_norm == name_norm:
            score += 250
        elif name.startswith(q) or name_norm.startswith(q_norm):
            score += 140
        elif any(w.startswith(q) for w in name.split()):
            score += 110
        elif not is_short and q in name:
            score += 70

        # 2. Generic Name matches (e.g. 'Web Browser', 'Text Editor')
        if q == gen_name:
            score += 130
        elif gen_name.startswith(q) or any(w.startswith(q) for w in gen_name.split()):
            score += 90
        elif not is_short and q in gen_name:
            score += 60

        # 3. Executable command / desktop file stem / StartupWMClass
        if q == cmd or q == stem or (wm_class and q == wm_class):
            score += 160
        elif cmd.startswith(q) or stem.startswith(q) or (wm_class and wm_class.startswith(q)):
            score += 100
        elif not is_short and (q in cmd or q in stem or (wm_class and q in wm_class)):
            score += 50

        # 4. Keywords
        for kw in keywords:
            if q == kw:
                score += 80
            elif kw.startswith(q) or any(w.startswith(q) for w in kw.split()):
                score += 50
            elif not is_short and q in kw:
                score += 30

        # 5. Categories
        for cat in categories:
            if q == cat:
                score += 40
            elif not is_short and q in cat:
                score += 20

        # 6. Comment / Description
        if not is_short and q in comment:
            score += 15

        if score > 0:
            results.append((score, app))

    if not q:
        results.sort(key=lambda x: x[1]["name"].lower())
    else:
        results.sort(key=lambda x: -x[0])

    return [app for score, app in results[:limit]]


def resolve_desktop_entry(name_query: str) -> Optional[List[str]]:
    """
    Resolve application names, desktop stems, or TryExec binaries to their executable command
    via the search pipeline.
    """
    matches = search_applications(name_query, limit=1)
    if matches:
        return matches[0]["args"]
    return None


def detect_runtime_from_binary(exe_path: str) -> RuntimeType:
    """Dynamically inspect an executable file to determine its runtime family."""
    try:
        real_exe, _ = unwrap_executable(exe_path)
        path = Path(real_exe).resolve() if Path(real_exe).exists() else Path(real_exe)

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

    # 1. If raw command is not an existing file or on PATH, resolve via XDG desktop entries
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

    # 2. Inspect packaging (Snap / Flatpak) & runtime WITHOUT stripping native wrappers.
    # Preserving the original launcher binary keeps AppArmor userns confinement and
    # Snap/Flatpak library mounts intact (never bypassing sandboxes).
    is_snap = is_snap_command(raw_exe)
    is_flatpak = is_flatpak_command(raw_exe)
    if is_flatpak:
        cmd = [tok for tok in cmd if not tok.startswith("@@")]

    real_exe, _ = unwrap_executable(raw_exe)
    raw_name = Path(raw_exe).name.lower()
    unwrapped_name = Path(real_exe).name.lower()

    active_ctx = _get_active_display_context()
    used_ports = set(used_ports or set())
    for m in active_ctx.get("meta", []):
        if isinstance(m, dict) and m.get("debug_port"):
            used_ports.add(int(m["debug_port"]))

    # 3. Resolve application specification (inspect underlying ELF/assets dynamically)
    app_spec = spec or resolve_app_spec(raw_exe)

    # 4. In-project persistent profile directory (reuse existing stored profiles dynamically)
    if is_flatpak:
        flatpak_id = _extract_flatpak_app_id(cmd) or raw_name
        profile_dir = resolve_profile_dir(flatpak_id, session_id=session_id)
    else:
        profile_dir = resolve_profile_dir(raw_name, session_id=session_id)
        if (
            not _has_profile_files(profile_dir)
            and unwrapped_name != raw_name
            and not unwrapped_name.endswith(".sh")
        ):
            cand_prof = resolve_profile_dir(unwrapped_name, session_id=session_id)
            if _has_profile_files(cand_prof):
                profile_dir = cand_prof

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

    host_bus = os.environ.get("AMICE_HOST_DBUS_ADDRESS") or f"unix:path=/run/user/{os.getuid()}/bus"
    private_bus = os.environ.get("AMICE_PRIVATE_DBUS_ADDRESS") or active_ctx.get("bus", {}).get("address", "")
    host_a11y = f"unix:path=/run/user/{os.getuid()}/at-spi/bus_0"
    private_a11y = os.environ.get("AMICE_PRIVATE_A11Y_ADDRESS") or active_ctx.get("a11y", {}).get("address", "")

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
        "AT_SPI_BUS_ADDRESS": host_a11y if (is_snap or is_flatpak) else (private_a11y or host_a11y),
    }

    # Confined Snap/Flatpak launchers must reach org.freedesktop.systemd1 on the user bus;
    # all other apps route strictly through amice's isolated private bus & AgentKeyring.
    if is_snap or is_flatpak:
        env["DBUS_SESSION_BUS_ADDRESS"] = host_bus
    elif private_bus:
        env["DBUS_SESSION_BUS_ADDRESS"] = private_bus

    env.update(app_spec.env_overrides)

    # Ensure host X11 display does not intercept the window
    env.pop("DISPLAY", None)

    metadata = {
        "app": profile_dir.name,
        "runtime": app_spec.runtime.value,
        "debug_protocol": app_spec.debug_protocol,
        "debug_port": None,
        "profile_dir": str(profile_dir),
        "session_id": session_id or "default",
        "is_snap": is_snap,
        "is_flatpak": is_flatpak,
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
