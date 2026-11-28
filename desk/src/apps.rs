//! System application catalog, XDG visibility filtering, icon decoding, host sync, and launcher.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime};

use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Rect, Transform};
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

use crate::json;

pub const DEFAULT_DESKTOP: &str = "ubuntu:GNOME";

pub const CATEGORIES: &[(&str, &str)] = &[
    ("All", ""),
    ("Development", "Development"),
    ("Internet", "Network"),
    ("Office", "Office"),
    ("Graphics", "Graphics"),
    ("Media", "AudioVideo"),
    ("System", "System"),
    ("Utilities", "Utility"),
];

#[derive(Debug, Clone)]
pub struct DesktopApp {
    pub id: String,
    pub name: String,
    pub generic_name: String,
    pub comment: String,
    pub command: String,
    pub args: Vec<String>,
    pub icon: String,
    pub wm_class: String,
    pub categories: Vec<String>,
    pub keywords: Vec<String>,
    pub terminal: bool,
    pub desktop_file: PathBuf,
}

#[derive(Debug, Clone)]
pub struct DockPinEntry {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub args: Vec<String>,
    pub exec: String,
}

pub fn project_root() -> PathBuf {
    if let Ok(env_root) = std::env::var("AMICE_ROOT") {
        let p = PathBuf::from(env_root);
        if p.exists() {
            return p;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            if anc.join("assets").is_dir() {
                return anc.to_path_buf();
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        for anc in cwd.ancestors() {
            if anc.join("assets").is_dir() {
                return anc.to_path_buf();
            }
        }
        return cwd;
    }
    PathBuf::from(".")
}

pub fn storage_dir() -> PathBuf {
    project_root().join("storage")
}

pub fn assets_dir() -> PathBuf {
    project_root().join("assets")
}

fn host_config_home() -> PathBuf {
    if let Ok(p) = std::env::var("AMICE_HOST_CONFIG_HOME") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".config")
}

fn find_in_path(bin: &str) -> Option<PathBuf> {
    if bin.contains('/') {
        let p = Path::new(bin);
        if p.is_file() {
            if let Ok(md) = fs::metadata(p) {
                if md.permissions().mode() & 0o111 != 0 {
                    return Some(p.to_path_buf());
                }
            }
        }
        return None;
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(bin);
        if cand.is_file() {
            if let Ok(md) = fs::metadata(&cand) {
                if md.permissions().mode() & 0o111 != 0 {
                    return Some(cand);
                }
            }
        }
    }
    None
}

fn current_desktops() -> HashSet<String> {
    let mut val = std::env::var("AMICE_APP_DESKTOP")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("XDG_CURRENT_DESKTOP").ok())
        .unwrap_or_default();
    let lower = val.to_lowercase();
    if val.is_empty()
        || lower.contains("labwc")
        || lower.contains("wlroots")
        || lower.contains("amice")
    {
        val = DEFAULT_DESKTOP.to_string();
    }
    val.split(':')
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn is_shown(data: &HashMap<String, String>, desktops: &HashSet<String>) -> bool {
    if data
        .get("NoDisplay")
        .is_some_and(|s| s.eq_ignore_ascii_case("true"))
        || data
            .get("Hidden")
            .is_some_and(|s| s.eq_ignore_ascii_case("true"))
    {
        return false;
    }
    let only: HashSet<&str> = data
        .get("OnlyShowIn")
        .map(|s| s.split(';').filter(|x| !x.is_empty()).collect())
        .unwrap_or_default();
    if !only.is_empty() && !only.iter().any(|d| desktops.contains(*d)) {
        return false;
    }
    let never: HashSet<&str> = data
        .get("NotShowIn")
        .map(|s| s.split(';').filter(|x| !x.is_empty()).collect())
        .unwrap_or_default();
    if never.iter().any(|d| desktops.contains(*d)) {
        return false;
    }
    if let Some(try_exec) = data.get("TryExec").filter(|s| !s.is_empty()) {
        return find_in_path(try_exec).is_some();
    }
    true
}

pub fn get_desktop_search_dirs() -> Vec<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    let mut dirs = vec![
        PathBuf::from(&home).join(".local/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
        PathBuf::from("/usr/share/applications"),
        PathBuf::from("/var/lib/snapd/desktop/applications"),
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
        PathBuf::from(&home).join(".local/share/flatpak/exports/share/applications"),
    ];
    if let Ok(xdg_data) = std::env::var("XDG_DATA_DIRS") {
        for p in xdg_data.split(':') {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                let cand = PathBuf::from(trimmed).join("applications");
                if !dirs.contains(&cand) {
                    dirs.push(cand);
                }
            }
        }
    }
    dirs.into_iter().filter(|d| d.exists()).collect()
}

