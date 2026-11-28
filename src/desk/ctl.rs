//! Lightweight non-blocking JSON-over-Unix-socket control plane for `amice-desk`.
//! Listens on `$XDG_RUNTIME_DIR/amice/ctl-<socket>.sock` and executes direct
//! compositor actions (`state`, `move`, `click`, `scroll`, `text`, `key`, `window`,
//! `shell`, `launch`, `screenshot`) using `crate::desk::json` and `DeskState` directly.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use smithay::backend::input::{AxisSource, ButtonState, KeyState};
use smithay::utils::Point;

use crate::desk::apps::{
    launch_app, load_installed_applications, push_apps_json, search_apps, CATEGORIES,
};
use crate::desk::json::{self, JsonVal};
use crate::desk::state::DeskState;

pub struct PendingScreenshot {
    pub stream: UnixStream,
    pub path: PathBuf,
    pub include_cursor: bool,
    pub raw_rgb: bool,
}

pub struct CtlServer {
    listener: UnixListener,
    sock_path: PathBuf,
    start_time: Instant,
    pub pending_screenshots: Vec<PendingScreenshot>,
}

impl CtlServer {
    pub fn bind(socket_name: &str) -> Option<Self> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("amice");
        let _ = fs::create_dir_all(&dir);
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        let sock_path = dir.join(format!("ctl-{socket_name}.sock"));
        let _ = fs::remove_file(&sock_path);
        let listener = match UnixListener::bind(&sock_path) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("amice-desk: could not bind ctl socket {}: {e}", sock_path.display());
                return None;
            }
        };
        let _ = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600));
        if listener.set_nonblocking(true).is_err() {
            return None;
        }
        Some(Self {
            listener,
            sock_path,
            start_time: Instant::now(),
            pending_screenshots: Vec::new(),
        })
    }

    pub fn raw_fd(&self) -> RawFd {
        self.listener.as_raw_fd()
    }

    fn now_msec(&self) -> u32 {
        self.start_time.elapsed().as_millis() as u32
    }

    pub fn poll(&mut self, state: &mut DeskState, last_draw: &mut Instant) {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    self.handle_connection(stream, state, last_draw);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    }

    fn handle_connection(
        &mut self,
        stream: UnixStream,
        state: &mut DeskState,
        last_draw: &mut Instant,
    ) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
        let Ok(reader_stream) = stream.try_clone() else {
            return;
        };
        let mut reader = BufReader::new(reader_stream);
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let trimmed = line.trim();
        let Some(val) = json::parse(trimmed) else {
            send_err(stream, "invalid JSON");
            return;
        };
        let op = val.get_str("op");
        match op.as_str() {
            "state" => {
                state.sync_external_state();
                state.publish_state();
                let mut reply = state.build_state_json();
                reply.push('\n');
                let mut s = stream;
                let _ = s.write_all(reply.as_bytes());
                let _ = s.flush();
            }
            "screenshot" => {
                let raw_path = val.get_str("path");
                let path = if raw_path.is_empty() {
                    std::env::var_os("XDG_RUNTIME_DIR")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| PathBuf::from("/tmp"))
                        .join("amice")
                        .join(format!("shot-{}.png", state.socket_name))
                } else {
                    PathBuf::from(raw_path)
                };
                let include_cursor = val
                    .get("cursor")
                    .and_then(JsonVal::as_bool)
                    .unwrap_or(true);
                let raw_rgb = val.get_str("format").eq_ignore_ascii_case("rgb");
                state.needs_redraw = true;
                self.pending_screenshots.push(PendingScreenshot {
                    stream,
                    path,
                    include_cursor: if raw_rgb { false } else { include_cursor },
                    raw_rgb,
                });
            }
            _ => {
                let reply = self.dispatch_action(&op, &val, state, last_draw);
                let mut s = stream;
                let _ = s.write_all(reply.as_bytes());
                let _ = s.write_all(b"\n");
                let _ = s.flush();
            }
        }
    }

    fn dispatch_action(
        &self,
        op: &str,
        val: &JsonVal,
        state: &mut DeskState,
        last_draw: &mut Instant,
    ) -> String {
        let mut now = self.now_msec();
        if matches!(
            op,
            "move" | "click" | "scroll" | "text" | "key" | "window" | "shell" | "launch"
        ) {
            state.engage_agent_control();
        }
        match op {
            "move" => {
                let x = val.get("x").and_then(JsonVal::as_f64).unwrap_or(state.pointer_loc.x);
                let y = val.get("y").and_then(JsonVal::as_f64).unwrap_or(state.pointer_loc.y);
                state.handle_pointer_motion_abs(Point::from((x, y)), now);
                *last_draw = Instant::now();
                format!("{{\"ok\":true,\"pointer\":[{:.0},{:.0}]}}", x, y)
            }
            "click" => {
                if let (Some(x), Some(y)) = (
                    val.get("x").and_then(JsonVal::as_f64),
                    val.get("y").and_then(JsonVal::as_f64),
                ) {
                    state.handle_pointer_motion_abs(Point::from((x, y)), now);
                    now = now.wrapping_add(1);
                }
                let btn = match val.get_str("button").as_str() {
                    "right" => 0x111,
                    "middle" => 0x112,
                    _ => 0x110,
                };
                let count = val.get("count").and_then(JsonVal::as_i64).unwrap_or(1).clamp(1, 3);
                for _ in 0..count {
                    state.handle_pointer_button(btn, ButtonState::Pressed, now);
                    now = now.wrapping_add(5);
                    state.handle_pointer_button(btn, ButtonState::Released, now);
                    now = now.wrapping_add(5);
                }
                state.sync_external_state();
                state.publish_state();
                *last_draw = Instant::now();
                format!(
                    "{{\"ok\":true,\"clicked\":[{:.0},{:.0}]}}",
                    state.pointer_loc.x, state.pointer_loc.y
                )
            }
            "scroll" => {
                let dx = val.get("dx").and_then(JsonVal::as_f64).unwrap_or(0.0);
                let dy = val.get("dy").and_then(JsonVal::as_f64).unwrap_or(0.0);
                let disc_x = dx.round() as i32;
                let disc_y = dy.round() as i32;
                state.handle_pointer_axis(
                    dx * 15.0,
                    dy * 15.0,
                    disc_x,
                    disc_y,
                    Some(AxisSource::Wheel),
                    now,
                );
                state.sync_external_state();
                state.publish_state();
                *last_draw = Instant::now();
                "{\"ok\":true}".to_string()
            }
            "text" => {
                let text = val.get_str("text");
                state.ptr_hud.show_text(&text);
                let mut non_ascii: Vec<char> = Vec::new();
                for ch in text.chars() {
                    if let Some((evdev, shift)) = ascii_to_evdev(ch) {
                        if !non_ascii.is_empty() {
                            now = state.inject_unicode_chars(&non_ascii, now);
                            non_ascii.clear();
                        }
                        if shift {
                            state.handle_physical_key((42u32 + 8).into(), KeyState::Pressed, now);
                        }
                        state.handle_physical_key((evdev + 8).into(), KeyState::Pressed, now);
                        now = now.wrapping_add(2);
                        state.handle_physical_key((evdev + 8).into(), KeyState::Released, now);
                        if shift {
                            state.handle_physical_key((42u32 + 8).into(), KeyState::Released, now);
                        }
                        now = now.wrapping_add(2);
                    } else if !ch.is_control() {
                        non_ascii.push(ch);
                    }
                }
                if !non_ascii.is_empty() {
                    let _ = state.inject_unicode_chars(&non_ascii, now);
                }
                state.sync_external_state();
                state.publish_state();
                *last_draw = Instant::now();
                let mut out = String::from("{\"ok\":true,\"typed\":");
                json::push_quoted(&mut out, &text);
                out.push('}');
                out
            }
            "key" => {
                let combo = val.get_str("combo");
                if !send_key_combo(state, &combo, now) {
                    return err_json("unknown key combo");
                }
                state.ptr_hud.show_combo(&combo);
                state.sync_external_state();
                state.publish_state();
                *last_draw = Instant::now();
                let mut out = String::from("{\"ok\":true,\"combo\":");
                json::push_quoted(&mut out, &combo);
                out.push('}');
                out
            }
            "window" => {
                let action = val.get_str("action");
                if action == "minimize_all" {
                    let ids = state.minimize_all_windows();
                    state.sync_external_state();
                    state.publish_state();
                    *last_draw = Instant::now();
                    let ids_json: Vec<String> = ids.iter().map(ToString::to_string).collect();
                    return format!(
                        "{{\"ok\":true,\"action\":\"minimize_all\",\"affected_ids\":[{}]}}",
                        ids_json.join(",")
                    );
                }
                let wid = val
                    .get("id")
                    .and_then(JsonVal::as_i64)
                    .map(|n| n as u64)
                    .or_else(|| {
                        let app_q = val.get_str("app").to_lowercase();
                        if app_q.is_empty() {
                            state.active_win_id
                        } else {
                            state.windows.iter().find_map(|mw| {
                                let (title, app_id) = DeskState::window_meta(mw);
                                (title.to_lowercase().contains(&app_q)
                                    || app_id.to_lowercase().contains(&app_q))
                                .then_some(mw.id)
                            })
                        }
                    });
                let Some(id) = wid else {
                    return err_json("window not found");
                };
                match action.as_str() {
                    "focus" | "activate" => state.focus_window(id),
                    "minimize" => state.set_window_minimized(id, true),
                    "unminimize" => state.set_window_minimized(id, false),
                    "restore" => {
                        state.set_window_minimized(id, false);
                        state.set_window_maximized(id, false);
                        state.set_window_fullscreen(id, false);
                    }
                    "maximize" => state.set_window_maximized(id, true),
                    "unmaximize" => state.set_window_maximized(id, false),
                    "fullscreen" => state.set_window_fullscreen(id, true),
                    "unfullscreen" => state.set_window_fullscreen(id, false),
                    "close" => state.close_window(id),
                    _ => return err_json("unknown window action"),
                }
                state.sync_external_state();
                state.publish_state();
                *last_draw = Instant::now();
                format!("{{\"ok\":true,\"window_id\":{id},\"action\":\"{action}\"}}")
            }
            "shell" => {
                match val.get_str("action").as_str() {
                    "toggle_grid" => state.ui.toggle_grid(),
                    "show_grid" if !state.ui.grid_visible => state.ui.toggle_grid(),
                    "hide_grid" if state.ui.grid_visible => state.ui.toggle_grid(),
                    "show_grid" | "hide_grid" => {}
                    "search" => {
                        if !state.ui.grid_visible {
                            state.ui.toggle_grid();
                        }
                        state.ui.search_text = val.get_str("query");
                        state.ui.search_focused = true;
                        state.ui.scroll_y = 0.0;
                        state.ui.mark_grid_dirty();
                    }
                    "category" => {
                        let cat = val.get_str("category").to_lowercase();
                        if let Some(idx) = CATEGORIES.iter().position(|(lbl, _)| lbl.eq_ignore_ascii_case(&cat)) {
                            state.ui.selected_category = idx;
                            state.ui.scroll_y = 0.0;
                            state.ui.mark_grid_dirty();
                        } else {
                            return err_json("unknown category");
                        }
                    }
                    _ => return err_json("unknown shell action"),
                }
                state.needs_redraw = true;
                state.sync_external_state();
                state.publish_state();
                *last_draw = Instant::now();
                "{\"ok\":true}".to_string()
            }
            "launch" => {
                let target = {
                    let c = val.get_str("command");
                    if !c.is_empty() { c } else { val.get_str("app") }
                };
                if target.trim().is_empty() {
                    return err_json("missing command or app");
                }
                if let Some(app) = search_apps(&state.all_apps, &target, "", 1).into_iter().next() {
                    launch_app(&app.args, &state.socket_name);
                    let mut out = String::from("{\"ok\":true,\"launched\":");
                    json::push_quoted(&mut out, &app.name);
                    out.push('}');
                    out
                } else {
                    let parts: Vec<String> = target.split_whitespace().map(ToString::to_string).collect();
                    launch_app(&parts, &state.socket_name);
                    "{\"ok\":true}".to_string()
                }
            }
            "agent" => {
                let action = val.get_str("action");
                match action.as_str() {
                    "take" => state.set_agent_control(true),
                    "release" => state.set_agent_control(false),
                    "auto" => state.engage_agent_control(),
                    "status" | "" => {
                        if let Some(active) = val.get("active").and_then(JsonVal::as_bool) {
                            state.set_agent_control(active);
                        }
                    }
                    _ => return err_json("unknown agent action"),
                }
                let active = state.is_agent_controlled();
                *last_draw = Instant::now();
                format!(
                    "{{\"ok\":true,\"agent_control\":{},\"explicit_hold\":{},\"mode\":\"{}\"}}",
                    active,
                    state.agent_control.explicit_hold,
                    state.agent_control.mode_str()
                )
            }
            "apps" => {
                let query = val.get_str("query");
                let category = val.get_str("category");
                let limit = val
                    .get("limit")
                    .and_then(JsonVal::as_i64)
                    .unwrap_or(50)
                    .clamp(1, 500) as usize;
                let refresh = val
                    .get("refresh")
                    .and_then(JsonVal::as_bool)
                    .unwrap_or(false);
                if refresh {
                    state.all_apps = load_installed_applications();
                    state.ui.mark_grid_dirty();
                }
                let matches = search_apps(&state.all_apps, &query, &category, limit);
                let mut out = String::with_capacity(4096);
                push_apps_json(&mut out, &matches, state.all_apps.len(), &query, &category);
                out
            }
            _ => err_json("unknown op"),
        }
    }
}

