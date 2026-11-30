use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use goblin::elf::Elf;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::desk::apps;
use crate::paths::{
    amice_binary, ensure_storage_dirs, find_in_path, profiles_dir, project_root, resolve_utf8_lang,
    state_file, storage_dir,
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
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
    #[serde(skip_serializing)]
    pub mime_types: Vec<String>,
    pub terminal: bool,
    pub desktop_file: String,
}

pub fn load_app_registry() -> HashMap<String, AppSpec> {
    let mut registry = HashMap::new();
    let cfg_paths = [
        project_root().join("apps.json"),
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

pub fn get_installed_applications(force_refresh: bool) -> Vec<DesktopEntry> {
    search_applications("", "", 2000, force_refresh)
}

pub fn search_applications(
    query: &str,
    category: &str,
    limit: usize,
    force_refresh: bool,
) -> Vec<DesktopEntry> {
    match crate::client::apps_query(query, category, limit, force_refresh) {
        Some(mut reply) => serde_json::from_value(reply["applications"].take()).unwrap_or_default(),
        None => {
            let all = apps::load_installed_applications();
            let found = apps::search_apps(&all, query, category, limit.clamp(1, 2000));
            found.into_iter().cloned().collect()
        }
    }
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

const BINARY_RUNTIME_MARKERS: &[(&[&str], RuntimeType)] = &[
    (&["libxul.so", "XRE_main"], RuntimeType::Gecko),
    (&["ELECTRON_RUN_AS_NODE", "app.asar"], RuntimeType::Electron),
    (&["libQt6", "libQt5", "QtCore", "QApplication"], RuntimeType::Qt),
    (&["libgtk-3", "libgtk-4", "gtk_init"], RuntimeType::Gtk),
    (&["libwebkit2gtk", "webkit_web_view"], RuntimeType::TauriWebkit),
    (&["ChromeMain", "libcontent"], RuntimeType::Chromium),
];

fn match_runtime_marker(mut has_marker: impl FnMut(&str) -> bool) -> Option<RuntimeType> {
    BINARY_RUNTIME_MARKERS.iter().find_map(|(patterns, rt)| {
        patterns.iter().any(|pat| has_marker(pat)).then_some(*rt)
    })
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
            if let Some(rt) = match_runtime_marker(|pat| markers.iter().any(|m| m.contains(pat))) {
                return rt;
            }
        }
    }

    // Fallback raw marker scan
    match_runtime_marker(|pat| contains_subslice(&head_buf, pat.as_bytes()))
        .unwrap_or(RuntimeType::Generic)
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

fn desktop_exec_quote(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b)) {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn upsert_mimeapps(path: &Path, defaults: &[(&str, &str)]) {
    let existing = fs::read_to_string(path).unwrap_or_default();
    let mut lines: Vec<String> = Vec::new();
    let mut in_default = false;
    let mut saw_default = false;
    let mut remaining: HashMap<&str, &str> = defaults.iter().copied().collect();

    for raw_line in existing.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_default {
                for (k, v) in remaining.drain() {
                    lines.push(format!("{k}={v}"));
                }
            }
            in_default = trimmed == "[Default Applications]";
            if in_default {
                saw_default = true;
            }
            lines.push(raw_line.to_string());
            continue;
        }
        if in_default {
            if let Some((k, _)) = trimmed.split_once('=') {
                let key = k.trim();
                if let Some(val) = remaining.remove(key) {
                    lines.push(format!("{key}={val}"));
                    continue;
                }
            }
        }
        lines.push(raw_line.to_string());
    }
    if in_default {
        for (k, v) in remaining.drain() {
            lines.push(format!("{k}={v}"));
        }
    }
    if !saw_default {
        if !lines.is_empty() && !lines.last().is_some_and(String::is_empty) {
            lines.push(String::new());
        }
        lines.push("[Default Applications]".to_string());
        for (k, v) in defaults {
            lines.push(format!("{k}={v}"));
        }
    }
    let next = format!("{}\n", lines.join("\n"));
    if next != existing {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, next);
    }
}

