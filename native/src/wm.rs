use std::collections::HashSet;

use serde_json::{Value, json};

use crate::atspi_client::{AtspiFrameInfo, list_window_frames};
use crate::display::status as display_status;
use crate::wayland::{ToplevelInfo, ToplevelSnapshot, toplevel_ctl};

pub const LABWC_TITLEBAR_HEIGHT: i32 = 26;

const VENDOR_TOKENS: &[&str] = &[
    "org", "com", "net", "io", "gnome", "kde", "xfce", "gtk", "app", "desktop", "snap",
];

pub const SUPPORTED_ACTIONS: &[&str] = &[
    "minimize",
    "unminimize",
    "maximize",
    "unmaximize",
    "restore",
    "fullscreen",
    "unfullscreen",
    "focus",
    "activate",
    "close",
    "minimize_all",
    "minimize-all",
    "toggle_minimize",
    "toggle_maximize",
];

fn split_tokens(s: &str, seps: &[char]) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| seps.contains(&c))
        .filter(|t| t.len() >= 3 && !VENDOR_TOKENS.contains(t))
        .map(ToString::to_string)
        .collect()
}

fn match_meta_for_window(win: &ToplevelInfo, metas: &[Value]) -> Value {
    if metas.is_empty() {
        return json!({});
    }
    let app_id = win.app_id.to_lowercase();
    let title = win.title.to_lowercase();
    let id_tokens: HashSet<String> = split_tokens(&app_id, &['-', '_', '.']).into_iter().collect();
    let title_tokens: HashSet<String> =
        split_tokens(&title, &[' ', '\t', '-', '_', '.', ':']).into_iter().collect();

    let mut best_score = 0i32;
    let mut best_meta = json!({});

    for m in metas.iter().rev() {
        let Some(app_name) = m.get("app").and_then(Value::as_str).map(|s| s.to_lowercase()) else {
            continue;
        };
        if app_name.is_empty() || app_name == "python3" {
            continue;
        }
        let app_tokens = split_tokens(&app_name, &['-', '_', '.']);
        let distinctive = app_tokens.last().map(String::as_str).unwrap_or(&app_name);

        let mut score = 0;
        if app_id == app_name {
            score = 100;
        } else if !app_id.is_empty() && (app_id.contains(&app_name) || app_name.contains(&app_id)) {
            score = 80;
        } else if !id_tokens.is_empty() && app_tokens.iter().any(|t| id_tokens.contains(t)) {
            score = 65;
        } else if distinctive.len() >= 3 && app_id.contains(distinctive) {
            score = 55;
        } else if !title_tokens.is_empty() && app_tokens.iter().any(|t| title_tokens.contains(t)) {
            score = 40;
        }

        if score > best_score {
            best_score = score;
            best_meta = m.clone();
        }
    }
    best_meta
}

fn match_atspi_frame<'a>(
    win: &ToplevelInfo,
    meta_app: &str,
    frames: &'a [AtspiFrameInfo],
) -> Option<&'a AtspiFrameInfo> {
    if frames.is_empty() {
        return None;
    }
    let title = win.title.to_lowercase();
    let app_id = win.app_id.to_lowercase();
    let meta_app_l = meta_app.to_lowercase();

    for fr in frames {
        if !title.is_empty() && fr.title.to_lowercase() == title {
            return Some(fr);
        }
    }
    for fr in frames {
        let ftitle = fr.title.to_lowercase();
        let fapp = fr.app_name.to_lowercase();
        if !title.is_empty() && !ftitle.is_empty() && (title.contains(&ftitle) || ftitle.contains(&title)) {
            return Some(fr);
        }
        if !meta_app_l.is_empty()
            && !fapp.is_empty()
            && (fapp.contains(&meta_app_l) || meta_app_l.contains(&fapp))
        {
            return Some(fr);
        }
        if !app_id.is_empty() && !fapp.is_empty() && (app_id.contains(&fapp) || fapp.contains(&app_id)) {
            return Some(fr);
        }
    }
    None
}