impl Drop for CtlServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.sock_path);
    }
}

#[inline]
fn unpremul(c: u8, a: u8) -> u8 {
    if a == 255 || a == 0 {
        c
    } else {
        ((c as u16 * 255) / a as u16).min(255) as u8
    }
}

pub fn write_screenshot_reply(
    pending: PendingScreenshot,
    width: i32,
    height: i32,
    rgba: &[u8],
) {
    let mut stream = pending.stream;
    if let Some(parent) = pending.path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let write_res = (|| -> Result<usize, String> {
        if pending.raw_rgb {
            use std::io::BufWriter;
            let file = File::create(&pending.path).map_err(|e| e.to_string())?;
            let mut w = BufWriter::new(file);
            w.write_all(&(width as u32).to_le_bytes()).map_err(|e| e.to_string())?;
            w.write_all(&(height as u32).to_le_bytes()).map_err(|e| e.to_string())?;
            let mut rgb = Vec::with_capacity((rgba.len() / 4) * 3);
            for &px in rgba.as_chunks::<4>().0 {
                let a = px[3];
                rgb.push(unpremul(px[0], a));
                rgb.push(unpremul(px[1], a));
                rgb.push(unpremul(px[2], a));
            }
            w.write_all(&rgb).map_err(|e| e.to_string())?;
            w.flush().map_err(|e| e.to_string())?;
            return Ok(8 + rgb.len());
        }
        let mut unpremul_rgba = Vec::with_capacity(rgba.len());
        for &px in rgba.as_chunks::<4>().0 {
            let a = px[3];
            unpremul_rgba.push(unpremul(px[0], a));
            unpremul_rgba.push(unpremul(px[1], a));
            unpremul_rgba.push(unpremul(px[2], a));
            unpremul_rgba.push(a);
        }
        let file = File::create(&pending.path).map_err(|e| e.to_string())?;
        let mut enc = png::Encoder::new(file, width as u32, height as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(&unpremul_rgba).map_err(|e| e.to_string())?;
        drop(writer);
        let sz = fs::metadata(&pending.path).map(|m| m.len() as usize).unwrap_or(0);
        Ok(sz)
    })();

    let msg = match write_res {
        Ok(sz) => {
            let mut s = format!("{{\"ok\":true,\"width\":{width},\"height\":{height},\"bytes\":{sz},\"path\":");
            json::push_quoted(&mut s, &pending.path.to_string_lossy());
            s.push_str("}\n");
            s
        }
        Err(e) => {
            let mut s = String::from("{\"ok\":false,\"error\":");
            json::push_quoted(&mut s, &e);
            s.push_str("}\n");
            s
        }
    };
    let _ = stream.write_all(msg.as_bytes());
    let _ = stream.flush();
}

fn err_json(msg: &str) -> String {
    let mut s = String::from("{\"ok\":false,\"error\":");
    json::push_quoted(&mut s, msg);
    s.push('}');
    s
}

fn send_err(mut stream: UnixStream, msg: &str) {
    let mut line = err_json(msg);
    line.push('\n');
    let _ = stream.write_all(line.as_bytes());
    let _ = stream.flush();
}

fn send_key_combo(state: &mut DeskState, combo: &str, mut now: u32) -> bool {
    let parts: Vec<String> = combo
        .split('+')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return false;
    }
    let mut mods: Vec<u32> = Vec::new();
    for m in &parts[..parts.len() - 1] {
        let code = match m.as_str() {
            "ctrl" | "control" => 29,
            "shift" => 42,
            "alt" => 56,
            "super" | "meta" | "logo" => 125,
            _ => return false,
        };
        mods.push(code);
    }
    let Some(main_key) = key_name_to_evdev(&parts[parts.len() - 1]) else {
        return false;
    };
    for &m in &mods {
        state.handle_physical_key((m + 8).into(), KeyState::Pressed, now);
    }
    now = now.wrapping_add(2);
    state.handle_physical_key((main_key + 8).into(), KeyState::Pressed, now);
    now = now.wrapping_add(5);
    state.handle_physical_key((main_key + 8).into(), KeyState::Released, now);
    now = now.wrapping_add(2);
    for &m in mods.iter().rev() {
        state.handle_physical_key((m + 8).into(), KeyState::Released, now);
    }
    true
}

