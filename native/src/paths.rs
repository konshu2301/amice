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