fn split_exec_args(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if escape {
            cur.push(ch);
            escape = false;
            continue;
        }
        match ch {
            '\\' if !in_single => escape = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '%' if !in_single => {
                if let Some(&next) = chars.peek() {
                    if next == '%' {
                        cur.push('%');
                        chars.next();
                    } else if next.is_ascii_alphabetic() {
                        chars.next();
                    } else {
                        cur.push('%');
                    }
                } else {
                    cur.push('%');
                }
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                if !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        args.push(cur);
    }
    args
}

pub fn parse_desktop_file(file_path: &Path, desktops: &HashSet<String>) -> Option<DesktopApp> {
    let raw = fs::read_to_string(file_path).ok()?;
    let mut in_entry = false;
    let mut data: HashMap<String, String> = HashMap::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_entry = trimmed == "[Desktop Entry]";
            continue;
        }
        if in_entry {
            if let Some((k, v)) = trimmed.split_once('=') {
                let k = k.trim();
                if k.contains('[') {
                    continue;
                }
                data.entry(k.to_string())
                    .or_insert_with(|| v.trim().to_string());
            }
        }
    }

    if data.get("Type").map(String::as_str).unwrap_or("Application") != "Application" {
        return None;
    }
    let raw_exec = data.get("Exec")?.clone();
    let name = data.get("Name")?.clone();
    if raw_exec.is_empty() || name.is_empty() || !is_shown(&data, desktops) {
        return None;
    }

    let args = split_exec_args(&raw_exec);
    let command = args.first()?.clone();
    let id = file_path.file_stem()?.to_str()?.to_string();

    Some(DesktopApp {
        id,
        name,
        generic_name: data.get("GenericName").cloned().unwrap_or_default(),
        comment: data.get("Comment").cloned().unwrap_or_default(),
        command,
        args,
        icon: data.get("Icon").cloned().unwrap_or_default(),
        wm_class: data.get("StartupWMClass").cloned().unwrap_or_default(),
        categories: data
            .get("Categories")
            .map(|c| c.split(';').filter(|s| !s.is_empty()).map(ToString::to_string).collect())
            .unwrap_or_default(),
        keywords: data
            .get("Keywords")
            .map(|c| c.split(';').filter(|s| !s.is_empty()).map(ToString::to_string).collect())
            .unwrap_or_default(),
        terminal: data
            .get("Terminal")
            .is_some_and(|s| s.eq_ignore_ascii_case("true")),
        desktop_file: file_path.to_path_buf(),
    })
}

pub fn load_installed_applications() -> Vec<DesktopApp> {
    let desktops = current_desktops();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut apps: Vec<DesktopApp> = Vec::new();

    for dir in get_desktop_search_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            if p.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()).map(ToString::to_string) else {
                continue;
            };
            // First directory wins for an id, even when that file hides the app.
            if !seen_ids.insert(stem) {
                continue;
            }
            if let Some(app) = parse_desktop_file(&p, &desktops) {
                apps.push(app);
            }
        }
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

pub fn search_apps<'a>(
    all_apps: &'a [DesktopApp],
    query: &str,
    category: &str,
    limit: usize,
) -> Vec<&'a DesktopApp> {
    let q = query.trim().to_lowercase();
    let q_norm = q.replace([' ', '-', '_'], "");
    let cat_q = category.trim().to_lowercase();
    let is_short = q.chars().count() <= 2;

    let mut scored: Vec<(i32, &'a DesktopApp)> = Vec::new();
    for app in all_apps {
        if !cat_q.is_empty()
            && !app
                .categories
                .iter()
                .any(|c| c.to_lowercase().contains(&cat_q))
        {
            continue;
        }
        if q.is_empty() {
            scored.push((100, app));
            continue;
        }
        let name = app.name.to_lowercase();
        let name_norm = name.replace([' ', '-', '_'], "");
        let gen_name = app.generic_name.to_lowercase();
        let comment = app.comment.to_lowercase();
        let cmd = Path::new(&app.command)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        let stem = app.id.to_lowercase();
        let wm_class = app.wm_class.to_lowercase();

        let mut score = 0;
        if name == q || cmd == q || stem == q {
            score = 200;
        } else if name.starts_with(&q) || name_norm.starts_with(&q_norm) {
            score = 150;
        } else if cmd.starts_with(&q) || stem.starts_with(&q) {
            score = 135;
        } else if !is_short && (name.contains(&q) || name_norm.contains(&q_norm)) {
            score = 120;
        } else if !is_short && (cmd.contains(&q) || stem.contains(&q) || wm_class.contains(&q)) {
            score = 110;
        } else if is_short && name.split_whitespace().any(|w| w.starts_with(&q)) {
            score = 115;
        } else if !is_short && (gen_name.contains(&q) || app.keywords.iter().any(|k| k.to_lowercase().contains(&q))) {
            score = 80;
        } else if !is_short && comment.contains(&q) {
            score = 50;
        }
        if score > 0 {
            scored.push((score, app));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase())));
    scored.into_iter().take(limit).map(|(_, a)| a).collect()
}

pub fn desktop_dir_snapshot() -> Vec<(PathBuf, Option<SystemTime>)> {
    get_desktop_search_dirs()
        .into_iter()
        .map(|d| {
            let mtime = fs::metadata(&d).and_then(|m| m.modified()).ok();
            (d, mtime)
        })
        .collect()
}

/// Host GNOME sync (favorites & wallpaper) + storage/dock.json pins.
pub struct HostSync {
    dconf_stamp: Option<SystemTime>,
    cached_favorites: Vec<String>,
    cached_wallpaper: Option<PathBuf>,
    last_check: Instant,
    dock_mtime: Option<SystemTime>,
    cached_pins: Vec<DockPinEntry>,
}

impl HostSync {
    pub fn new() -> Self {
        let mut s = Self {
            dconf_stamp: None,
            cached_favorites: Vec::new(),
            cached_wallpaper: None,
            last_check: Instant::now() - std::time::Duration::from_secs(10),
            dock_mtime: None,
            cached_pins: Vec::new(),
        };
        s.refresh(true);
        s
    }

    pub fn poll_if_due(&mut self) -> (bool, bool) {
        if self.last_check.elapsed().as_secs_f32() < 2.0 {
            return (false, false);
        }
        self.refresh(false)
    }