pub fn key_name_to_evdev(name: &str) -> Option<u32> {
    let code = match name.to_ascii_lowercase().as_str() {
        "escape" | "esc" => 1,
        "backspace" => 14,
        "tab" => 15,
        "return" | "enter" | "kp_enter" => 28,
        "space" => 57,
        "capslock" => 58,
        "f1" => 59,
        "f2" => 60,
        "f3" => 61,
        "f4" => 62,
        "f5" => 63,
        "f6" => 64,
        "f7" => 65,
        "f8" => 66,
        "f9" => 67,
        "f10" => 68,
        "f11" => 87,
        "f12" => 88,
        "home" => 102,
        "up" => 103,
        "page_up" | "pageup" | "prior" => 104,
        "left" => 105,
        "right" => 106,
        "end" => 107,
        "down" => 108,
        "page_down" | "pagedown" | "next" => 109,
        "insert" => 110,
        "delete" | "del" => 111,
        "print" | "sysrq" => 99,
        "pause" | "break" => 119,
        "menu" => 139,
        "super_l" | "super" => 125,
        "super_r" => 126,
        "minus" => 12,
        "equal" => 13,
        "plus" | "kp_add" => 78,
        "grave" => 41,
        "bracketleft" => 26,
        "bracketright" => 27,
        "semicolon" => 39,
        "apostrophe" => 40,
        "backslash" => 43,
        "comma" => 51,
        "period" => 52,
        "slash" => 53,
        other if other.chars().count() == 1 => {
            return ascii_to_evdev(other.chars().next()?).map(|(c, _)| c);
        }
        _ => return None,
    };
    Some(code)
}