fn write_if_changed(path: &Path, content: &str, mode: u32) -> bool {
    use std::os::unix::fs::PermissionsExt;
    if fs::read_to_string(path).ok().as_deref() == Some(content) {
        return false;
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if fs::write(path, content).is_ok() {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
        return true;
    }
    false
}

/// Ensure private XDG URI handlers route `http`/`https` through `amice open` so
/// external browser sign-in flows stay inside the nested desktop.
pub fn prepend_path_dir(dir: &Path, current_path: Option<&str>) -> String {
    let dir_str = dir.to_string_lossy();
    let mut parts: Vec<String> = vec![dir_str.to_string()];
    if let Some(cur) = current_path {
        for entry in cur.split(':').filter(|s| !s.is_empty() && *s != dir_str.as_ref()) {
            parts.push(entry.to_string());
        }
    }
    parts.join(":")
}

pub fn ensure_xdg_url_handlers(profile_dir: Option<&Path>) -> Option<PathBuf> {
    let amice_bin = amice_binary();
    let bin_dir = storage_dir().join("data/bin");
    let open_script = bin_dir.join("amice-open");
    let quoted_bin = format!("'{}'", amice_bin.to_string_lossy().replace('\'', "'\"'\"'"));
    let quoted_dir = format!("'{}'", bin_dir.to_string_lossy().replace('\'', "'\"'\"'"));
    let script_body = format!("#!/bin/sh\nexec {quoted_bin} open \"$@\"\n");
    write_if_changed(&open_script, &script_body, 0o755);

    let fallback_path = format!(
        "_clean=\"\"; _ifs=\"$IFS\"; IFS=:\nfor _p in $PATH; do [ -n \"$_p\" ] && [ \"$_p\" != {quoted_dir} ] && _clean=\"${{_clean:+$_clean:}}$_p\"; done\nIFS=\"$_ifs\"\nexport PATH=\"$_clean\"\n"
    );
    let xdg_open_script = format!(
        "#!/bin/sh\nfor _a in \"$@\"; do\n  case \"$_a\" in\n    --) break ;;\n    -*) continue ;;\n    file://*) break ;;\n    *://*) exec {quoted_bin} open \"$_a\" ;;\n    *) break ;;\n  esac\ndone\n{fallback_path}exec xdg-open \"$@\"\n"
    );
    write_if_changed(&bin_dir.join("xdg-open"), &xdg_open_script, 0o755);

    let gio_script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"open\" ]; then\n  _first=1\n  for _a in \"$@\"; do\n    [ \"$_first\" = 1 ] && _first=0 && continue\n    case \"$_a\" in\n      --) break ;;\n      -*) continue ;;\n      file://*) break ;;\n      *://*) exec {quoted_bin} open \"$_a\" ;;\n      *) break ;;\n    esac\n  done\nfi\n{fallback_path}exec gio \"$@\"\n"
    );
    write_if_changed(&bin_dir.join("gio"), &gio_script, 0o755);

    let apps_dir = storage_dir().join("data/applications");
    let exec_bin = desktop_exec_quote(&amice_bin.to_string_lossy());
    let browser_desktop = format!(
        "[Desktop Entry]\nVersion=1.0\nType=Application\nName=amice URI Handler\nExec={exec_bin} open %u\nNoDisplay=true\nStartupNotify=false\nMimeType=text/html;x-scheme-handler/http;x-scheme-handler/https;\n"
    );
    let changed = write_if_changed(&apps_dir.join("amice-open.desktop"), &browser_desktop, 0o644);

    let defaults = [
        ("x-scheme-handler/http", "amice-open.desktop"),
        ("x-scheme-handler/https", "amice-open.desktop"),
        ("text/html", "amice-open.desktop"),
    ];
    upsert_mimeapps(&apps_dir.join("mimeapps.list"), &defaults);
    if let Some(pdir) = profile_dir {
        upsert_mimeapps(&pdir.join("config/mimeapps.list"), &defaults);
    }
    if changed {
        if let Some(upd) = find_in_path("update-desktop-database") {
            let _ = std::process::Command::new(upd).arg(&apps_dir).output();
        }
    }
    Some(open_script)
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

    let open_script = ensure_xdg_url_handlers(Some(&profile_dir));

    let sdir = storage_dir();
    let mut env = HashMap::from([
        ("AMICE_ROOT".to_string(), project_root().to_string_lossy().to_string()),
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
    ]);
    if let Some(script) = open_script {
        if let Some(bin_dir) = script.parent() {
            let cur_path = std::env::var("PATH").ok();
            env.insert(
                "PATH".to_string(),
                prepend_path_dir(bin_dir, cur_path.as_deref()),
            );
        }
        env.insert("BROWSER".to_string(), script.to_string_lossy().to_string());
    }
    if !resolved_private_a11y.is_empty() {
        env.insert("AT_SPI_BUS_ADDRESS".to_string(), resolved_private_a11y);
    }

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