    fn refresh(&mut self, force: bool) -> (bool, bool) {
        self.last_check = Instant::now();
        let cfg = host_config_home();
        let stamp = fs::metadata(cfg.join("dconf").join("user"))
            .and_then(|m| m.modified())
            .ok();

        let mut favs_changed = false;
        let mut wall_changed = false;

        if force || stamp != self.dconf_stamp {
            self.dconf_stamp = stamp;
            let new_favs = read_gsettings_list(&cfg, "org.gnome.shell", "favorite-apps");
            if new_favs != self.cached_favorites {
                self.cached_favorites = new_favs;
                favs_changed = true;
            }
            let dark = read_gsettings_str(&cfg, "org.gnome.desktop.interface", "color-scheme")
                .is_some_and(|v| v == "prefer-dark");
            let key = if dark { "picture-uri-dark" } else { "picture-uri" };
            let host_wall = read_gsettings_str(&cfg, "org.gnome.desktop.background", key)
                .and_then(|u| parse_file_uri(&u))
                .filter(|p| p.is_file());
            let resolved = resolve_wallpaper_with_host(host_wall.as_deref());
            if resolved != self.cached_wallpaper {
                self.cached_wallpaper = resolved;
                wall_changed = true;
            }
        } else {
            let local_wall = resolve_wallpaper_with_host(self.cached_wallpaper.as_deref());
            if local_wall != self.cached_wallpaper {
                self.cached_wallpaper = local_wall;
                wall_changed = true;
            }
        }

        let dock_path = storage_dir().join("dock.json");
        let dm = fs::metadata(&dock_path).and_then(|m| m.modified()).ok();
        if force || dm != self.dock_mtime {
            self.dock_mtime = dm;
            let pins = load_dock_json(&dock_path);
            self.cached_pins = pins;
            favs_changed = true;
        }

        (favs_changed, wall_changed)
    }

    pub fn favorite_ids(&self) -> &[String] {
        &self.cached_favorites
    }

    pub fn pins(&self) -> &[DockPinEntry] {
        &self.cached_pins
    }

    pub fn wallpaper_path(&self) -> Option<&PathBuf> {
        self.cached_wallpaper.as_ref()
    }
}

fn load_dock_json(path: &Path) -> Vec<DockPinEntry> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Some(items) = json::parse(&raw).and_then(|v| v.as_array().map(|a| a.to_vec())) else {
        return Vec::new();
    };
    items
        .into_iter()
        .map(|obj| DockPinEntry {
            id: obj.get_str("id"),
            name: obj.get_str("name"),
            icon: obj.get_str("icon"),
            args: obj.get_str_vec("args"),
            exec: obj.get_str("exec"),
        })
        .collect()
}

fn resolve_wallpaper_with_host(host_wall: Option<&Path>) -> Option<PathBuf> {
    let storage = storage_dir();
    for ext in ["png", "jpg", "jpeg"] {
        let cand = storage.join(format!("wallpaper.{ext}"));
        if cand.is_file() {
            return Some(cand);
        }
    }
    if let Some(hw) = host_wall {
        if hw.is_file() {
            return Some(hw.to_path_buf());
        }
    }
    for name in ["wallpaper.jpg", "wallpaper.jpeg", "wallpaper.png", "wallpaper_tahoe_blue.png"] {
        let bundled = assets_dir().join(name);
        if bundled.is_file() {
            return Some(bundled);
        }
    }
    None
}

fn read_gsettings_raw(config_home: &Path, schema: &str, key: &str) -> Option<String> {
    let mut cmd = Command::new("gsettings");
    restore_gpu_env(&mut cmd);
    cmd.args(["get", schema, key]);
    cmd.env("XDG_CONFIG_HOME", config_home);
    cmd.env_remove("DCONF_PROFILE");
    cmd.env_remove("GSETTINGS_BACKEND");
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn read_gsettings_str(config_home: &Path, schema: &str, key: &str) -> Option<String> {
    let s = read_gsettings_raw(config_home, schema, key)?;
    let trimmed = s.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        Some(trimmed[1..trimmed.len() - 1].to_string())
    } else {
        Some(trimmed.to_string())
    }
}

fn read_gsettings_list(config_home: &Path, schema: &str, key: &str) -> Vec<String> {
    let Some(raw) = read_gsettings_raw(config_home, schema, key) else {
        return Vec::new();
    };
    let s = raw.trim().strip_prefix("@as ").unwrap_or(&raw).trim();
    if !s.starts_with('[') || !s.ends_with(']') {
        return Vec::new();
    }
    let inner = &s[1..s.len() - 1];
    inner
        .split(',')
        .filter_map(|item| {
            let t = item.trim().trim_matches('\'').trim_matches('"');
            if t.is_empty() {
                None
            } else {
                Some(t.strip_suffix(".desktop").unwrap_or(t).to_string())
            }
        })
        .collect()
}

fn parse_file_uri(uri: &str) -> Option<PathBuf> {
    let path_str = uri.strip_prefix("file://")?;
    Some(PathBuf::from(percent_decode(path_str)))
}

