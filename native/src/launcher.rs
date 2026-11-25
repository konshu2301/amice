use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use goblin::elf::Elf;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::paths::{
    ensure_storage_dirs, find_in_path, profiles_dir, project_root, resolve_utf8_lang, state_file,
    storage_dir,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeType {
    Chromium,
    Electron,
    Gecko,
    Qt,
    Gtk,
    TauriWebkit,
    Generic,
}

impl RuntimeType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chromium => "chromium",
            Self::Electron => "electron",
            Self::Gecko => "gecko",
            Self::Qt => "qt",
            Self::Gtk => "gtk",
            Self::TauriWebkit => "tauri_webkit",
            Self::Generic => "generic",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "chromium" => Self::Chromium,
            "electron" => Self::Electron,
            "gecko" => Self::Gecko,
            "qt" => Self::Qt,
            "gtk" => Self::Gtk,
            "tauri_webkit" => Self::TauriWebkit,
            _ => Self::Generic,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AppSpec {
    pub runtime: RuntimeType,
    pub debug_protocol: Option<String>,
    pub supports_cdp: bool,
    pub user_data_subdir: Option<String>,
    pub default_flags: Vec<String>,
    pub env_overrides: HashMap<String, String>,
}

impl AppSpec {
    fn new(runtime: RuntimeType, debug_protocol: Option<&str>, supports_cdp: bool) -> Self {
        Self {
            runtime,
            debug_protocol: debug_protocol.map(ToString::to_string),
            supports_cdp,
            user_data_subdir: None,
            default_flags: Vec::new(),
            env_overrides: HashMap::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DesktopEntry {
    pub id: String,
    pub name: String,
    pub generic_name: String,
    pub comment: String,
    pub exec: String,
    pub command: String,
    pub args: Vec<String>,
    pub icon: String,
    pub wm_class: String,
    pub categories: Vec<String>,
    pub keywords: Vec<String>,
    pub terminal: bool,
    pub desktop_file: String,
}

struct CatalogCache {
    fetched_at: Option<Instant>,
    apps: Vec<DesktopEntry>,
}

static CATALOG_CACHE: OnceLock<Mutex<CatalogCache>> = OnceLock::new();

fn cache_lock() -> &'static Mutex<CatalogCache> {
    CATALOG_CACHE.get_or_init(|| {
        Mutex::new(CatalogCache {
            fetched_at: None,
            apps: Vec::new(),
        })
    })
}

pub fn load_app_registry() -> HashMap<String, AppSpec> {
    let mut registry = HashMap::new();
    let cfg_paths = [
        project_root().join("window").join("apps.json"),
        storage_dir().join("apps.json"),
    ];
    for cfg in cfg_paths {
        let Ok(raw) = fs::read_to_string(&cfg) else {
            continue;
        };
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        for (name, item) in map {
            let rt_str = item.get("runtime").and_then(Value::as_str).unwrap_or("generic");
            let runtime = RuntimeType::from_str_lossy(rt_str);
            let spec = AppSpec {
                runtime,
                debug_protocol: item
                    .get("debug_protocol")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                supports_cdp: item
                    .get("supports_cdp")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                user_data_subdir: item
                    .get("user_data_subdir")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                default_flags: item
                    .get("default_flags")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                env_overrides: item
                    .get("env_overrides")
                    .and_then(Value::as_object)
                    .map(|obj| {
                        obj.iter()
                            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                            .collect()
                    })
                    .unwrap_or_default(),
            };
            registry.insert(name.to_lowercase(), spec);
        }
    }
    registry
}

pub fn find_free_port(start_port: u16, max_tries: u16, excluded: &HashSet<u16>) -> Option<u16> {
    for offset in 0..max_tries {
        let port = start_port.saturating_add(offset);
        if excluded.contains(&port) {
            continue;
        }
        let addr: SocketAddr = ([127, 0, 0, 1], port).into();
        if TcpListener::bind(addr).is_ok() {
            return Some(port);
        }
    }
    None
}

fn find_snap_dir(cmd_name: &str, resolved_path: &Path) -> Option<PathBuf> {
    let mut cur = Some(resolved_path);
    while let Some(par) = cur {
        if par.join("meta/snap.yaml").exists() {
            return Some(par.to_path_buf());
        }
        cur = par.parent();
    }
    let resolved_cmd = find_in_path(cmd_name).unwrap_or_else(|| PathBuf::from(cmd_name));
    let app_base = resolved_cmd
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(cmd_name);
    let stem = app_base.split(['-', '_']).next().unwrap_or(app_base);
    let resolved_name = resolved_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    for cand_name in [app_base, resolved_name, stem] {
        if cand_name.is_empty() {
            continue;
        }
        let cand = PathBuf::from("/snap").join(cand_name).join("current");
        if cand.join("meta/snap.yaml").exists() {
            return Some(cand);
        }
    }
    None
}

fn resolve_snap_entrypoint(snap_dir: &Path, fallback: &Path) -> PathBuf {
    let snap_yaml = snap_dir.join("meta/snap.yaml");
    let Ok(yt) = fs::read_to_string(&snap_yaml) else {
        return fallback.to_path_buf();
    };
    let s_name = match snap_dir.file_name().and_then(|n| n.to_str()) {
        Some("current") | None => snap_dir
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or(""),
        Some(other) => other,
    };

    let lines: Vec<&str> = yt.lines().collect();
    let mut command_line: Option<String> = None;
    let mut in_target_app = false;
    let target_header = format!("  {s_name}:");
    for line in &lines {
        if *line == target_header {
            in_target_app = true;
            continue;
        }
        if in_target_app {
            if !line.starts_with("    ") && !line.trim().is_empty() {
                in_target_app = false;
            } else if let Some(rest) = line.strip_prefix("    command:") {
                command_line = Some(rest.trim().to_string());
                break;
            }
        }
    }
    if command_line.is_none() {
        for line in &lines {
            if let Some(rest) = line.strip_prefix("    command:") {
                command_line = Some(rest.trim().to_string());
                break;
            }
        }
    }
    if let Some(cmd) = command_line {
        for token in cmd.split_whitespace().rev() {
            let cleaned = token
                .replace("$SNAP/", "")
                .replace("${SNAP}/", "")
                .trim_matches(['"', '\''])
                .trim_start_matches('/')
                .to_string();
            let candidate = snap_dir.join(&cleaned);
            if candidate.exists() {
                return candidate;
            }
        }
    }
    fallback.to_path_buf()
}

fn substitute_vars(input: &str, vars: &HashMap<String, String>) -> String {
    let mut out = input.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("${k}"), v);
        out = out.replace(&format!("${{{k}}}"), v);
    }
    out
}

fn unwrap_shell_script(mut path: PathBuf, snap_dir: Option<&Path>) -> PathBuf {
    for _ in 0..5 {
        if !path.is_file() {
            break;
        }
        let Ok(file) = File::open(&path) else {
            break;
        };
        let mut reader = BufReader::new(file);
        let mut first = String::new();
        if reader.read_line(&mut first).is_err() || !first.starts_with("#!") {
            break;
        }
        let mut lines = vec![first];
        let mut read_bytes = 0usize;
        while read_bytes < 65536 {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    read_bytes += n;
                    lines.push(line);
                }
            }
        }

        let parent_str = path
            .parent()
            .and_then(|p| p.to_str())
            .unwrap_or("")
            .to_string();
        let mut vars: HashMap<String, String> = HashMap::from([
            (
                "SNAP".to_string(),
                snap_dir
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string(),
            ),
            ("HERE".to_string(), parent_str.clone()),
            ("DIR".to_string(), parent_str),
        ]);

        for line in &lines {
            let trimmed = line.trim();
            let rest = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
            if let Some((k, v_raw)) = rest.split_once('=') {
                if !k.is_empty()
                    && k.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    let v = v_raw.trim().trim_matches(['"', '\'']);
                    if !v.contains('`') && !v.contains("$(") {
                        let sub = substitute_vars(v, &vars);
                        vars.insert(k.to_string(), sub);
                    }
                }
            }
        }

        let mut found: Option<String> = None;
        for line in &lines {
            let line_s = line.trim();
            if line_s.is_empty() || line_s.starts_with('#') {
                continue;
            }
            if line_s.starts_with("exec ") {
                let after = line_s.strip_prefix("exec ").unwrap_or("").trim();
                // Skip fd redirection lines like `exec 2>/dev/null`
                let first_tok = after.split_whitespace().next().unwrap_or("");
                let is_fd_redir = first_tok
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_digit())
                    || first_tok.starts_with('<')
                    || first_tok.starts_with('>');
                if !is_fd_redir {
                    let mut toks = after.split_whitespace();
                    while let Some(tok) = toks.next() {
                        if tok.starts_with('-') {
                            // skip flag and potential value if short option like -a name
                            if tok == "-a" {
                                let _ = toks.next();
                            }
                            continue;
                        }
                        let cleaned = tok.trim_matches(['"', '\'', ';', '&']);
                        if !cleaned.is_empty() {
                            found = Some(cleaned.to_string());
                        }
                        break;
                    }
                    if found.is_some() {
                        break;
                    }
                }
            }
            for suffix in ["-bin", ".bin", ".real", ".elf", ".x86_64"] {
                if let Some(pos) = line_s.find(suffix) {
                    let end = pos + suffix.len();
                    let bytes = line_s.as_bytes();
                    let mut start = pos;
                    while start > 0 {
                        let ch = bytes[start - 1] as char;
                        if ch.is_whitespace() || matches!(ch, '"' | '\'' | '(' | '=') {
                            break;
                        }
                        start -= 1;
                    }
                    let slice = &line_s[start..end];
                    if !slice.is_empty() {
                        found = Some(slice.to_string());
                        break;
                    }
                }
            }
            if found.is_some() {
                break;
            }
            if let Some(pos) = line_s.find("$HERE/") {
                let tail = &line_s[pos..];
                let tok = tail
                    .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')'))
                    .next()
                    .unwrap_or("");
                if !tok.is_empty() {
                    found = Some(tok.to_string());
                    break;
                }
            }
        }

        let Some(raw_found) = found else {
            break;
        };
        let resolved_str = substitute_vars(&raw_found, &vars);
        let cand = PathBuf::from(&resolved_str);
        let cand_p = if cand.is_absolute() {
            cand
        } else {
            path.parent()
                .map(|p| p.join(&cand))
                .unwrap_or(cand)
                .canonicalize()
                .unwrap_or_else(|_| path.join(&resolved_str))
        };
        if !cand_p.exists() || cand_p == path {
            break;
        }
        path = cand_p;
    }
    path
}

