//! Reads the structured state published by `amice-desk` (`desk-<socket>.json`),
//! executes direct control actions over `ctl-<socket>.sock` (pointer, keyboard,
//! window management, screenshots, app catalog, and agent-control lock), and
//! surfaces shell / SSD UI elements.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::colors::RgbFrame;
use crate::display::status;
use crate::paths::runtime_dir;

/// Resolve the active `amice-desk` socket name, or explain why control/state is unavailable.
fn active_desk_socket(socket: Option<&str>) -> Result<String, Value> {
    let st = status();
    if st.get("running").and_then(Value::as_bool) != Some(true) {
        return Err(json!({"ok": false, "error": "Display is not running"}));
    }
    if st.get("compositor").and_then(Value::as_str) != Some("amice-desk") {
        return Err(json!({"ok": false, "error": "Active compositor is not amice-desk"}));
    }
    socket
        .or_else(|| st.get("socket").and_then(Value::as_str))
        .map(ToString::to_string)
        .ok_or_else(|| json!({"ok": false, "error": "Missing active display socket"}))
}

fn ctl_send(socket: Option<&str>, req: &Value, read_timeout_ms: u64) -> Result<Value, String> {
    let sock = active_desk_socket(socket).map_err(|v| {
        v.get("error")
            .and_then(Value::as_str)
            .unwrap_or("amice-desk unavailable")
            .to_string()
    })?;
    let ctl_path = runtime_dir().join("amice").join(format!("ctl-{sock}.sock"));
    let mut stream = UnixStream::connect(&ctl_path)
        .map_err(|_| format!("Failed connecting to {}", ctl_path.display()))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(read_timeout_ms)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
    let body = req.to_string();
    stream
        .write_all(body.as_bytes())
        .and_then(|_| stream.write_all(b"\n"))
        .and_then(|_| stream.flush())
        .map_err(|_| "Failed writing ctl request".to_string())?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| format!("Failed reading ctl reply: {e}"))?;
    if n == 0 {
        return Err("Empty reply from amice-desk".to_string());
    }
    serde_json::from_str(line.trim()).map_err(|e| format!("Invalid ctl reply: {e}"))
}

pub fn ctl_send_ok(socket: Option<&str>, req: &Value, read_timeout_ms: u64) -> Result<Value, String> {
    let val = ctl_send(socket, req, read_timeout_ms)?;
    if val.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(val)
    } else {
        Err(val
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("amice-desk ctl error")
            .to_string())
    }
}

/// The published state for `socket` (default: the running display's socket).
pub fn state(socket: Option<&str>) -> Option<Value> {
    let socket = active_desk_socket(socket).ok()?;
    let path = runtime_dir().join("amice").join(format!("desk-{socket}.json"));
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(v) = serde_json::from_str(&raw) {
            return Some(v);
        }
    }
    ctl_send_ok(Some(&socket), &json!({"op": "state"}), 300).ok()
}

/// Append compositor SSD titlebar buttons (`Minimize`, `Maximize`, `Close`) when
/// inspecting a window that uses server-side decorations under `amice-desk`.
pub fn append_ssd_controls(
    win: &Value,
    items: &mut Vec<Value>,
    query: Option<&str>,
    role: Option<&str>,
) {
    let Some(controls) = win.get("controls").and_then(Value::as_array) else {
        return;
    };
    let wanted = query.unwrap_or("").to_lowercase();
    let role_q = role.unwrap_or("").to_lowercase();
    for ctrl in controls {
        let kind = ctrl.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind == "titlebar" && wanted.is_empty() {
            continue;
        }
        let Some(name) = ctrl.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(crole) = ctrl.get("role").and_then(Value::as_str) else {
            continue;
        };
        if !wanted.is_empty() && !name.to_lowercase().contains(&wanted) {
            continue;
        }
        if !role_q.is_empty() && !crole.to_lowercase().contains(&role_q) {
            continue;
        }
        let next_id = items.len() as i64;
        items.push(json!({
            "id": next_id,
            "role": crole,
            "kind": format!("ssd_{kind}"),
            "name": name,
            "bbox": ctrl.get("bbox").cloned().unwrap_or(json!([0, 0, 0, 0])),
            "center": ctrl.get("center").cloned().unwrap_or(json!([0, 0])),
            "in_viewport": true,
            "states": ["VISIBLE", "SHOWING", "SENSITIVE", "FOCUSABLE"],
        }));
    }
}