fn percent_decode(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Decodes and caches app icons, symbolic icons, and the amice pointer SVG.
pub struct IconCache {
    cache: HashMap<(String, u32), Pixmap>,
    icon_index: HashMap<String, PathBuf>,
    app_lookup: HashMap<String, String>,
}

impl IconCache {
    pub fn new(apps: &[DesktopApp]) -> Self {
        let mut cache = Self {
            cache: HashMap::new(),
            icon_index: build_icon_file_index(),
            app_lookup: HashMap::new(),
        };
        cache.rebuild_app_lookup(apps);
        cache
    }

    pub fn rebuild_app_lookup(&mut self, apps: &[DesktopApp]) {
        self.app_lookup.clear();
        let mut add = |key: &str, icon: &str| {
            let k = norm_app_key(key);
            if k.is_empty() || icon.is_empty() {
                return;
            }
            for variant in [
                k.clone(),
                strip_runtime_suffixes(&k).to_string(),
                k.replace('_', "-"),
                k.replace('-', ""),
            ] {
                if !variant.is_empty() {
                    self.app_lookup.entry(variant).or_insert_with(|| icon.to_string());
                }
            }
        };
        for app in apps {
            add(&app.id, &app.icon);
            add(&app.wm_class, &app.icon);
            if let Some(stem) = app.desktop_file.file_stem().and_then(|s| s.to_str()) {
                add(stem, &app.icon);
            }
            if let Some(bin) = Path::new(&app.command).file_name().and_then(|s| s.to_str()) {
                add(bin, &app.icon);
            }
        }
        for app in apps {
            add(&app.name, &app.icon);
        }
    }

    pub fn icon_name_for_window(&self, app_id: &str, title: &str) -> String {
        let mut cands = Vec::new();
        let mut push = |val: &str| {
            if !val.is_empty() && !cands.iter().any(|c| c == val) {
                cands.push(val.to_string());
            }
        };
        push(app_id);
        let parts: Vec<&str> = app_id.split('_').collect();
        if parts.len() == 2 && parts[0] == parts[1] {
            push(parts[0]);
        }
        if let Some((_, tail)) = app_id.rsplit_once('.') {
            push(tail);
        }
        let stripped = strip_runtime_suffixes(&norm_app_key(app_id)).to_string();
        push(&stripped);
        push(title);

        for cand in &cands {
            let nk = norm_app_key(cand);
            for lookup in [
                nk.clone(),
                strip_runtime_suffixes(&nk).to_string(),
                nk.replace('_', "-"),
                nk.replace('-', ""),
            ] {
                if let Some(icon) = self.app_lookup.get(&lookup) {
                    return icon.clone();
                }
            }
        }

        for cand in &cands {
            let clean = strip_runtime_suffixes(cand.trim());
            for name in [
                cand.as_str(),
                &cand.to_lowercase(),
                clean,
                &clean.to_lowercase(),
            ] {
                if self.find_icon_path(name).is_some() {
                    return name.to_string();
                }
            }
        }
        String::new()
    }

    pub fn get_icon(&mut self, icon_name_or_path: &str, label_fallback: &str, size: u32) -> Pixmap {
        let key = (format!("{icon_name_or_path}::{label_fallback}"), size);
        if let Some(pix) = self.cache.get(&key) {
            return pix.clone();
        }
        let pix = self
            .find_icon_path(icon_name_or_path)
            .and_then(|p| decode_pixmap_at_size(&p, size))
            .unwrap_or_else(|| draw_fallback_icon(label_fallback, size));
        self.cache.insert(key, pix.clone());
        pix
    }

    pub fn get_app_grid_icon(&mut self, size: u32) -> Pixmap {
        let key = ("__amice_app_grid__".to_string(), size);
        if let Some(pix) = self.cache.get(&key) {
            return pix.clone();
        }
        let pix = draw_nine_dots_icon(size);
        self.cache.insert(key, pix.clone());
        pix
    }

    fn find_icon_path(&self, icon: &str) -> Option<PathBuf> {
        if icon.is_empty() {
            return None;
        }
        if icon.starts_with('/') {
            let p = PathBuf::from(icon);
            return p.is_file().then_some(p);
        }
        let lower = icon.to_lowercase();
        let stem = Path::new(&lower)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&lower)
            .to_string();
        self.icon_index
            .get(&lower)
            .or_else(|| self.icon_index.get(&stem))
            .cloned()
    }
}

fn norm_app_key(value: &str) -> String {
    let mut v = value.trim().to_lowercase();
    if let Some(stripped) = v.strip_suffix(".desktop") {
        v = stripped.to_string();
    }
    v.replace(' ', "")
}

fn strip_runtime_suffixes(key: &str) -> &str {
    for suffix in [
        "-server",
        "-daemon",
        "-url-handler",
        "-wrapper",
        "-bin",
        ".bin",
        ".sh",
        ".py",
    ] {
        if key.len() > suffix.len() {
            if let Some(s) = key.strip_suffix(suffix) {
                return s;
            }
        }
    }
    key
}

fn build_icon_file_index() -> HashMap<String, PathBuf> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    let mut roots: Vec<(PathBuf, i32, bool)> = Vec::new();
    let themes = ["Yaru", "Adwaita", "Papirus", "hicolor", "ubuntu-mono-dark"];
    let base_icon_dirs = [
        PathBuf::from(&home).join(".local/share/icons"),
        PathBuf::from("/var/lib/flatpak/exports/share/icons"),
        PathBuf::from(&home).join(".local/share/flatpak/exports/share/icons"),
        PathBuf::from("/usr/share/icons"),
    ];
    for base in &base_icon_dirs {
        for (ti, theme) in themes.iter().enumerate() {
            let tdir = base.join(theme);
            if !tdir.is_dir() {
                continue;
            }
            let theme_score = (themes.len() - ti) as i32 * 100;
            for (si, sub) in [
                "scalable/apps",
                "48x48/apps",
                "48x48@2x/apps",
                "64x64/apps",
                "128x128/apps",
                "256x256/apps",
                "256x256@2x/apps",
                "512x512/apps",
                "96x96/apps",
                "32x32/apps",
                "24x24/apps",
                "16x16/apps",
                "apps/scalable",
                "scalable/categories",
                "48x48/categories",
                "scalable/places",
                "48x48/places",
                "48x48/devices",
                "48x48/status",
                "48x48/mimetypes",
            ]
            .iter()
            .enumerate()
            {
                let d = tdir.join(sub);
                if d.is_dir() {
                    roots.push((d, theme_score + (30 - si as i32), true));
                }
            }
        }
    }
    for extra in [
        PathBuf::from(&home).join(".local/share/icons"),
        PathBuf::from("/var/lib/snapd/desktop/icons"),
        PathBuf::from("/usr/share/pixmaps"),
    ] {
        if extra.is_dir() {
            // Non-recursive scan of flat icon dirs prevents walking huge custom icon theme packs.
            roots.push((extra, 20, false));
        }
    }

    let mut best: HashMap<String, (i32, PathBuf)> = HashMap::new();
    for (dir, base_score, recursive) in roots {
        let mut stack = vec![dir];
        while let Some(d) = stack.pop() {
            let Ok(entries) = fs::read_dir(&d) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if recursive {
                        stack.push(path);
                    }
                    continue;
                }
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_lowercase)
                    .unwrap_or_default();
                let ext_bonus = match ext.as_str() {
                    "svg" => 6,
                    "png" => 5,
                    "webp" | "jpg" | "jpeg" => 2,
                    _ => continue,
                };
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let key = stem.to_lowercase();
                let score = base_score + ext_bonus;
                match best.get(&key) {
                    Some((prev, _)) if *prev >= score => {}
                    _ => {
                        best.insert(key, (score, path));
                    }
                }
            }
        }
    }
    best.into_iter().map(|(k, (_, p))| (k, p)).collect()
}