pub fn unwrap_executable(cmd_name: &str) -> PathBuf {
    let p = find_in_path(cmd_name).unwrap_or_else(|| PathBuf::from(cmd_name));
    let mut path = p.canonicalize().unwrap_or(p);
    let snap_dir = find_snap_dir(cmd_name, &path);
    if let Some(sd) = &snap_dir {
        path = resolve_snap_entrypoint(sd, &path);
    }
    unwrap_shell_script(path, snap_dir.as_deref())
}

pub fn is_snap_command(cmd_name: &str) -> bool {
    if cmd_name.is_empty() {
        return false;
    }
    let p = find_in_path(cmd_name).unwrap_or_else(|| PathBuf::from(cmd_name));
    let p_str = p.to_string_lossy();
    if p_str.contains("/snap/") || cmd_name.contains("/snap/") {
        return true;
    }
    let resolved = p.canonicalize().unwrap_or(p);
    if resolved.file_name().is_some_and(|n| n == "snap")
        || resolved == Path::new("/usr/bin/snap")
    {
        return true;
    }
    find_snap_dir(cmd_name, &resolved).is_some()
}

pub fn is_flatpak_command(cmd_name: &str) -> bool {
    Path::new(cmd_name)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("flatpak"))
}

fn extract_flatpak_app_id(cmd: &[String]) -> Option<String> {
    for tok in cmd.iter().skip(1) {
        if tok == "run" || tok.starts_with('-') || tok.starts_with("@@") {
            continue;
        }
        if tok.contains('.') {
            return Some(tok.to_lowercase());
        }
    }
    None
}