pub fn estimate_window_bbox(
    minimized: bool,
    maximized: bool,
    fullscreen: bool,
    output_size: (i32, i32),
    client_size: Option<[i32; 2]>,
    has_ssd: bool,
) -> [i32; 4] {
    let out_w = if output_size.0 > 0 { output_size.0 } else { 1280 };
    let out_h = if output_size.1 > 0 { output_size.1 } else { 720 };

    if minimized {
        return [0, 0, 0, 0];
    }
    if maximized || fullscreen {
        return [0, 0, out_w, out_h];
    }
    if let Some([cw, ch]) = client_size {
        if cw > 0 && ch > 0 && (cw < out_w || ch < out_h) {
            let ox = ((out_w - cw) / 2).max(0);
            let ssd_offset = if has_ssd { LABWC_TITLEBAR_HEIGHT } else { 0 };
            let oy = ((out_h - ch + ssd_offset) / 2).max(0);
            return [ox, oy, cw, ch];
        }
    }
    [0, 0, out_w, out_h]
}

fn enrich_window(
    raw: &ToplevelInfo,
    metas: &[Value],
    frames: &[AtspiFrameInfo],
    output_size: (i32, i32),
) -> Value {
    let meta = match_meta_for_window(raw, metas);
    let raw_app_id = &raw.app_id;
    let fallback_app = match raw_app_id.split_once('_') {
        Some((a, b)) if a == b && !a.is_empty() => a.to_string(),
        _ => raw_app_id.clone(),
    };
    let app = meta
        .get("app")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| (!fallback_app.is_empty()).then_some(fallback_app))
        .or_else(|| (!raw.title.is_empty()).then(|| raw.title.clone()))
        .unwrap_or_else(|| "app".to_string());

    let frame = match_atspi_frame(raw, &app, frames);
    let client_size = frame.map(|f| f.size);
    let has_ssd = frame.map(|f| f.has_ssd).unwrap_or(false);
    let bbox = estimate_window_bbox(
        raw.minimized,
        raw.maximized,
        raw.fullscreen,
        output_size,
        client_size,
        has_ssd,
    );

    json!({
        "id": raw.id,
        "app_id": raw.app_id,
        "title": raw.title,
        "maximized": raw.maximized,
        "minimized": raw.minimized,
        "activated": raw.activated,
        "fullscreen": raw.fullscreen,
        "parent_id": raw.parent_id,
        "app": app,
        "runtime": meta.get("runtime").cloned().unwrap_or(Value::Null),
        "debug_protocol": meta.get("debug_protocol").cloned().unwrap_or(Value::Null),
        "debug_port": meta.get("debug_port").cloned().unwrap_or(Value::Null),
        "profile_dir": meta.get("profile_dir").cloned().unwrap_or(Value::Null),
        "client_size": client_size,
        "has_ssd": has_ssd,
        "visible": !raw.minimized,
        "bbox": bbox,
        "occluded": false,
    })
}

