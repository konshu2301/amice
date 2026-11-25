//! Keystroke HUD feed.
//!
//! Every keystroke the agent sends (typed text, single keys, shortcuts) is also
//! appended, as one JSON line, to a small private file on tmpfs. The desktop
//! shell (`window/hud.py`) tails it and draws the keystrokes on an amice card
//! under the cursor tile.
//!
//! The feed is best-effort: a failure here never affects keyboard input.
//! Set `AMICE_KEY_HUD=off` to stop writing it (and to disable the card).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

use serde_json::{Value, json};

/// Start over once the log grows past this; the shell notices the new file.
const MAX_LOG_BYTES: u64 = 128 * 1024;
/// Longest text recorded for one `type` action.
const MAX_TEXT_CHARS: usize = 2000;

pub fn enabled() -> bool {
    !std::env::var("AMICE_KEY_HUD")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
        .unwrap_or(false)
}

/// Forget earlier events (called when a fresh display starts).
pub fn reset() {
    let _ = fs::remove_file(crate::paths::hud_file());
}

/// Record text the agent is about to type.
pub fn emit_text(text: &str) {
    let text: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .take(MAX_TEXT_CHARS)
        .collect();
    if text.is_empty() {
        return;
    }
    emit(json!({ "kind": "text", "text": text }));
}

/// Record a key or shortcut such as `ctrl+shift+t` or `enter`.
pub fn emit_combo(combo: &str) {
    let keys: Vec<String> = combo
        .split('+')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(key_label)
        .collect();
    if keys.is_empty() {
        return;
    }
    emit(json!({ "kind": "keys", "keys": keys }));
}

/// Human-readable label for the key cap drawn on the card.
fn key_label(raw: &str) -> String {
    match raw.to_lowercase().as_str() {
        "ctrl" | "control" => "Ctrl".to_string(),
        "shift" => "Shift".to_string(),
        "alt" | "mod1" => "Alt".to_string(),
        "super" | "logo" | "win" | "mod4" => "Super".to_string(),
        "enter" | "return" => "\u{21B5}".to_string(),
        "esc" | "escape" => "Esc".to_string(),
        "backspace" => "\u{232B}".to_string(),
        "delete" | "del" => "\u{2326}".to_string(),
        "tab" => "\u{21E5}".to_string(),
        "space" => "Space".to_string(),
        "up" => "\u{2191}".to_string(),
        "down" => "\u{2193}".to_string(),
        "left" => "\u{2190}".to_string(),
        "right" => "\u{2192}".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "page_up" | "pageup" | "prior" => "PgUp".to_string(),
        "page_down" | "pagedown" | "next" => "PgDn".to_string(),
        lower => {
            let is_fkey = lower.len() > 1
                && lower.starts_with('f')
                && lower[1..].chars().all(|c| c.is_ascii_digit());
            if is_fkey || raw.chars().count() == 1 {
                raw.to_uppercase()
            } else {
                let mut chars = raw.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    None => String::new(),
                }
            }
        }
    }
}

fn emit(event: Value) {
    if !enabled() {
        return;
    }
    let path = crate::paths::hud_file();
    if let Some(dir) = path.parent() {
        let _ = fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
    }
    if fs::metadata(&path).map(|m| m.len() > MAX_LOG_BYTES).unwrap_or(false) {
        let _ = fs::remove_file(&path);
    }
    let mut line = event.to_string();
    line.push('\n');
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).mode(0o600).open(&path) {
        let _ = file.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::key_label;

    #[test]
    fn labels_modifiers_and_named_keys() {
        assert_eq!(key_label("ctrl"), "Ctrl");
        assert_eq!(key_label("Control"), "Ctrl");
        assert_eq!(key_label("win"), "Super");
        assert_eq!(key_label("Return"), "\u{21B5}");
        assert_eq!(key_label("pagedown"), "PgDn");
    }

    #[test]
    fn labels_letters_function_keys_and_unknown_names() {
        assert_eq!(key_label("l"), "L");
        assert_eq!(key_label("f5"), "F5");
        assert_eq!(key_label("F12"), "F12");
        assert_eq!(key_label("menu"), "Menu");
    }
}