fn has_profile_files(path: &Path) -> bool {
    let Ok(entries) = fs::read_dir(path) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() || (p.is_dir() && has_profile_files(&p)) {
            return true;
        }
    }
    false
}

pub fn resolve_profile_dir(app_name: &str, session_id: Option<&str>) -> PathBuf {
    let clean_name: String = app_name
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    let clean_name = if clean_name.is_empty() {
        "app".to_string()
    } else {
        clean_name
    };
    let target_name = match session_id {
        Some(sid) if !sid.is_empty() => format!("{clean_name}-{sid}"),
        _ => clean_name.clone(),
    };

    let pdir = profiles_dir();
    let exact = pdir.join(&target_name);
    if has_profile_files(&exact) {
        return exact;
    }
    let base_exact = pdir.join(&clean_name);
    if has_profile_files(&base_exact) {
        return base_exact;
    }
    let short_stem = clean_name.split(['-', '_']).next().unwrap_or("");
    if !short_stem.is_empty() && short_stem != clean_name {
        let cand_stem = match session_id {
            Some(sid) if !sid.is_empty() => pdir.join(format!("{short_stem}-{sid}")),
            _ => pdir.join(short_stem),
        };
        if has_profile_files(&cand_stem) {
            return cand_stem;
        }
        let cand_base_stem = pdir.join(short_stem);
        if has_profile_files(&cand_base_stem) {
            return cand_base_stem;
        }
    }
    if let Ok(entries) = fs::read_dir(&pdir) {
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            if !has_profile_files(&p) {
                continue;
            }
            if let Some(pname) = p.file_name().and_then(|n| n.to_str()).map(|s| s.to_lowercase()) {
                if pname == clean_name
                    || pname.starts_with(&format!("{clean_name}-"))
                    || clean_name.starts_with(&format!("{pname}-"))
                {
                    return p;
                }
            }
        }
    }
    let target = pdir.join(&target_name);
    let _ = fs::create_dir_all(&target);
    target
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