/// Decode a PNG or JPEG image into straight RGBA8 bytes.
pub fn decode_raster_rgba(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let bytes = fs::read(path).ok()?;
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(&bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().ok()?;
        let mut buf = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).ok()?;
        let data = &buf[..info.buffer_size()];
        let px_count = (info.width as usize).checked_mul(info.height as usize)?;
        let rgba = match info.color_type {
            png::ColorType::Rgba => data.get(..px_count * 4)?.to_vec(),
            png::ColorType::Rgb => {
                let mut out = Vec::with_capacity(px_count * 4);
                for &[r, g, b] in data.as_chunks::<3>().0 {
                    out.extend_from_slice(&[r, g, b, 255]);
                }
                out
            }
            png::ColorType::GrayscaleAlpha => {
                let mut out = Vec::with_capacity(px_count * 4);
                for &[g, a] in data.as_chunks::<2>().0 {
                    out.extend_from_slice(&[g, g, g, a]);
                }
                out
            }
            png::ColorType::Grayscale => {
                let mut out = Vec::with_capacity(px_count * 4);
                for &g in data.iter().take(px_count) {
                    out.extend_from_slice(&[g, g, g, 255]);
                }
                out
            }
            png::ColorType::Indexed => return None,
        };
        return Some((info.width, info.height, rgba));
    }

    if bytes.starts_with(&[0xFF, 0xD8]) {
        let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
        let mut dec = JpegDecoder::new_with_options(ZCursor::new(&bytes), opts);
        let rgba = dec.decode().ok()?;
        let info = dec.info()?;
        let expected = (info.width as usize).checked_mul(info.height as usize)?.checked_mul(4)?;
        if rgba.len() >= expected {
            return Some((info.width as u32, info.height as u32, rgba[..expected].to_vec()));
        }
    }
    None
}

fn triangle_weights(
    dst_idx: u32,
    offset: f32,
    scale: f32,
    src_len: u32,
    weights: &mut Vec<(usize, f32)>,
) -> f32 {
    let radius = if scale < 1.0 { 1.0 / scale } else { 1.0 };
    let center = (dst_idx as f32 + offset + 0.5) / scale - 0.5;
    let s0 = (center - radius).floor().max(0.0) as u32;
    let s1 = (center + radius).ceil().min((src_len - 1) as f32).max(0.0) as u32;
    weights.clear();
    let mut wsum = 0.0f32;
    for s in s0..=s1 {
        let wt = (1.0 - (s as f32 - center).abs() / radius).max(0.0);
        weights.push((s as usize, wt));
        wsum += wt;
    }
    if wsum > 0.0 { 1.0 / wsum } else { 0.0 }
}