pub async fn list_windows_async(wayland_socket: Option<&str>, include_atspi: bool) -> Value {
    let st = display_status();
    if st.get("running").and_then(Value::as_bool) != Some(true) {
        return json!({
            "ok": false,
            "running": false,
            "multiwindow_supported": false,
            "error": "Display is not running",
            "windows": [],
        });
    }

    let compositor = st
        .get("compositor")
        .and_then(Value::as_str)
        .unwrap_or("cage")
        .to_string();
    let metas = st
        .get("meta")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let sock = wayland_socket
        .map(ToString::to_string)
        .or_else(|| st.get("socket").and_then(Value::as_str).map(ToString::to_string));

    let res: ToplevelSnapshot = toplevel_ctl("list", "", sock.as_deref());
    if !res.supported || !res.ok {
        let frames = if include_atspi {
            list_window_frames(None).await
        } else {
            Vec::new()
        };
        let multi_frames = frames.len() > 1;
        let fallback_wins: Vec<Value> = frames
            .into_iter()
            .enumerate()
            .map(|(idx, fr)| {
                let activated = fr.states.iter().any(|s| s == "active");
                json!({
                    "id": idx,
                    "app_id": fr.app_name,
                    "title": fr.title,
                    "app": fr.app_name,
                    "maximized": true,
                    "minimized": false,
                    "activated": activated,
                    "fullscreen": false,
                    "visible": true,
                    "occluded": !activated && multi_frames,
                    "bbox": fr.bbox,
                    "client_size": fr.size,
                })
            })
            .collect();
        let active_win = fallback_wins
            .iter()
            .find(|w| w.get("activated").and_then(Value::as_bool) == Some(true))
            .cloned();
        let count = fallback_wins.len();
        return json!({
            "ok": true,
            "running": true,
            "compositor": compositor,
            "multiwindow_supported": false,
            "warning": res.error.unwrap_or_else(|| "Compositor does not support foreign toplevel management".to_string()),
            "output": {"width": 1280, "height": 720},
            "count": count,
            "minimized_count": 0,
            "maximized_count": count,
            "active_window": active_win,
            "windows": fallback_wins,
        });
    }

    let out_w = res
        .outputs
        .first()
        .map(|o| o.width)
        .filter(|&w| w > 0)
        .unwrap_or(1280);
    let out_h = res
        .outputs
        .first()
        .map(|o| o.height)
        .filter(|&h| h > 0)
        .unwrap_or(720);

    let frames = if include_atspi {
        list_window_frames(None).await
    } else {
        Vec::new()
    };

    let mut windows: Vec<Value> = res
        .windows
        .iter()
        .map(|raw| enrich_window(raw, &metas, &frames, (out_w, out_h)))
        .collect();

    if compositor == "amice-desk" {
        if let Some(state) = crate::desk::state(sock.as_deref()) {
            crate::desk::apply_geometry(&mut windows, &state);
        }
    }

    let active_idx = windows
        .iter()
        .position(|w| w.get("activated").and_then(Value::as_bool) == Some(true));
    let active_covers_screen = active_idx
        .map(|idx| {
            let aw = &windows[idx];
            aw.get("maximized").and_then(Value::as_bool).unwrap_or(false)
                || aw.get("fullscreen").and_then(Value::as_bool).unwrap_or(false)
        })
        .unwrap_or(false);

    for w in &mut windows {
        let min = w.get("minimized").and_then(Value::as_bool).unwrap_or(false);
        let act = w.get("activated").and_then(Value::as_bool).unwrap_or(false);
        if let Some(obj) = w.as_object_mut() {
            obj.insert("occluded".to_string(), json!(!min && !act && active_covers_screen));
        }
    }

    let active_win = active_idx.map(|i| windows[i].clone());
    let minimized_count = windows
        .iter()
        .filter(|w| w.get("minimized").and_then(Value::as_bool) == Some(true))
        .count();
    let maximized_count = windows
        .iter()
        .filter(|w| w.get("maximized").and_then(Value::as_bool) == Some(true))
        .count();

    json!({
        "ok": true,
        "running": true,
        "compositor": compositor,
        "multiwindow_supported": true,
        "output": {"width": out_w, "height": out_h},
        "count": windows.len(),
        "minimized_count": minimized_count,
        "maximized_count": maximized_count,
        "active_window": active_win,
        "windows": windows,
    })
}

pub fn list_windows(wayland_socket: Option<&str>, include_atspi: bool) -> Value {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        tokio::task::block_in_place(|| handle.block_on(list_windows_async(wayland_socket, include_atspi)))
    } else {
        let rt = tokio::runtime::Runtime::new().ok();
        match rt {
            Some(r) => r.block_on(list_windows_async(wayland_socket, include_atspi)),
            None => json!({"ok": false, "windows": []}),
        }
    }
}

pub fn find_window(
    query: Option<&str>,
    window_id: Option<i64>,
    app: Option<&str>,
    win_list: &[Value],
) -> Option<Value> {
    if win_list.is_empty() {
        return None;
    }
    if let Some(id) = window_id {
        return win_list
            .iter()
            .find(|w| w.get("id").and_then(Value::as_i64) == Some(id))
            .cloned();
    }
    let needle = query
        .filter(|s| !s.trim().is_empty())
        .or_else(|| app.filter(|s| !s.trim().is_empty()))
        .unwrap_or("")
        .trim()
        .to_lowercase();

    if needle.is_empty() {
        return win_list
            .iter()
            .find(|w| w.get("activated").and_then(Value::as_bool) == Some(true))
            .or_else(|| {
                win_list
                    .iter()
                    .find(|w| w.get("minimized").and_then(Value::as_bool) != Some(true))
            })
            .or_else(|| win_list.first())
            .cloned();
    }

    let mut best_score = 0;
    let mut best_win = None;
    for w in win_list {
        let app_id = w.get("app_id").and_then(Value::as_str).unwrap_or("").to_lowercase();
        let app_name = w.get("app").and_then(Value::as_str).unwrap_or("").to_lowercase();
        let title = w.get("title").and_then(Value::as_str).unwrap_or("").to_lowercase();

        let mut score = 0;
        if needle == app_id || needle == app_name || needle == title {
            score = 100;
        } else if app_name.contains(&needle) || app_id.contains(&needle) {
            score = 80;
        } else if title.contains(&needle) {
            score = 60;
        }
        if score > 0 {
            if w.get("parent_id").and_then(Value::as_i64).unwrap_or(-1) == -1 {
                score += 10;
            }
            if w.get("activated").and_then(Value::as_bool) == Some(true) {
                score += 5;
            }
            if score > best_score {
                best_score = score;
                best_win = Some(w.clone());
            }
        }
    }
    best_win
}