fn strip_field_codes(raw_exec: &str) -> String {
    let mut out = String::with_capacity(raw_exec.len());
    let bytes = raw_exec.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 1 < bytes.len() && (bytes[i + 1] as char).is_ascii_alphabetic() {
            i += 2;
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out.trim().to_string()
}

pub fn parse_desktop_file(file_path: &Path) -> Option<DesktopEntry> {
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
    if raw_exec.is_empty() || name.is_empty() {
        return None;
    }
    if data
        .get("NoDisplay")
        .is_some_and(|s| s.eq_ignore_ascii_case("true"))
        || data
            .get("Hidden")
            .is_some_and(|s| s.eq_ignore_ascii_case("true"))
    {
        return None;
    }

    let clean_exec = strip_field_codes(&raw_exec);
    let cmd_tokens: Vec<String> = clean_exec.split_whitespace().map(ToString::to_string).collect();
    if cmd_tokens.is_empty() {
        return None;
    }
    let id = file_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("app")
        .to_string();

    Some(DesktopEntry {
        id,
        name,
        generic_name: data.get("GenericName").cloned().unwrap_or_default(),
        comment: data.get("Comment").cloned().unwrap_or_default(),
        command: cmd_tokens[0].clone(),
        exec: clean_exec,
        args: cmd_tokens,
        icon: data.get("Icon").cloned().unwrap_or_default(),
        wm_class: data.get("StartupWMClass").cloned().unwrap_or_default(),
        categories: data
            .get("Categories")
            .map(|c| {
                c.split(';')
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        keywords: data
            .get("Keywords")
            .map(|c| {
                c.split(';')
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        terminal: data
            .get("Terminal")
            .is_some_and(|s| s.eq_ignore_ascii_case("true")),
        desktop_file: file_path.to_string_lossy().to_string(),
    })
}

pub fn get_installed_applications(force_refresh: bool) -> Vec<DesktopEntry> {
    let lock = cache_lock();
    if !force_refresh {
        if let Ok(guard) = lock.lock() {
            if let Some(ts) = guard.fetched_at {
                if ts.elapsed().as_secs_f64() < 15.0 && !guard.apps.is_empty() {
                    return guard.apps.clone();
                }
            }
        }
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut apps: Vec<DesktopEntry> = Vec::new();
    for dir in get_desktop_search_dirs() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            if let Some(parsed) = parse_desktop_file(&p) {
                let key = parsed.name.to_lowercase();
                if seen.insert(key) {
                    apps.push(parsed);
                }
            }
        }
    }

    if let Ok(mut guard) = lock.lock() {
        guard.fetched_at = Some(Instant::now());
        guard.apps = apps.clone();
    }
    apps
}

pub fn search_applications(
    query: &str,
    category: &str,
    limit: usize,
    force_refresh: bool,
) -> Vec<DesktopEntry> {
    let all_apps = get_installed_applications(force_refresh);
    let q = query.trim().to_lowercase();
    let q_norm = q.replace([' ', '-', '_'], "");
    let cat_q = category.trim().to_lowercase();
    let is_short = q.len() <= 2;

    let mut scored: Vec<(i32, DesktopEntry)> = Vec::new();
    for app in all_apps {
        let cats_lower: Vec<String> = app.categories.iter().map(|c| c.to_lowercase()).collect();
        if !cat_q.is_empty() && !cats_lower.iter().any(|c| c.contains(&cat_q)) {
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
            .and_then(|n| n.to_str())
            .unwrap_or(&app.command)
            .to_lowercase();
        let stem = app.id.to_lowercase();
        let wm_class = app.wm_class.to_lowercase();
        let keywords: Vec<String> = app.keywords.iter().map(|k| k.to_lowercase()).collect();

        let mut score = 0;
        if q == name || (!q_norm.is_empty() && q_norm == name_norm) {
            score += 250;
        } else if name.starts_with(&q) || (!q_norm.is_empty() && name_norm.starts_with(&q_norm)) {
            score += 140;
        } else if name.split_whitespace().any(|w| w.starts_with(&q)) {
            score += 110;
        } else if !is_short && name.contains(&q) {
            score += 70;
        }

        if q == gen_name {
            score += 130;
        } else if gen_name.starts_with(&q)
            || gen_name.split_whitespace().any(|w| w.starts_with(&q))
        {
            score += 90;
        } else if !is_short && gen_name.contains(&q) {
            score += 60;
        }

        if q == cmd || q == stem || (!wm_class.is_empty() && q == wm_class) {
            score += 160;
        } else if cmd.starts_with(&q)
            || stem.starts_with(&q)
            || (!wm_class.is_empty() && wm_class.starts_with(&q))
        {
            score += 100;
        } else if !is_short
            && (cmd.contains(&q) || stem.contains(&q) || (!wm_class.is_empty() && wm_class.contains(&q)))
        {
            score += 50;
        }

        for kw in &keywords {
            if q == *kw {
                score += 80;
            } else if kw.starts_with(&q) || kw.split_whitespace().any(|w| w.starts_with(&q)) {
                score += 50;
            } else if !is_short && kw.contains(&q) {
                score += 30;
            }
        }

        for cat in &cats_lower {
            if q == *cat {
                score += 40;
            } else if !is_short && cat.contains(&q) {
                score += 20;
            }
        }

        if !is_short && comment.contains(&q) {
            score += 15;
        }

        if score > 0 {
            scored.push((score, app));
        }
    }

    if q.is_empty() {
        scored.sort_by(|a, b| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase()));
    } else {
        scored.sort_by(|a, b| b.0.cmp(&a.0));
    }

    scored.into_iter().take(limit).map(|(_, app)| app).collect()
}

pub fn resolve_desktop_entry(name_query: &str) -> Option<Vec<String>> {
    search_applications(name_query, "", 1, false)
        .into_iter()
        .next()
        .map(|a| a.args)
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

pub fn detect_runtime_from_binary(exe_path: &str) -> RuntimeType {
    let real = unwrap_executable(exe_path);
    let path = real.canonicalize().unwrap_or(real);
    if let Some(parent) = path.parent() {
        if parent.join("libxul.so").exists()
            || parent.join("omni.ja").exists()
            || parent.join("dependentlibs.list").exists()
            || parent.join("platform.ini").exists()
        {
            return RuntimeType::Gecko;
        }
        if parent.join("resources/app.asar").exists()
            || parent.parent().is_some_and(|p| p.join("resources/app.asar").exists())
            || parent.join("resources/app").is_dir()
            || parent.parent().is_some_and(|p| p.join("resources/app").is_dir())
        {
            return RuntimeType::Electron;
        }
        if parent.join("chrome-sandbox").exists()
            || parent.join("chrome_crashpad_handler").exists()
            || parent.join("v8_context_snapshot.bin").exists()
            || parent.join("resources.pak").exists()
        {
            return RuntimeType::Chromium;
        }
        if parent.join("qt.conf").exists()
            || parent.parent().is_some_and(|p| p.join("bin/qt.conf").exists())
            || parent.join("plugins/platforms").exists()
        {
            return RuntimeType::Qt;
        }
        if parent.join("tauri.conf.json").exists() {
            return RuntimeType::TauriWebkit;
        }
    }

    let Ok(mut file) = File::open(&path) else {
        return RuntimeType::Generic;
    };
    let mut head_buf = Vec::new();
    let _ = file.by_ref().take(512 * 1024).read_to_end(&mut head_buf);

    // 1. Parse ELF DT_NEEDED & dynamic symbols natively via goblin when full ELF header fits
    if head_buf.starts_with(b"\x7fELF") {
        // Read full file up to 32MB if dynamic section lies beyond 512KB
        let full_buf = if head_buf.len() == 512 * 1024 {
            let mut rest = head_buf.clone();
            let _ = file.take(32 * 1024 * 1024).read_to_end(&mut rest);
            rest
        } else {
            head_buf.clone()
        };

        if let Ok(elf) = Elf::parse(&full_buf) {
            let mut markers: Vec<&str> = Vec::new();
            markers.extend(elf.libraries.iter().copied());
            for sym in &elf.dynsyms {
                if let Some(name) = elf.dynstrtab.get_at(sym.st_name) {
                    markers.push(name);
                }
            }
            for m in &markers {
                if m.contains("libxul.so") || m.contains("XRE_main") {
                    return RuntimeType::Gecko;
                }
                if m.contains("ELECTRON_RUN_AS_NODE") || m.contains("app.asar") {
                    return RuntimeType::Electron;
                }
                if m.contains("libQt6") || m.contains("libQt5") || m.contains("QtCore") || m.contains("QApplication") {
                    return RuntimeType::Qt;
                }
                if m.contains("libgtk-3") || m.contains("libgtk-4") || m.contains("gtk_init") {
                    return RuntimeType::Gtk;
                }
                if m.contains("libwebkit2gtk") || m.contains("webkit_web_view") {
                    return RuntimeType::TauriWebkit;
                }
                if m.contains("ChromeMain") || m.contains("libcontent") {
                    return RuntimeType::Chromium;
                }
            }
        }
    }

    // Fallback raw marker scan
    if contains_subslice(&head_buf, b"libxul.so") || contains_subslice(&head_buf, b"XRE_main") {
        return RuntimeType::Gecko;
    }
    if contains_subslice(&head_buf, b"ELECTRON_RUN_AS_NODE") || contains_subslice(&head_buf, b"app.asar") {
        return RuntimeType::Electron;
    }
    if contains_subslice(&head_buf, b"libQt6")
        || contains_subslice(&head_buf, b"libQt5")
        || contains_subslice(&head_buf, b"QtCore")
        || contains_subslice(&head_buf, b"QApplication")
    {
        return RuntimeType::Qt;
    }
    if contains_subslice(&head_buf, b"libgtk-3")
        || contains_subslice(&head_buf, b"libgtk-4")
        || contains_subslice(&head_buf, b"gtk_init")
    {
        return RuntimeType::Gtk;
    }
    if contains_subslice(&head_buf, b"libwebkit2gtk") || contains_subslice(&head_buf, b"webkit_web_view") {
        return RuntimeType::TauriWebkit;
    }
    if contains_subslice(&head_buf, b"ChromeMain") || contains_subslice(&head_buf, b"libcontent") {
        return RuntimeType::Chromium;
    }

    RuntimeType::Generic
}

pub fn resolve_app_spec(exe_path: &str) -> AppSpec {
    let base_name = Path::new(exe_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(exe_path)
        .to_lowercase();
    let registry = load_app_registry();
    if let Some(spec) = registry.get(&base_name) {
        return spec.clone();
    }
    for (reg_name, spec) in &registry {
        if base_name.starts_with(reg_name) {
            return spec.clone();
        }
    }

    let runtime = detect_runtime_from_binary(exe_path);
    match runtime {
        RuntimeType::Chromium => AppSpec::new(runtime, Some("cdp"), true),
        RuntimeType::Gecko | RuntimeType::Electron | RuntimeType::Qt | RuntimeType::Gtk => {
            AppSpec::new(runtime, Some("atspi"), false)
        }
        RuntimeType::TauriWebkit => AppSpec::new(runtime, Some("webkit"), false),
        RuntimeType::Generic => AppSpec::new(runtime, Some("atspi"), false),
    }
}

pub fn resolve_host_dbus_address(explicit: Option<&str>) -> String {
    if let Some(e) = explicit {
        if !e.is_empty() {
            return e.to_string();
        }
    }
    if let Ok(h) = std::env::var("AMICE_HOST_DBUS_ADDRESS") {
        if !h.is_empty() && !h.contains("/tmp/dbus-") {
            return h;
        }
    }
    if let Ok(s) = std::env::var("DBUS_SESSION_BUS_ADDRESS") {
        if !s.is_empty() && !s.contains("/tmp/dbus-") {
            return s;
        }
    }
    let uid = nix::unistd::getuid();
    format!("unix:path=/run/user/{uid}/bus")
}

fn read_active_display_context() -> Value {
    let sf = state_file();
    let Ok(raw) = fs::read_to_string(&sf) else {
        return Value::Null;
    };
    let Ok(data) = serde_json::from_str::<Value>(&raw) else {
        return Value::Null;
    };
    let pid = data.get("pid").and_then(Value::as_i64).unwrap_or(0) as i32;
    if pid > 0 && nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok() {
        return data;
    }
    Value::Null
}

fn cleanup_singleton_locks(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("Singleton") {
            let _ = fs::remove_file(&p);
        } else if p.is_dir() {
            cleanup_singleton_locks(&p);
        }
    }
}

pub fn now_epoch_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Clone, Debug)]
pub struct PreparedCommand {
    pub argv: Vec<String>,
    pub env: HashMap<String, String>,
    pub meta: Value,
}

pub fn prepare_command(
    raw_cmd: &[String],
    wayland_socket: Option<&str>,
    session_id: Option<&str>,
    host_bus: Option<&str>,
    private_bus: Option<&str>,
    private_a11y: Option<&str>,
) -> Result<PreparedCommand, String> {
    if raw_cmd.is_empty() {
        return Err("Cannot prepare an empty command".to_string());
    }
    ensure_storage_dirs();

    let mut cmd = raw_cmd.to_vec();
    let mut raw_exe = cmd[0].clone();

    if find_in_path(&raw_exe).is_none() && !Path::new(&raw_exe).exists() {
        let full_query = cmd.join(" ");
        if let Some(resolved_cmd) = resolve_desktop_entry(&full_query) {
            cmd = resolved_cmd;
            raw_exe = cmd[0].clone();
        } else if let Some(mut resolved_cmd) = resolve_desktop_entry(&raw_exe) {
            resolved_cmd.extend(cmd.into_iter().skip(1));
            cmd = resolved_cmd;
            raw_exe = cmd[0].clone();
        }
    }

    let is_snap = is_snap_command(&raw_exe);
    let is_flatpak = is_flatpak_command(&raw_exe);
    if is_flatpak {
        cmd.retain(|tok| !tok.starts_with("@@"));
    }

    let real_exe = unwrap_executable(&raw_exe);
    let raw_name = Path::new(&raw_exe)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&raw_exe)
        .to_lowercase();
    let unwrapped_name = real_exe
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&raw_name)
        .to_lowercase();

    let active_ctx = read_active_display_context();
    let resolved_socket = wayland_socket
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            active_ctx
                .get("socket")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .or_else(|| std::env::var("WAYLAND_DISPLAY").ok())
        .unwrap_or_else(|| "wayland-1".to_string());

    let mut used_ports: HashSet<u16> = HashSet::new();
    if let Some(metas) = active_ctx.get("meta").and_then(Value::as_array) {
        for m in metas {
            if let Some(dp) = m.get("debug_port").and_then(Value::as_u64) {
                used_ports.insert(dp as u16);
            }
        }
    }

    let app_spec = resolve_app_spec(&raw_exe);

    let profile_dir = if is_flatpak {
        let fp_id = extract_flatpak_app_id(&cmd).unwrap_or_else(|| raw_name.clone());
        resolve_profile_dir(&fp_id, session_id)
    } else {
        let p = resolve_profile_dir(&raw_name, session_id);
        if !has_profile_files(&p) && unwrapped_name != raw_name && !unwrapped_name.ends_with(".sh") {
            let cand = resolve_profile_dir(&unwrapped_name, session_id);
            if has_profile_files(&cand) {
                cand
            } else {
                p
            }
        } else {
            p
        }
    };
    let _ = fs::create_dir_all(&profile_dir);
    cleanup_singleton_locks(&profile_dir);

    let user_data_path = match &app_spec.user_data_subdir {
        Some(sub) => {
            let p = profile_dir.join(sub);
            let _ = fs::create_dir_all(&p);
            p
        }
        None => profile_dir.clone(),
    };

    let resolved_host_bus = resolve_host_dbus_address(host_bus);
    let resolved_private_bus = private_bus
        .map(ToString::to_string)
        .or_else(|| std::env::var("AMICE_PRIVATE_DBUS_ADDRESS").ok())
        .or_else(|| {
            active_ctx
                .get("bus")
                .and_then(|b| b.get("address"))
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .unwrap_or_default();

    let uid = nix::unistd::getuid();
    let host_a11y = format!("unix:path=/run/user/{uid}/at-spi/bus_0");
    let resolved_private_a11y = private_a11y
        .map(ToString::to_string)
        .or_else(|| std::env::var("AMICE_PRIVATE_A11Y_ADDRESS").ok())
        .or_else(|| {
            active_ctx
                .get("a11y")
                .and_then(|a| a.get("address"))
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .unwrap_or_default();

    let a11y_addr = if is_snap || is_flatpak || resolved_private_a11y.is_empty() {
        host_a11y
    } else {
        resolved_private_a11y
    };

    let sdir = storage_dir();
    let mut env = HashMap::from([
        ("WAYLAND_DISPLAY".to_string(), resolved_socket),
        ("LANG".to_string(), resolve_utf8_lang()),
        ("XDG_SESSION_TYPE".to_string(), "wayland".to_string()),
        ("XDG_CURRENT_DESKTOP".to_string(), "GNOME".to_string()),
        ("GDK_BACKEND".to_string(), "wayland".to_string()),
        ("QT_QPA_PLATFORM".to_string(), "wayland".to_string()),
        ("CLUTTER_BACKEND".to_string(), "wayland".to_string()),
        ("SDL_VIDEODRIVER".to_string(), "wayland".to_string()),
        ("MOZ_ENABLE_WAYLAND".to_string(), "1".to_string()),
        ("MOZ_ACCESSIBILITY".to_string(), "1".to_string()),
        ("ELECTRON_OZONE_PLATFORM_HINT".to_string(), "wayland".to_string()),
        ("XDG_DATA_HOME".to_string(), sdir.join("data").to_string_lossy().to_string()),
        ("XDG_CONFIG_HOME".to_string(), profile_dir.join("config").to_string_lossy().to_string()),
        ("XDG_CACHE_HOME".to_string(), profile_dir.join("cache").to_string_lossy().to_string()),
        ("XDG_STATE_HOME".to_string(), profile_dir.join("state").to_string_lossy().to_string()),
        ("ACCESSIBILITY_ENABLED".to_string(), "1".to_string()),
        ("GNOME_ACCESSIBILITY".to_string(), "1".to_string()),
        ("QT_ACCESSIBILITY".to_string(), "1".to_string()),
        ("QT_LINUX_ACCESSIBILITY_ALWAYS_ON".to_string(), "1".to_string()),
        ("NO_AT_BRIDGE".to_string(), "0".to_string()),
        ("AT_SPI_BUS_ADDRESS".to_string(), a11y_addr),
    ]);

    // Draw the virtual pointer (and every app's cursor) as the amice pointer.
    if let Some(cdir) = crate::paths::ensure_cursor_theme() {
        env.insert("XCURSOR_THEME".to_string(), "amice".to_string());
        env.insert("XCURSOR_SIZE".to_string(), "24".to_string());
        env.insert(
            "XCURSOR_PATH".to_string(),
            format!(
                "{}:/usr/share/icons:/usr/local/share/icons:/usr/share/pixmaps",
                cdir.to_string_lossy()
            ),
        );
    }

    if is_snap || is_flatpak {
        env.insert("DBUS_SESSION_BUS_ADDRESS".to_string(), resolved_host_bus);
    } else if !resolved_private_bus.is_empty() {
        env.insert("DBUS_SESSION_BUS_ADDRESS".to_string(), resolved_private_bus);
    }

    for (k, v) in app_spec.env_overrides {
        env.insert(k, v);
    }

    let app_profile_name = profile_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("app")
        .to_string();

    let mut debug_protocol = app_spec.debug_protocol.clone();
    let mut debug_port: Option<u16> = None;

    match app_spec.runtime {
        RuntimeType::Chromium | RuntimeType::Electron => {
            let mut flags = vec![
                format!("--user-data-dir={}", user_data_path.display()),
                // Basic avoids interactive gcr-prompter Unlock Keyring dialogs stalling headless browser automation.
                "--password-store=basic".to_string(),
                "--force-renderer-accessibility".to_string(),
                "--ozone-platform=wayland".to_string(),
                "--enable-features=UseOzonePlatform,WaylandWindowDecorations".to_string(),
            ];
            if app_spec.supports_cdp {
                let port = find_free_port(9222, 100, &used_ports)
                    .ok_or_else(|| "No free CDP port available".to_string())?;
                used_ports.insert(port);
                debug_port = Some(port);
                debug_protocol = Some("cdp".to_string());
                flags.extend([
                    format!("--remote-debugging-port={port}"),
                    "--remote-debugging-address=127.0.0.1".to_string(),
                    "--remote-allow-origins=*".to_string(),
                    "--no-first-run".to_string(),
                    "--no-default-browser-check".to_string(),
                ]);
            }
            flags.extend(app_spec.default_flags);
            let mut to_add = Vec::new();
            for arg in flags {
                let key = arg.split('=').next().unwrap_or(&arg);
                if !cmd.iter().any(|x| x == key || x.starts_with(&format!("{key}="))) {
                    to_add.push(arg);
                }
            }
            cmd.splice(1..1, to_add);
        }
        RuntimeType::TauriWebkit => {
            let port = find_free_port(9222, 100, &used_ports)
                .ok_or_else(|| "No free WebKit port available".to_string())?;
            debug_port = Some(port);
            debug_protocol = Some("webkit".to_string());
            env.insert("WEBKIT_INSPECTOR_SERVER".to_string(), format!("127.0.0.1:{port}"));
            env.insert("WEBKIT_INSPECTOR_HTTP_SERVER".to_string(), format!("127.0.0.1:{port}"));
        }
        RuntimeType::Qt => {
            if !cmd.iter().any(|x| x == "-platform") {
                cmd.splice(1..1, ["-platform".to_string(), "wayland".to_string()]);
            }
            for f in app_spec.default_flags {
                if !cmd.contains(&f) {
                    cmd.push(f);
                }
            }
        }
        RuntimeType::Gecko => {
            let flags = vec![
                "--profile".to_string(),
                profile_dir.to_string_lossy().to_string(),
                "--new-instance".to_string(),
                "--no-default-browser-check".to_string(),
            ];
            let to_add: Vec<String> = flags.into_iter().filter(|f| !cmd.contains(f)).collect();
            cmd.splice(1..1, to_add);
            env.insert("MOZ_ENABLE_WAYLAND".to_string(), "1".to_string());
            env.insert("MOZ_ACCESSIBILITY".to_string(), "1".to_string());
        }
        RuntimeType::Gtk | RuntimeType::Generic => {}
    }

    let meta = json!({
        "app": app_profile_name,
        "runtime": app_spec.runtime.as_str(),
        "debug_protocol": debug_protocol,
        "debug_port": debug_port,
        "profile_dir": profile_dir.to_string_lossy().to_string(),
        "session_id": session_id.unwrap_or("default"),
        "is_snap": is_snap,
        "is_flatpak": is_flatpak,
    });

    Ok(PreparedCommand { argv: cmd, env, meta })
}
