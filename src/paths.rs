use std::os::unix::fs::PermissionsExt;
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
                    if root.join("assets").is_dir() {
                        return root.to_path_buf();
                    }
                }
            }
            // target/release/amice -> project root
            if let Some(root) = parent.parent().and_then(|target| target.parent()) {
                if root.join("assets").is_dir() {
                    return root.to_path_buf();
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

pub fn cursors_dir() -> PathBuf {
    storage_dir().join("cursors")
}

/// The `amice` program to start helpers with. The installed copy is preferred, as
/// `current_exe` stops being runnable once the file is replaced during an upgrade.
pub fn amice_binary() -> PathBuf {
    let installed = project_root().join("bin").join("amice");
    if installed.is_file() {
        return installed;
    }
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("amice"))
}

/// Return the Xcursor theme directory exported to launched apps (`XCURSOR_THEME=amice`),
/// or None when disabled (`AMICE_CURSOR=off`).
pub fn ensure_cursor_theme() -> Option<PathBuf> {
    let disabled = std::env::var("AMICE_CURSOR")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0" | "false" | "default"))
        .unwrap_or(false);
    if disabled {
        return None;
    }
    let built = cursors_dir().join("amice").join("cursors").join("left_ptr");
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
    let runnable = |p: &Path| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if cmd.contains('/') {
        let p = Path::new(cmd);
        return runnable(p).then(|| p.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var).map(|dir| dir.join(cmd)).find(|cand| runnable(cand))
}

/// Resolve a model-supplied screenshot path to a safe PNG destination.
///
/// Empty input gives `<logs>/screenshot.png`. Relative paths land under the logs dir. Absolute paths must sit
/// under the logs dir or the system temp dir. `..` components, non-`.png` names, and symlink targets are
/// rejected, so a tool call cannot overwrite arbitrary files such as `~/.bashrc`.
pub fn resolve_screenshot_path(raw: &str) -> Result<PathBuf, String> {
    resolve_screenshot_path_in(raw, &logs_dir(), &std::env::temp_dir())
}

fn resolve_screenshot_path_in(raw: &str, logs: &Path, tmp: &Path) -> Result<PathBuf, String> {
    use std::path::Component;
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(logs.join("screenshot.png"));
    }
    let p = Path::new(raw);
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("output_path must not contain '..'".into());
    }
    let full = if p.is_absolute() { p.to_path_buf() } else { logs.join(p) };
    if !full.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
        return Err("output_path must end in .png".into());
    }
    // Compare against the real (symlink-resolved) location of the deepest existing ancestor.
    let mut ancestor = full.parent().unwrap_or(&full).to_path_buf();
    while !ancestor.exists() {
        match ancestor.parent() {
            Some(up) => ancestor = up.to_path_buf(),
            None => break,
        }
    }
    let real = ancestor.canonicalize().map_err(|e| format!("output_path invalid: {e}"))?;
    let allowed = [logs, tmp].iter().any(|root| {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        real.starts_with(&root)
    });
    if !allowed {
        return Err(format!(
            "output_path must be under {} or {}",
            logs.display(),
            tmp.display()
        ));
    }
    // Return the verified real parent plus the not-yet-existing remainder, so the later write
    // goes through the path that was checked and not through a symlinked alias of it.
    let rest = full.strip_prefix(&ancestor).map_err(|_| "output_path invalid".to_string())?;
    let resolved = real.join(rest);
    if std::fs::symlink_metadata(&resolved).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("output_path must not be a symlink".into());
    }
    Ok(resolved)
}

#[cfg(test)]
mod screenshot_path_tests {
    use super::*;

    fn dirs() -> (PathBuf, PathBuf) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::temp_dir().join(format!(
            "amice-shot-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let (logs, tmp) = (base.join("logs"), base.join("tmp"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&tmp).unwrap();
        (logs.canonicalize().unwrap(), tmp.canonicalize().unwrap())
    }

    #[test]
    fn empty_defaults_into_logs() {
        let (l, t) = dirs();
        assert_eq!(resolve_screenshot_path_in("", &l, &t).unwrap(), l.join("screenshot.png"));
    }

    #[test]
    fn relative_stays_under_logs_and_traversal_is_rejected() {
        let (l, t) = dirs();
        assert_eq!(resolve_screenshot_path_in("a/b.png", &l, &t).unwrap(), l.join("a/b.png"));
        assert!(resolve_screenshot_path_in("../x.png", &l, &t).is_err());
    }

    #[test]
    fn rejects_outside_dirs_and_non_png() {
        let (l, t) = dirs();
        assert!(resolve_screenshot_path_in("/etc/passwd.png", &l, &t).is_err());
        assert!(resolve_screenshot_path_in("/home/u/.bashrc", &l, &t).is_err());
        assert!(resolve_screenshot_path_in(&t.join("x.txt").to_string_lossy(), &l, &t).is_err());
        assert!(resolve_screenshot_path_in(&t.join("ok.png").to_string_lossy(), &l, &t).is_ok());
    }

    #[test]
    fn rejects_symlink_target() {
        let (l, t) = dirs();
        let link = l.join("link.png");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink("/etc/hostname", &link).unwrap();
        assert!(resolve_screenshot_path_in("link.png", &l, &t).is_err());
    }

    #[test]
    fn rejects_symlinked_parent_dir_that_escapes() {
        let (l, t) = dirs();
        let outside = l.parent().unwrap().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, t.join("evil")).unwrap();
        // existing target dir behind the link
        assert!(resolve_screenshot_path_in(&t.join("evil/x.png").to_string_lossy(), &l, &t).is_err());
        // not-yet-existing subdirs behind the link
        assert!(resolve_screenshot_path_in(&t.join("evil/new/sub/x.png").to_string_lossy(), &l, &t).is_err());
        // same via a relative path inside logs
        std::os::unix::fs::symlink(&outside, l.join("evil2")).unwrap();
        assert!(resolve_screenshot_path_in("evil2/x.png", &l, &t).is_err());
    }

    #[test]
    fn allows_symlinked_parent_that_stays_inside_and_returns_real_path() {
        let (l, t) = dirs();
        std::fs::create_dir_all(l.join("real")).unwrap();
        std::os::unix::fs::symlink(l.join("real"), l.join("alias")).unwrap();
        let got = resolve_screenshot_path_in("alias/new/x.png", &l, &t).unwrap();
        assert_eq!(got, l.join("real/new/x.png"));
    }
}
