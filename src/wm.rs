use std::collections::HashSet;

use serde_json::{Value, json};

use crate::display::status as display_status;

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

fn match_meta_for_window(app_id_raw: &str, title_raw: &str, metas: &[Value]) -> Value {
    if metas.is_empty() {
        return json!({});
    }
    let app_id = app_id_raw.to_lowercase();
    let title = title_raw.to_lowercase();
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

fn enrich_desk_window(raw: &Value, metas: &[Value]) -> Value {
    let app_id = raw.get("app_id").and_then(Value::as_str).unwrap_or("");
    let title = raw.get("title").and_then(Value::as_str).unwrap_or("");
    let meta = match_meta_for_window(app_id, title, metas);

    let fallback_app = match app_id.split_once('_') {
        Some((a, b)) if a == b && !a.is_empty() => a.to_string(),
        _ => app_id.to_string(),
    };
    let app = meta
        .get("app")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| (!fallback_app.is_empty()).then_some(fallback_app))
        .or_else(|| (!title.is_empty()).then(|| title.to_string()))
        .unwrap_or_else(|| "app".to_string());

    let minimized = raw.get("minimized").and_then(Value::as_bool).unwrap_or(false);
    let mut obj = raw.as_object().cloned().unwrap_or_default();
    obj.insert("app".to_string(), json!(app));
    obj.insert("visible".to_string(), json!(!minimized));
    obj.insert(
        "runtime".to_string(),
        meta.get("runtime").cloned().unwrap_or(Value::Null),
    );
    obj.insert(
        "debug_protocol".to_string(),
        meta.get("debug_protocol").cloned().unwrap_or(Value::Null),
    );
    obj.insert(
        "debug_port".to_string(),
        meta.get("debug_port").cloned().unwrap_or(Value::Null),
    );
    obj.insert(
        "profile_dir".to_string(),
        meta.get("profile_dir").cloned().unwrap_or(Value::Null),
    );
    Value::Object(obj)
}

pub async fn list_windows_async(wayland_socket: Option<&str>) -> Value {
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

    let metas = st
        .get("meta")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let sock = wayland_socket
        .map(ToString::to_string)
        .or_else(|| st.get("socket").and_then(Value::as_str).map(ToString::to_string));

    let Some(dstate) = crate::client::state(sock.as_deref()) else {
        return json!({
            "ok": false,
            "running": true,
            "compositor": "amice-desk",
            "multiwindow_supported": true,
            "error": "Failed reading amice-desk state",
            "windows": [],
        });
    };

    let out_w = dstate["output"]["width"].as_i64().unwrap_or(1280);
    let out_h = dstate["output"]["height"].as_i64().unwrap_or(720);
    let raw_wins = dstate
        .get("windows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let windows: Vec<Value> = raw_wins
        .iter()
        .map(|raw| enrich_desk_window(raw, &metas))
        .collect();

    let active_win = windows
        .iter()
        .find(|w| w.get("activated").and_then(Value::as_bool) == Some(true))
        .cloned();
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
        "compositor": "amice-desk",
        "multiwindow_supported": true,
        "output": {"width": out_w, "height": out_h},
        "count": windows.len(),
        "minimized_count": minimized_count,
        "maximized_count": maximized_count,
        "active_window": active_win,
        "windows": windows,
    })
}

pub fn list_windows(wayland_socket: Option<&str>) -> Value {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        tokio::task::block_in_place(|| handle.block_on(list_windows_async(wayland_socket)))
    } else {
        match tokio::runtime::Runtime::new() {
            Ok(r) => r.block_on(list_windows_async(wayland_socket)),
            Err(_) => json!({"ok": false, "windows": []}),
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
) -> Value {
    let act = action.trim().to_lowercase();
    if !SUPPORTED_ACTIONS.contains(&act.as_str()) {
        return json!({
            "ok": false,
            "error": format!("Unknown window action '{action}'. Valid: {:?}", SUPPORTED_ACTIONS),
        });
    }

    let snap = list_windows_async(wayland_socket).await;
    if snap.get("ok").and_then(Value::as_bool) != Some(true) {
        return snap;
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
        let ctl_res = crate::client::ctl_window("minimize_all", None, None, sock.as_deref());
        let updated = list_windows_async(sock.as_deref()).await;
        return match ctl_res {
            Ok(v) => json!({
                "ok": true,
                "action": "minimize_all",
                "affected_ids": v.get("affected_ids").cloned().unwrap_or_else(|| json!([])),
                "count": updated.get("count").and_then(Value::as_u64).unwrap_or(0),
                "minimized_count": updated.get("minimized_count").and_then(Value::as_u64).unwrap_or(0),
                "windows": updated.get("windows").cloned().unwrap_or_else(|| json!([])),
            }),
            Err(e) => json!({"ok": false, "action": "minimize_all", "error": e}),
        };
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
    let ctl_res = crate::client::ctl_window(resolved_act, Some(tid), None, sock.as_deref());
    let updated = list_windows_async(sock.as_deref()).await;
    let updated_list = updated
        .get("windows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let updated_target = find_window(None, Some(tid), None, &updated_list).unwrap_or(target);

    json!({
        "ok": ctl_res.is_ok(),
        "action": resolved_act,
        "target": updated_target,
        "active_window": updated.get("active_window").cloned().unwrap_or(Value::Null),
        "windows": updated_list,
        "error": ctl_res.err(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enrich_desk_window_preserves_compositor_geometry_and_adds_meta() {
        let raw = json!({
            "id": 3,
            "app_id": "gnome-calculator",
            "title": "Calculator",
            "bbox": [100, 120, 360, 480],
            "frame_bbox": [99, 92, 362, 509],
            "has_ssd": true,
            "z_order": 0,
            "activated": true,
            "minimized": false,
            "maximized": false,
            "fullscreen": false,
            "occluded": false,
            "controls": []
        });
        let metas = vec![json!({"app": "gnome-calculator", "runtime": "gtk", "debug_port": null})];
        let enriched = enrich_desk_window(&raw, &metas);
        assert_eq!(enriched["app"], json!("gnome-calculator"));
        assert_eq!(enriched["runtime"], json!("gtk"));
        assert_eq!(enriched["visible"], json!(true));
        assert_eq!(enriched["has_ssd"], json!(true));
        assert_eq!(enriched["bbox"], json!([100, 120, 360, 480]));
    }
}
