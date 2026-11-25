use std::path::{Path, PathBuf};

/// Return the amice project root directory.
pub fn project_root() -> PathBuf {
    if let Ok(env_root) = std::env::var("AMICE_ROOT") {
        let p = PathBuf::from(env_root);
        if p.exists() {
            return p;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        // bin/amice -> project root
        if let Some(parent) = exe.parent() {
            if parent.file_name().is_some_and(|n| n == "bin") {
                if let Some(root) = parent.parent() {
                    if root.join("window").join("shell.py").exists() {
                        return root.to_path_buf();
                    }
                }
            }
            // native/target/release/amice -> project root
            if let Some(target_dir) = parent.parent() {
                if let Some(native_dir) = target_dir.parent() {
                    if native_dir.file_name().is_some_and(|n| n == "native") {
                        if let Some(root) = native_dir.parent() {
                            if root.join("window").join("shell.py").exists() {
                                return root.to_path_buf();
                            }
                        }
                    }
                }
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn storage_dir() -> PathBuf {
    project_root().join("storage")
}

pub fn profiles_dir() -> PathBuf {
    storage_dir().join("profiles")
}

pub fn keyrings_dir() -> PathBuf {
    storage_dir().join("keyrings")
}

pub fn logs_dir() -> PathBuf {
    storage_dir().join("logs")
}

pub fn labwc_cfg_dir() -> PathBuf {
    storage_dir().join("labwc")
}

pub fn cursors_dir() -> PathBuf {
    storage_dir().join("cursors")
}

/// Last known position of the virtual pointer ("x y"), shared between amice processes.
pub fn pointer_pos_file() -> PathBuf {
    storage_dir().join("pointer.pos")
}

/// Keystroke events (JSON lines) for the shell's on-screen card. Lives on tmpfs,
/// private to the user, so typed text is never written into the project tree.
/// `AMICE_HUD_FILE` overrides the location (window/hud.py honours it too).
pub fn hud_file() -> PathBuf {
    if let Ok(p) = std::env::var("AMICE_HUD_FILE") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    runtime_dir().join("amice").join("hud.jsonl")
}

/// Make sure the amice Xcursor theme (built from window/assets/amice_pointer.svg)
/// exists and is current. Returns the theme search root, or None when the theme
/// is disabled (`AMICE_CURSOR=off`) or could not be built.
pub fn ensure_cursor_theme() -> Option<PathBuf> {
    let disabled = std::env::var("AMICE_CURSOR")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0" | "false" | "default"))
        .unwrap_or(false);
    if disabled {
        return None;
    }
    let root = project_root();
    let svg = root.join("window").join("assets").join("amice_pointer.svg");
    let script = root.join("window").join("cursor_theme.py");
    let built = cursors_dir().join("amice").join("cursors").join("left_ptr");
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let fresh = match mtime(&built) {
        Some(b) => [mtime(&svg), mtime(&script)].iter().flatten().all(|src| *src <= b),
        None => false,
    };
    if !fresh {
        if let Some(py) = find_in_path("python3") {
            let _ = std::process::Command::new(py)
                .args(["-W", "ignore", "-m", "window.cursor_theme"])
                .current_dir(&root)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
    built.is_file().then(cursors_dir)
}

pub fn state_file() -> PathBuf {
    storage_dir().join("display.json")
}

pub fn dock_config_file() -> PathBuf {
    storage_dir().join("dock.json")
}

pub fn runtime_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    let uid = nix::unistd::getuid();
    PathBuf::from(format!("/run/user/{uid}"))
}

pub fn ensure_storage_dirs() {
    let _ = std::fs::create_dir_all(profiles_dir());
    let _ = std::fs::create_dir_all(keyrings_dir());
    let _ = std::fs::create_dir_all(logs_dir());
}

pub fn get_version() -> String {
    let ver_file = project_root().join("VERSION");
    if let Ok(raw) = std::fs::read_to_string(&ver_file) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    env!("CARGO_PKG_VERSION").to_string()
}

pub fn resolve_utf8_lang() -> String {
    if let Ok(lang) = std::env::var("LANG") {
        let lower = lang.to_lowercase();
        if lower.contains("utf-8") || lower.contains("utf8") {
            return lang;
        }
    }
    "C.UTF-8".to_string()
}

pub fn find_in_path(cmd: &str) -> Option<PathBuf> {
    if cmd.is_empty() {
        return None;
    }
    let p = Path::new(cmd);
    if cmd.contains('/') {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(cmd);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}