/// Resize straight RGBA8 bytes to `(dw, dh)` using separable triangle filtering.
/// When `cover` is true, scales to cover `(dw, dh)` and center-crops (aspect-fill).
pub fn resize_rgba_triangle(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32, cover: bool) -> Vec<u8> {
    let (sw, sh, dw, dh) = (sw.max(1), sh.max(1), dw.max(1), dh.max(1));
    let need = (sw as usize).saturating_mul(sh as usize).saturating_mul(4);
    let out_len = (dw as usize).saturating_mul(dh as usize).saturating_mul(4);
    if src.len() < need {
        return vec![0u8; out_len];
    }
    if sw == dw && sh == dh {
        return src[..need].to_vec();
    }

    let (sx_scale, sy_scale, x_off, y_off) = if cover {
        let s = (dw as f32 / sw as f32).max(dh as f32 / sh as f32);
        let rw = (sw as f32 * s).max(dw as f32);
        let rh = (sh as f32 * s).max(dh as f32);
        (s, s, (rw - dw as f32) * 0.5, (rh - dh as f32) * 0.5)
    } else {
        (dw as f32 / sw as f32, dh as f32 / sh as f32, 0.0, 0.0)
    };

    let mut horiz = vec![[0.0f32; 4]; (dw * sh) as usize];
    let mut weights = Vec::new();
    for dx in 0..dw {
        let inv = triangle_weights(dx, x_off, sx_scale, sw, &mut weights);
        for sy in 0..sh {
            let row_off = (sy * sw) as usize;
            let mut acc = [0.0f32; 4];
            for &(sx, wt) in &weights {
                let off = (row_off + sx) * 4;
                for c in 0..4 {
                    acc[c] += src[off + c] as f32 * wt;
                }
            }
            horiz[(sy * dw + dx) as usize] = [acc[0] * inv, acc[1] * inv, acc[2] * inv, acc[3] * inv];
        }
    }

    let mut out = vec![0u8; (dw * dh * 4) as usize];
    for dy in 0..dh {
        let inv = triangle_weights(dy, y_off, sy_scale, sh, &mut weights);
        for dx in 0..dw {
            let mut acc = [0.0f32; 4];
            for &(sy, wt) in &weights {
                let px = horiz[sy * dw as usize + dx as usize];
                for c in 0..4 {
                    acc[c] += px[c] * wt;
                }
            }
            let off = ((dy * dw + dx) * 4) as usize;
            for c in 0..4 {
                out[off + c] = (acc[c] * inv).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn parse_svg_tree(path: &Path) -> Option<resvg::usvg::Tree> {
    let bytes = fs::read(path).ok()?;
    let opt = resvg::usvg::Options::default();
    resvg::usvg::Tree::from_data(&bytes, &opt).ok()
}

pub fn decode_pixmap_at_size(path: &Path, size: u32) -> Option<Pixmap> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase)
        .unwrap_or_default();
    if ext == "svg" || ext == "svgz" {
        let tree = parse_svg_tree(path)?;
        let mut pixmap = Pixmap::new(size, size)?;
        let ts = tree.size();
        let scale = (size as f32 / ts.width()).min(size as f32 / ts.height());
        let ox = (size as f32 - ts.width() * scale) * 0.5;
        let oy = (size as f32 - ts.height() * scale) * 0.5;
        let tf = Transform::from_translate(ox, oy).pre_scale(scale, scale);
        resvg::render(&tree, tf, &mut pixmap.as_mut());
        return Some(pixmap);
    }

    let (sw, sh, src_rgba) = decode_raster_rgba(path)?;
    let rgba = resize_rgba_triangle(&src_rgba, sw, sh, size, size, false);
    let mut pixmap = Pixmap::new(size, size)?;
    let dst = pixmap.data_mut();
    for (dst_px, &[r, g, b, a_u8]) in dst.as_chunks_mut::<4>().0.iter_mut().zip(rgba.as_chunks::<4>().0) {
        let a = a_u8 as u16;
        dst_px[0] = ((r as u16 * a) / 255) as u8;
        dst_px[1] = ((g as u16 * a) / 255) as u8;
        dst_px[2] = ((b as u16 * a) / 255) as u8;
        dst_px[3] = a_u8;
    }
    Some(pixmap)
}

pub fn liquid_glass_frame_path() -> Option<PathBuf> {
    for name in ["liquid_glass_frame.svg", "Group 87.svg"] {
        let cand = assets_dir().join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Render an SVG asset scaled cleanly to `(w, h)` in premultiplied RGBA pixels.
pub fn render_svg_at_size(path: &Path, w: u32, h: u32) -> Option<Pixmap> {
    if w == 0 || h == 0 {
        return None;
    }
    let tree = parse_svg_tree(path)?;
    let ts = tree.size();
    let sx = w as f32 / ts.width().max(1.0);
    let sy = h as f32 / ts.height().max(1.0);
    let mut pixmap = Pixmap::new(w, h)?;
    resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());
    Some(pixmap)
}

/// Encode a rendered premultiplied-RGBA `Pixmap` into a single-image Xcursor (`left_ptr`) binary.
fn encode_xcursor_argb(pixmap: &Pixmap, hx: i32, hy: i32) -> Option<Vec<u8>> {
    let w = pixmap.width();
    let h = pixmap.height();
    let data = pixmap.data();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (w, h, 0u32, 0u32);
    for y in 0..h {
        for x in 0..w {
            if data[((y * w + x) * 4 + 3) as usize] > 0 {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x + 1);
                max_y = max_y.max(y + 1);
            }
        }
    }
    if max_x <= min_x || max_y <= min_y {
        return None;
    }
    let cw = max_x - min_x;
    let ch = max_y - min_y;
    let xhot = (hx - min_x as i32).clamp(0, cw as i32 - 1) as u32;
    let yhot = (hy - min_y as i32).clamp(0, ch as i32 - 1) as u32;

    let mut out = Vec::with_capacity(64 + (cw * ch * 4) as usize);
    out.extend_from_slice(b"Xcur");
    for v in [
        16u32,      // header size
        0x0001_0000,// version 1.0
        1u32,       // toc count
        0xfffd_0002,// chunk type: image
        24u32,      // nominal size
        28u32,      // chunk offset (16 + 12)
        36u32,      // image header size
        0xfffd_0002,// chunk type
        24u32,      // nominal size
        1u32,       // image chunk version
        cw,
        ch,
        xhot,
        yhot,
        0u32,       // delay
    ] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for y in min_y..max_y {
        for x in min_x..max_x {
            let off = ((y * w + x) * 4) as usize;
            // Xcursor expects little-endian ARGB32 = [B, G, R, A] premultiplied bytes.
            out.extend_from_slice(&[data[off + 2], data[off + 1], data[off], data[off + 3]]);
        }
    }
    Some(out)
}

fn sync_xcursor_from_pixmap(pixmap: &Pixmap, hx: i32, hy: i32, svg_path: &Path) {
    let cursors_sub = storage_dir().join("cursors").join("amice").join("cursors");
    let left_ptr = cursors_sub.join("left_ptr");
    let svg_mtime = fs::metadata(svg_path).and_then(|m| m.modified()).ok();
    let cur_mtime = fs::metadata(&left_ptr).and_then(|m| m.modified()).ok();
    if let (Some(sm), Some(cm)) = (svg_mtime, cur_mtime) {
        if cm >= sm {
            return;
        }
    }
    let Some(bytes) = encode_xcursor_argb(pixmap, hx, hy) else {
        return;
    };
    let _ = fs::create_dir_all(&cursors_sub);
    let tmp = cursors_sub.join("left_ptr.tmp");
    if fs::write(&tmp, bytes).is_ok() {
        let _ = fs::rename(&tmp, &left_ptr);
    }
}

pub fn load_pointer_svg(_size: u32) -> Option<(Pixmap, i32, i32)> {
    let svg_path = assets_dir().join("amice_pointer.svg");
    let tree = parse_svg_tree(&svg_path)?;
    let ts = tree.size();
    let w = ts.width().ceil().max(24.0) as u32;
    let h = ts.height().ceil().max(24.0) as u32;
    let mut pixmap = Pixmap::new(w, h)?;
    resvg::render(&tree, Transform::identity(), &mut pixmap.as_mut());

    // Cursor hotspot: up-left-most solid pixel in arrow quadrant
    let pdata = pixmap.data();
    let limit_x = 46.min(w);
    let limit_y = 46.min(h);
    let mut best: Option<(u32, u32, u32)> = None;
    for y in 0..limit_y {
        for x in 0..limit_x {
            let alpha = pdata[((y * w + x) * 4 + 3) as usize];
            if alpha >= 128 {
                let score = x + y;
                if best.is_none_or(|b| score < b.0) {
                    best = Some((score, x, y));
                }
            }
        }
    }
    let (hx, hy) = best.map(|(_, x, y)| (x as i32, y as i32)).unwrap_or((15, 15));
    sync_xcursor_from_pixmap(&pixmap, hx, hy, &svg_path);
    Some((pixmap, hx, hy))
}

fn draw_fallback_icon(label: &str, size: u32) -> Pixmap {
    let mut pixmap = Pixmap::new(size, size).unwrap();
    let s = size as f32;
    let mut pb = PathBuilder::new();
    let r = s * 0.22;
    rounded_rect_path(&mut pb, 2.0, 2.0, s - 4.0, s - 4.0, r);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color_rgba8(14, 87, 68, 255);
        paint.anti_alias = true;
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
    let _ = label;
    // Inner glyph mark
    let mut pb2 = PathBuilder::new();
    let pad = s * 0.30;
    rounded_rect_path(&mut pb2, pad, pad, s - pad * 2.0, s - pad * 2.0, s * 0.08);
    if let Some(path) = pb2.finish() {
        let mut paint = Paint::default();
        paint.set_color_rgba8(147, 197, 253, 220);
        paint.anti_alias = true;
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
    pixmap
}

fn draw_nine_dots_icon(size: u32) -> Pixmap {
    let mut pixmap = Pixmap::new(size, size).unwrap();
    let s = size as f32;
    let mut paint = Paint::default();
    paint.set_color_rgba8(226, 232, 240, 245);
    paint.anti_alias = true;

    let step = s * 0.24;
    let start = (s - step * 2.0) * 0.5;
    let r = (s * 0.072).max(2.0);
    for gy in 0..3 {
        for gx in 0..3 {
            let cx = start + gx as f32 * step;
            let cy = start + gy as f32 * step;
            if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
                pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
            }
        }
    }
    pixmap
}

pub fn rounded_rect_path(pb: &mut PathBuilder, x: f32, y: f32, w: f32, h: f32, r: f32) {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    if r <= 0.01 {
        if let Some(rect) = Rect::from_xywh(x, y, w, h) {
            pb.push_rect(rect);
        }
        return;
    }
    let k = r * 0.5522848;
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
}

pub const EGL_VENDOR_VAR: &str = "__EGL_VENDOR_LIBRARY_FILENAMES";
/// Set when the desktop restricted its own graphics driver (see `main`).
pub static MESA_ONLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keep the desktop's driver restriction away from the programs it starts.
pub fn restore_gpu_env(cmd: &mut Command) {
    if MESA_ONLY.load(std::sync::atomic::Ordering::SeqCst) {
        cmd.env_remove(EGL_VENDOR_VAR);
    }
}

pub fn launch_app(args: &[String], wayland_socket: &str) {
    if args.is_empty() {
        return;
    }
    let bin_name = Path::new(&args[0])
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();

    let mut final_args = args.to_vec();
    if ["google-chrome", "chromium", "chromium-browser", "brave", "brave-browser", "code"]
        .iter()
        .any(|k| bin_name.contains(k))
        && !final_args.iter().any(|a| a.starts_with("--password-store="))
    {
        final_args.push("--password-store=basic".to_string());
        if !bin_name.contains("code") {
            final_args.push("--enable-features=UseOzonePlatform".to_string());
            final_args.push("--ozone-platform=wayland".to_string());
        }
    }

    // Prefer amice's own launcher: private profile, accessibility, debug port and
    // window registration. The direct spawn below is for standalone use.
    if let Some(root) = std::env::var_os("AMICE_ROOT") {
        let amice = std::path::PathBuf::from(root).join("bin").join("amice");
        let mut cmd = Command::new(&amice);
        cmd.arg("launch")
            .args(args)
            .env("WAYLAND_DISPLAY", wayland_socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        restore_gpu_env(&mut cmd);
        let spawned = cmd.spawn();
        if let Ok(mut child) = spawned {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return;
        }
    }

    let logs = storage_dir().join("logs");
    let _ = fs::create_dir_all(&logs);
    let log_path = logs.join("apps.out");
    let out_file = OpenOptions::new().create(true).append(true).open(&log_path).ok();
    let err_file = out_file.as_ref().and_then(|f| f.try_clone().ok());

    let mut cmd = Command::new(&final_args[0]);
    cmd.args(&final_args[1..]);
    cmd.env("WAYLAND_DISPLAY", wayland_socket);
    cmd.env("XDG_SESSION_TYPE", "wayland");
    cmd.env("GDK_BACKEND", "wayland");
    cmd.env("QT_QPA_PLATFORM", "wayland");
    cmd.env("MOZ_ENABLE_WAYLAND", "1");
    cmd.env("ELECTRON_OZONE_PLATFORM_HINT", "wayland");
    cmd.env("XDG_CURRENT_DESKTOP", "GNOME");
    cmd.env_remove("DISPLAY");
    restore_gpu_env(&mut cmd);
    cmd.stdin(Stdio::null());
    if let Some(f) = out_file {
        cmd.stdout(Stdio::from(f));
    } else {
        cmd.stdout(Stdio::null());
    }
    if let Some(f) = err_file {
        cmd.stderr(Stdio::from(f));
    } else {
        cmd.stderr(Stdio::null());
    }
    unsafe {
        cmd.pre_exec(|| {
            nix_setsid();
            Ok(())
        });
    }
    match cmd.spawn() {
        Ok(child) => {
            std::thread::spawn(move || {
                let mut child = child;
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("amice-desk: failed to launch {}: {e}", final_args[0]),
    }
}

fn nix_setsid() {
    unsafe extern "C" {
        fn setsid() -> i32;
    }
    unsafe {
        setsid();
    }
}

fn push_str_array(out: &mut String, items: &[String]) {
    out.push('[');
    for (i, s) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        json::push_quoted(out, s);
    }
    out.push(']');
}

fn shell_quote_arg(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=+,@".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

/// Serialize application catalog entries as JSON matching the `DesktopEntry` schema.
pub fn push_apps_json(
    out: &mut String,
    apps: &[&DesktopApp],
    total_installed: usize,
    query: &str,
    category: &str,
) {
    use std::fmt::Write;
    let _ = write!(
        out,
        "{{\"ok\":true,\"query\":"
    );
    json::push_quoted(out, query);
    out.push_str(",\"category\":");
    json::push_quoted(out, category);
    let _ = write!(
        out,
        ",\"count\":{},\"total_installed\":{},\"applications\":[",
        apps.len(),
        total_installed
    );
    for (i, app) in apps.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let exec = app
            .args
            .iter()
            .map(|a| shell_quote_arg(a))
            .collect::<Vec<_>>()
            .join(" ");
        out.push_str("{\"id\":");
        json::push_quoted(out, &app.id);
        out.push_str(",\"name\":");
        json::push_quoted(out, &app.name);
        out.push_str(",\"generic_name\":");
        json::push_quoted(out, &app.generic_name);
        out.push_str(",\"comment\":");
        json::push_quoted(out, &app.comment);
        out.push_str(",\"exec\":");
        json::push_quoted(out, &exec);
        out.push_str(",\"command\":");
        json::push_quoted(out, &app.command);
        out.push_str(",\"args\":");
        push_str_array(out, &app.args);
        out.push_str(",\"icon\":");
        json::push_quoted(out, &app.icon);
        out.push_str(",\"wm_class\":");
        json::push_quoted(out, &app.wm_class);
        out.push_str(",\"categories\":");
        push_str_array(out, &app.categories);
        out.push_str(",\"keywords\":");
        push_str_array(out, &app.keywords);
        let _ = write!(out, ",\"terminal\":{},\"desktop_file\":", app.terminal);
        json::push_quoted(out, &app.desktop_file.to_string_lossy());
        out.push('}');
    }
    out.push_str("]}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resizer_scales_and_crops_cleanly() {
        let src = vec![200u8; 4 * 4 * 4];
        let exact = resize_rgba_triangle(&src, 4, 4, 2, 2, false);
        assert_eq!(exact.len(), 2 * 2 * 4);
        assert!(exact.iter().all(|&b| b == 200));

        // 8x4 with outer x=[0..2, 6..8) black and center x=[2..6) green -> 4x4 cover crops sides.
        let mut wide = vec![0u8; 8 * 4 * 4];
        for y in 0..4 {
            for x in 0..8 {
                let off = (y * 8 + x) * 4;
                wide[off + 1] = if (2..6).contains(&x) { 255 } else { 0 };
                wide[off + 3] = 255;
            }
        }
        let cover = resize_rgba_triangle(&wide, 8, 4, 4, 4, true);
        assert_eq!(cover.len(), 4 * 4 * 4);
        assert!(cover.as_chunks::<4>().0.iter().all(|px| px[1] == 255 && px[3] == 255));
    }

    #[test]
    fn xcursor_encoder_trims_and_swaps_bgra() {
        let mut pix = Pixmap::new(6, 6).unwrap();
        let data = pix.data_mut();
        // Set pixel at (2, 1) to RGBA (10, 20, 30, 255) and (4, 3) to (40, 50, 60, 255)
        let o1 = (6 + 2) * 4;
        data[o1..o1 + 4].copy_from_slice(&[10, 20, 30, 255]);
        let o2 = (3 * 6 + 4) * 4;
        data[o2..o2 + 4].copy_from_slice(&[40, 50, 60, 255]);

        let out = encode_xcursor_argb(&pix, 2, 1).expect("encoded xcursor");
        assert_eq!(&out[0..4], b"Xcur");
        let w = u32::from_le_bytes(out[44..48].try_into().unwrap());
        let h = u32::from_le_bytes(out[48..52].try_into().unwrap());
        let hx = u32::from_le_bytes(out[52..56].try_into().unwrap());
        let hy = u32::from_le_bytes(out[56..60].try_into().unwrap());
        assert_eq!((w, h, hx, hy), (3, 3, 0, 0));
        assert_eq!(out.len(), 64 + 3 * 3 * 4);
        // Pixel (0, 0) in cropped cursor is [B, G, R, A] = [30, 20, 10, 255]
        assert_eq!(&out[64..68], &[30, 20, 10, 255]);
    }

    #[test]
    fn bundled_assets_render_cleanly() {
        if let Some(frame_path) = liquid_glass_frame_path() {
            let pix = render_svg_at_size(&frame_path, 320, 180).expect("liquid glass frame");
            let d = pix.data();
            // Edge pixel has non-zero alpha; dead center is transparent
            assert!(d[3] > 0 || d[160 * 4 + 3] > 0);
            assert_eq!(d[(90 * 320 + 160) * 4 + 3], 0);
        }
    }
}