/// The app grid, search bar, categories, and dock in the `display_elements` shape,
/// preserving compositor UI details (`kind`, `value`, `app_id`, `states`, `occluded`, `colors`).
pub fn shell_elements(
    query: Option<&str>,
    role: Option<&str>,
    in_viewport_only: bool,
    include_colors: bool,
) -> Option<Value> {
    let st = state(None)?;
    let wanted = query.unwrap_or("").to_lowercase();
    let role_q = role.unwrap_or("").to_lowercase();
    let elements: Vec<Value> = st
        .get("shell")?
        .as_array()?
        .iter()
        .enumerate()
        .filter_map(|(fallback_id, item)| {
            let name = item.get("name")?.as_str()?;
            let kind = item.get("role")?.as_str()?;
            let app_id = item.get("app_id").and_then(Value::as_str).unwrap_or("");
            let cats = item.get("categories").and_then(Value::as_str).unwrap_or("");
            if !wanted.is_empty()
                && !name.to_lowercase().contains(&wanted)
                && !app_id.to_lowercase().contains(&wanted)
                && !cats.to_lowercase().contains(&wanted)
            {
                return None;
            }
            if !role_q.is_empty() && !kind.to_lowercase().contains(&role_q) {
                return None;
            }
            let in_viewport = item
                .get("in_viewport")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if in_viewport_only && !in_viewport {
                return None;
            }
            let b: Vec<i64> = item
                .get("bbox")?
                .as_array()?
                .iter()
                .filter_map(Value::as_i64)
                .collect();
            if b.len() != 4 {
                return None;
            }
            let id = item
                .get("id")
                .and_then(Value::as_i64)
                .unwrap_or(fallback_id as i64);
            let center = item
                .get("center")
                .cloned()
                .unwrap_or_else(|| json!([b[0] + b[2] / 2, b[1] + b[3] / 2]));
            let mut obj = serde_json::Map::new();
            obj.insert("id".to_string(), json!(id));
            obj.insert("role".to_string(), json!(kind));
            if let Some(skind) = item.get("kind") {
                obj.insert("kind".to_string(), skind.clone());
            }
            obj.insert("name".to_string(), json!(name));
            obj.insert("bbox".to_string(), json!(b));
            obj.insert("center".to_string(), center);
            obj.insert("in_viewport".to_string(), json!(in_viewport));
            obj.insert(
                "occluded".to_string(),
                item.get("occluded").cloned().unwrap_or(json!(false)),
            );
            if let Some(states) = item.get("states") {
                obj.insert("states".to_string(), states.clone());
            } else if item.get("selected").and_then(Value::as_bool) == Some(true) {
                obj.insert("states".to_string(), json!(["SELECTED"]));
            }
            for opt_key in ["value", "app_id", "window_id", "activated", "minimized", "categories"] {
                if let Some(v) = item.get(opt_key) {
                    obj.insert(opt_key.to_string(), v.clone());
                }
            }
            if include_colors {
                if let Some(cols) = item.get("colors") {
                    obj.insert("colors".to_string(), cols.clone());
                }
            }
            Some(Value::Object(obj))
        })
        .collect();

    let mut out = serde_json::Map::new();
    out.insert("ok".to_string(), json!(true));
    out.insert("window".to_string(), Value::Null);
    out.insert("active_window".to_string(), Value::Null);
    out.insert("count".to_string(), json!(elements.len()));
    for opt in ["grid", "pointer", "agent_control", "popups"] {
        if let Some(v) = st.get(opt) {
            out.insert(opt.to_string(), v.clone());
        }
    }
    if include_colors {
        if let Some(theme) = st.get("theme") {
            out.insert("layout_colors".to_string(), theme.clone());
        }
    }
    out.insert("elements".to_string(), Value::Array(elements));
    Some(Value::Object(out))
}

/// Send an `agent` control action (`take`, `release`, `auto`, `status`) to `amice-desk`.
pub fn ctl_agent_control(action: &str) -> Value {
    ctl_send(None, &json!({"op": "agent", "action": action}), 250)
        .unwrap_or_else(|e| json!({"ok": false, "error": e}))
}

/// Engage transient agent-control lease during non-ctl MCP calls (tabs, launch, etc.).
pub fn engage_agent_control() {
    let _ = ctl_agent_control("auto");
}

