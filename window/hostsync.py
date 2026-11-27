"""Settings mirrored from the host desktop: app visibility, favorites, wallpaper."""

import ast
import os
import shutil
import subprocess
from pathlib import Path
from typing import Any, Dict, List, Mapping, Optional, Tuple
from urllib.parse import unquote, urlparse

DEFAULT_DESKTOP = "ubuntu:GNOME"


def current_desktops() -> set:
    """Desktop names used for OnlyShowIn/NotShowIn.

    Inside the nested session the compositor reports itself (labwc:wlroots), so
    that value is replaced by the host default.
    """
    value = os.environ.get("AMICE_APP_DESKTOP") or os.environ.get("XDG_CURRENT_DESKTOP", "")
    if not value or "labwc" in value.lower() or "wlroots" in value.lower():
        value = DEFAULT_DESKTOP
    return {v for v in value.split(":") if v}


def is_shown(entry: Mapping[str, str]) -> bool:
    """Apply the XDG visibility keys of a [Desktop Entry] group."""
    if entry.get("NoDisplay", "").lower() == "true" or entry.get("Hidden", "").lower() == "true":
        return False
    desktops = current_desktops()
    only = {v for v in entry.get("OnlyShowIn", "").split(";") if v}
    never = {v for v in entry.get("NotShowIn", "").split(";") if v}
    if only and not only & desktops:
        return False
    if never & desktops:
        return False
    try_exec = entry.get("TryExec", "")
    return not try_exec or shutil.which(try_exec) is not None


def _host_config_home() -> Path:
    # The shell runs with a private XDG_CONFIG_HOME, so name the host's explicitly.
    return Path(os.environ.get("AMICE_HOST_CONFIG_HOME") or Path.home() / ".config")


_cache: Dict[Tuple[str, str], Tuple[Optional[int], Any]] = {}


def _get(schema: str, key: str) -> Any:
    """Read one host GSettings value, re-querying only when the dconf file changes."""
    config = _host_config_home()
    try:
        stamp = (config / "dconf" / "user").stat().st_mtime_ns
    except OSError:
        stamp = None
    hit = _cache.get((schema, key))
    if hit and hit[0] == stamp:
        return hit[1]
    env = dict(os.environ, XDG_CONFIG_HOME=str(config))
    env.pop("DCONF_PROFILE", None)
    env.pop("GSETTINGS_BACKEND", None)
    try:
        out = subprocess.run(["gsettings", "get", schema, key], env=env, capture_output=True,
                             text=True, timeout=3, check=True).stdout.strip()
        value = ast.literal_eval(out.removeprefix("@as "))
    except (OSError, subprocess.SubprocessError, ValueError, SyntaxError):
        value = None
    _cache[(schema, key)] = (stamp, value)
    return value


def favorite_ids() -> List[str]:
    """GNOME dash favorites as desktop file ids without the .desktop suffix."""
    ids = _get("org.gnome.shell", "favorite-apps") or []
    return [i.removesuffix(".desktop") for i in ids]


def wallpaper_path() -> Optional[Path]:
    """The host's current background image, honouring the dark style."""
    dark = _get("org.gnome.desktop.interface", "color-scheme") == "prefer-dark"
    key = "picture-uri-dark" if dark else "picture-uri"
    uri = urlparse(_get("org.gnome.desktop.background", key) or "")
    if uri.scheme != "file":
        return None
    path = Path(unquote(uri.path))
    return path if path.is_file() else None