pub async fn window_action_async(
    action: &str,
    window: Option<&str>,
    window_id: Option<i64>,
    app: Option<&str>,
    wayland_socket: Option<&str>,
    include_atspi: bool,
) -> Value {
    let act = action.trim().to_lowercase();
    if !SUPPORTED_ACTIONS.contains(&act.as_str()) {
        return json!({
            "ok": false,
            "error": format!("Unknown window action '{action}'. Valid: {:?}", SUPPORTED_ACTIONS),
        });
    }

    let snap = list_windows_async(wayland_socket, false).await;
    if snap.get("ok").and_then(Value::as_bool) != Some(true) {
        return snap;
    }
    if snap.get("multiwindow_supported").and_then(Value::as_bool) != Some(true) {
        return json!({
            "ok": false,
            "multiwindow_supported": false,
            "compositor": snap.get("compositor"),
            "error": snap.get("warning").and_then(Value::as_str).unwrap_or("Active compositor does not support window minimize/maximize"),
        });
    }

    let sock = wayland_socket
        .map(ToString::to_string)
        .or_else(|| {
            display_status()
                .get("socket")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        });

    if act == "minimize_all" || act == "minimize-all" {
        let res = toplevel_ctl("minimize-all", "", sock.as_deref());
        let updated = list_windows_async(sock.as_deref(), include_atspi).await;
        return json!({
            "ok": res.ok,
            "action": "minimize_all",
            "affected_ids": res.affected_ids.unwrap_or_default(),
            "count": updated.get("count").and_then(Value::as_u64).unwrap_or(0),
            "minimized_count": updated.get("minimized_count").and_then(Value::as_u64).unwrap_or(0),
            "windows": updated.get("windows").cloned().unwrap_or_else(|| json!([])),
        });
    }

    let win_list = snap
        .get("windows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let Some(target) = find_window(window, window_id, app, &win_list) else {
        let desc = window_id
            .map(|id| format!("id={id}"))
            .or_else(|| window.filter(|s| !s.is_empty()).map(ToString::to_string))
            .or_else(|| app.filter(|s| !s.is_empty()).map(ToString::to_string))
            .unwrap_or_else(|| "active window".to_string());
        return json!({
            "ok": false,
            "error": format!("No matching window found for '{desc}'"),
            "windows": win_list,
        });
    };

    let resolved_act = match act.as_str() {
        "toggle_minimize" => {
            if target.get("minimized").and_then(Value::as_bool).unwrap_or(false) {
                "unminimize"
            } else {
                "minimize"
            }
        }
        "toggle_maximize" => {
            if target.get("maximized").and_then(Value::as_bool).unwrap_or(false) {
                "unmaximize"
            } else {
                "maximize"
            }
        }
        other => other,
    };

    let tid = target.get("id").and_then(Value::as_i64).unwrap_or(0);
    let ctl_res = toplevel_ctl(resolved_act, &format!("id:{tid}"), sock.as_deref());
    let updated = list_windows_async(sock.as_deref(), include_atspi).await;
    let updated_list = updated
        .get("windows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let updated_target = find_window(None, Some(tid), None, &updated_list).unwrap_or(target);

    json!({
        "ok": ctl_res.ok,
        "action": resolved_act,
        "target": updated_target,
        "active_window": updated.get("active_window").cloned().unwrap_or(Value::Null),
        "windows": updated_list,
        "error": ctl_res.error,
    })
}