pub fn ctl_window(
    action: &str,
    window_id: Option<i64>,
    app: Option<&str>,
    socket: Option<&str>,
) -> Result<Value, String> {
    let mut req = serde_json::Map::new();
    req.insert("op".to_string(), json!("window"));
    req.insert("action".to_string(), json!(action));
    if let Some(id) = window_id {
        req.insert("id".to_string(), json!(id));
    }
    if let Some(a) = app.filter(|s| !s.is_empty()) {
        req.insert("app".to_string(), json!(a));
    }
    ctl_send_ok(socket, &Value::Object(req), 400)
}

fn smooth_pointer_enabled() -> bool {
    !std::env::var("AMICE_POINTER_SMOOTH")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn ease_in_out_cubic(t: f64) -> f64 {
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

fn glide_to(x: i32, y: i32, socket: Option<&str>) -> Result<(i32, i32), String> {
    let st = state(socket);
    let out_w = st
        .as_ref()
        .and_then(|s| s["output"]["width"].as_i64())
        .map(|w| w as i32)
        .filter(|&w| w > 0)
        .unwrap_or(1280);
    let out_h = st
        .as_ref()
        .and_then(|s| s["output"]["height"].as_i64())
        .map(|h| h as i32)
        .filter(|&h| h > 0)
        .unwrap_or(720);
    let tx = x.clamp(0, out_w);
    let ty = y.clamp(0, out_h);

    let (fx, fy) = st
        .as_ref()
        .and_then(|s| s.get("pointer").and_then(Value::as_array))
        .filter(|a| a.len() == 2)
        .map(|a| {
            (
                a[0].as_f64().unwrap_or(out_w as f64 / 2.0),
                a[1].as_f64().unwrap_or(out_h as f64 / 2.0),
            )
        })
        .unwrap_or((out_w as f64 / 2.0, out_h as f64 / 2.0));

    let dist = ((tx as f64 - fx).powi(2) + (ty as f64 - fy).powi(2)).sqrt();
    if !smooth_pointer_enabled() || dist < 3.0 {
        ctl_send_ok(socket, &json!({"op": "move", "x": tx, "y": ty}), 250)?;
        return Ok((tx, ty));
    }

    let duration_ms = (140.0 + dist * 0.5).clamp(140.0, 520.0);
    let frame_ms = 12.0;
    let steps = (duration_ms / frame_ms).ceil() as u32;
    for i in 1..=steps {
        let t = ease_in_out_cubic(i as f64 / steps as f64);
        let px = (fx + (tx as f64 - fx) * t).round().clamp(0.0, out_w as f64) as i32;
        let py = (fy + (ty as f64 - fy) * t).round().clamp(0.0, out_h as f64) as i32;
        ctl_send_ok(socket, &json!({"op": "move", "x": px, "y": py}), 250)?;
        if i < steps {
            std::thread::sleep(Duration::from_millis(frame_ms as u64));
        }
    }
    Ok((tx, ty))
}

fn parse_button_name(button: &str) -> Result<&'static str, String> {
    match button.trim().to_ascii_lowercase().as_str() {
        "" | "left" => Ok("left"),
        "right" => Ok("right"),
        "middle" => Ok("middle"),
        other => Err(format!("Unsupported button '{other}'")),
    }
}

fn drag_segment(x1: i32, y1: i32, x2: i32, y2: i32, steps: usize, socket: Option<&str>) -> Result<(), String> {
    let n = steps.clamp(2, 60);
    for i in 1..=n {
        let t = i as f64 / n as f64;
        let px = (x1 as f64 + (x2 - x1) as f64 * t).round() as i32;
        let py = (y1 as f64 + (y2 - y1) as f64 * t).round() as i32;
        ctl_send_ok(socket, &json!({"op": "move", "x": px, "y": py}), 250)?;
        if i < n {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}

pub fn pointer_move_with(x: i32, y: i32, glide: bool, socket: Option<&str>) -> Result<(), String> {
    if glide {
        glide_to(x, y, socket).map(|_| ())
    } else {
        ctl_send_ok(socket, &json!({"op": "move", "x": x.max(0), "y": y.max(0)}), 250).map(|_| ())
    }
}

pub fn pointer_click_with(
    button: &str,
    x: Option<i32>,
    y: Option<i32>,
    glide: bool,
    socket: Option<&str>,
) -> Result<(), String> {
    let btn = parse_button_name(button)?;
    let mut req = serde_json::Map::new();
    req.insert("op".to_string(), json!("click"));
    req.insert("button".to_string(), json!(btn));
    if let (Some(cx), Some(cy)) = (x, y) {
        if glide {
            let (tx, ty) = glide_to(cx, cy, socket)?;
            let settle = if smooth_pointer_enabled() { 70 } else { 45 };
            std::thread::sleep(Duration::from_millis(settle));
            req.insert("x".to_string(), json!(tx));
            req.insert("y".to_string(), json!(ty));
        } else {
            req.insert("x".to_string(), json!(cx.max(0)));
            req.insert("y".to_string(), json!(cy.max(0)));
        }
    }
    ctl_send_ok(socket, &Value::Object(req), 300).map(|_| ())
}

pub fn pointer_click(
    button: &str,
    x: Option<i32>,
    y: Option<i32>,
    socket: Option<&str>,
) -> Result<(), String> {
    pointer_click_with(button, x, y, true, socket)
}

pub fn pointer_button(
    button: &str,
    pressed: bool,
    x: Option<i32>,
    y: Option<i32>,
    glide: bool,
    socket: Option<&str>,
) -> Result<(), String> {
    let btn = parse_button_name(button)?;
    if let (Some(cx), Some(cy)) = (x, y) {
        pointer_move_with(cx, cy, glide, socket)?;
        if glide {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let mut req = serde_json::Map::new();
    req.insert(
        "op".to_string(),
        json!(if pressed { "button_down" } else { "button_up" }),
    );
    req.insert("button".to_string(), json!(btn));
    if let (Some(cx), Some(cy)) = (x, y) {
        req.insert("x".to_string(), json!(cx.max(0)));
        req.insert("y".to_string(), json!(cy.max(0)));
    }
    ctl_send_ok(socket, &Value::Object(req), 300).map(|_| ())
}

/// Press `button` at `(x1, y1)`, drag smoothly across intermediate points, and release at `(x2, y2)`.
pub fn pointer_drag(
    button: &str,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    steps: usize,
    glide: bool,
    socket: Option<&str>,
) -> Result<(), String> {
    pointer_stroke(button, &[[x1, y1], [x2, y2]], false, steps, glide, socket)
}

/// Drag `button` continuously across a polyline of `[x, y]` vertices (optionally closing back to `points[0]`).
pub fn pointer_stroke(
    button: &str,
    points: &[[i32; 2]],
    close: bool,
    steps_per_seg: usize,
    glide: bool,
    socket: Option<&str>,
) -> Result<(), String> {
    if points.len() < 2 {
        return Err("stroke requires at least 2 points".to_string());
    }
    let btn = parse_button_name(button)?;
    let [sx, sy] = points[0];
    pointer_button(btn, true, Some(sx), Some(sy), glide, socket)?;
    std::thread::sleep(Duration::from_millis(24));

    let seg_res = (|| -> Result<(), String> {
        for pair in points.windows(2) {
            drag_segment(pair[0][0], pair[0][1], pair[1][0], pair[1][1], steps_per_seg, socket)?;
        }
        if close {
            let last = points[points.len() - 1];
            drag_segment(last[0], last[1], sx, sy, steps_per_seg, socket)?;
        }
        Ok(())
    })();

    std::thread::sleep(Duration::from_millis(16));
    let end = if close { [sx, sy] } else { points[points.len() - 1] };
    // Always release button even if an intermediate motion step errored.
    let up_res = pointer_button(btn, false, Some(end[0]), Some(end[1]), false, socket);
    seg_res.and(up_res)
}

pub fn pointer_double_click(x: Option<i32>, y: Option<i32>, socket: Option<&str>) -> Result<(), String> {
    pointer_click("left", x, y, socket)?;
    std::thread::sleep(Duration::from_millis(80));
    pointer_click("left", None, None, socket)
}

pub fn pointer_scroll(dy: i32, dx: i32, socket: Option<&str>) -> Result<(), String> {
    ctl_send_ok(socket, &json!({"op": "scroll", "dy": dy, "dx": dx}), 300).map(|_| ())
}

pub fn keyboard_type_text(text: &str, socket: Option<&str>) -> Result<(), String> {
    ctl_send_ok(socket, &json!({"op": "text", "text": text}), 500).map(|_| ())
}

pub fn keyboard_key_combo(combo: &str, socket: Option<&str>) -> Result<(), String> {
    ctl_send_ok(socket, &json!({"op": "key", "combo": combo}), 300).map(|_| ())
}

pub fn capture_png_file_opts(
    path: &Path,
    crop: Option<[i32; 4]>,
    max_width: Option<u32>,
    socket: Option<&str>,
) -> Result<Value, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
    }
    let with_cursor = !std::env::var("AMICE_SCREENSHOT_CURSOR")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
    let mut req = json!({
        "op": "screenshot",
        "path": path.to_string_lossy().to_string(),
        "cursor": with_cursor,
    });
    if let Some(c) = crop {
        req["crop"] = json!(c);
    }
    if let Some(mw) = max_width.filter(|&w| w > 0) {
        req["max_width"] = json!(mw);
    }
    let reply = ctl_send_ok(socket, &req, 3000)?;
    let bytes = reply
        .get("bytes")
        .and_then(Value::as_u64)
        .or_else(|| fs::metadata(path).ok().map(|m| m.len()))
        .ok_or_else(|| "screenshot missing output file".to_string())?;
    let mut out = json!({
        "ok": true,
        "path": path.to_string_lossy().to_string(),
        "size": bytes,
        "width": reply.get("width").cloned().unwrap_or(Value::Null),
        "height": reply.get("height").cloned().unwrap_or(Value::Null),
    });
    if let (Some(dw), Some(dh)) = (
        reply.get("display_width").and_then(Value::as_i64),
        reply.get("display_height").and_then(Value::as_i64),
    ) {
        out["display_width"] = json!(dw);
        out["display_height"] = json!(dh);
        out["coord_note"] = json!(format!(
            "Click/drag coordinates use {dw}x{dh} display pixels, not the scaled/cropped PNG size."
        ));
    }
    Ok(out)
}

pub fn capture_png_file(path: &Path, socket: Option<&str>) -> Result<u64, String> {
    let v = capture_png_file_opts(path, None, None, socket)?;
    v.get("size")
        .and_then(Value::as_u64)
        .ok_or_else(|| "missing size".to_string())
}

pub fn capture_screen_rgb(socket: Option<&str>) -> Result<RgbFrame, String> {
    let sock = active_desk_socket(socket).map_err(|v| {
        v.get("error")
            .and_then(Value::as_str)
            .unwrap_or("amice-desk unavailable")
            .to_string()
    })?;
    let dir = runtime_dir().join("amice");
    let _ = fs::create_dir_all(&dir);
    let tmp_path = dir.join(format!("frame-{sock}-{}.rgb", std::process::id()));
    ctl_send_ok(
        Some(&sock),
        &json!({
            "op": "screenshot",
            "format": "rgb",
            "cursor": false,
            "path": tmp_path.to_string_lossy().to_string(),
        }),
        3000,
    )?;
    let bytes = fs::read(&tmp_path).map_err(|e| format!("frame read failed: {e}"));
    let _ = fs::remove_file(&tmp_path);
    let raw = bytes?;
    if raw.len() < 8 {
        return Err("truncated rgb frame".to_string());
    }
    let width = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let height = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
    let data = raw[8..].to_vec();
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(3);
    if width == 0 || height == 0 || data.len() != expected {
        return Err(format!(
            "invalid rgb frame size {}x{} (got {} bytes, expected {})",
            width,
            height,
            data.len(),
            expected
        ));
    }
    Ok(RgbFrame {
        width,
        height,
        data,
    })
}

/// Query installed applications from the running desktop, if there is one.
pub fn apps_query(query: &str, category: &str, limit: usize, refresh: bool) -> Option<Value> {
    let req = json!({
        "op": "apps",
        "query": query,
        "category": category,
        "limit": limit.max(1),
        "refresh": refresh,
    });
    ctl_send_ok(None, &req, 1500).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cubic_ease_endpoints_and_monotonic_midpoint() {
        assert!((ease_in_out_cubic(0.0) - 0.0).abs() < 1e-9);
        assert!((ease_in_out_cubic(0.5) - 0.5).abs() < 1e-9);
        assert!((ease_in_out_cubic(1.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn append_ssd_controls_filters_and_numbers() {
        let win = json!({
            "controls": [
                {"kind": "titlebar", "name": "Titlebar", "role": "titlebar", "bbox": [0,0,100,28], "center": [50,14]},
                {"kind": "close", "name": "Close", "role": "button", "bbox": [80,4,20,20], "center": [90,14]}
            ]
        });
        let mut items = vec![json!({"id": 0})];
        append_ssd_controls(&win, &mut items, None, None);
        assert_eq!(items.len(), 2);
        assert_eq!(items[1]["kind"], json!("ssd_close"));
        assert_eq!(items[1]["id"], json!(1));
    }
}