pub fn ascii_to_evdev(ch: char) -> Option<(u32, bool)> {
    let pair = match ch {
        'a'..='z' => (letter_evdev(ch), false),
        'A'..='Z' => (letter_evdev(ch.to_ascii_lowercase()), true),
        '1' => (2, false), '!' => (2, true),
        '2' => (3, false), '@' => (3, true),
        '3' => (4, false), '#' => (4, true),
        '4' => (5, false), '$' => (5, true),
        '5' => (6, false), '%' => (6, true),
        '6' => (7, false), '^' => (7, true),
        '7' => (8, false), '&' => (8, true),
        '8' => (9, false), '*' => (9, true),
        '9' => (10, false), '(' => (10, true),
        '0' => (11, false), ')' => (11, true),
        '-' => (12, false), '_' => (12, true),
        '=' => (13, false), '+' => (13, true),
        '\t' => (15, false),
        '[' => (26, false), '{' => (26, true),
        ']' => (27, false), '}' => (27, true),
        '\n' => (28, false),
        ';' => (39, false), ':' => (39, true),
        '\'' => (40, false), '"' => (40, true),
        '`' => (41, false), '~' => (41, true),
        '\\' => (43, false), '|' => (43, true),
        ',' => (51, false), '<' => (51, true),
        '.' => (52, false), '>' => (52, true),
        '/' => (53, false), '?' => (53, true),
        ' ' => (57, false),
        _ => return None,
    };
    Some(pair)
}

fn letter_evdev(c: char) -> u32 {
    match c {
        'q' => 16, 'w' => 17, 'e' => 18, 'r' => 19, 't' => 20, 'y' => 21, 'u' => 22, 'i' => 23,
        'o' => 24, 'p' => 25, 'a' => 30, 's' => 31, 'd' => 32, 'f' => 33, 'g' => 34, 'h' => 35,
        'j' => 36, 'k' => 37, 'l' => 38, 'z' => 44, 'x' => 45, 'c' => 46, 'v' => 47, 'b' => 48,
        'n' => 49, 'm' => 50,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_ascii_and_named_keys_to_evdev() {
        assert_eq!(ascii_to_evdev('a'), Some((30, false)));
        assert_eq!(ascii_to_evdev('A'), Some((30, true)));
        assert_eq!(ascii_to_evdev('*'), Some((9, true)));
        assert_eq!(key_name_to_evdev("Return"), Some(28));
        assert_eq!(key_name_to_evdev("F4"), Some(62));
    }
}
