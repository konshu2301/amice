//! Reads the state published by `amice-desk`, our own compositor. It reports exact
//! window geometry and the shell's clickable items, neither of which is available
//! through Wayland or AT-SPI.

use serde_json::{Value, json};

use crate::display::status;
use crate::paths::runtime_dir;

/// The published state for `socket` (default: the running display's socket).
pub fn state(socket: Option<&str>) -> Option<Value> {
    let st = status();
    if st.get("running").and_then(Value::as_bool) != Some(true)
        || st.get("compositor").and_then(Value::as_str) != Some("amice-desk")
    {
        return None;
    }
    let socket = socket.or_else(|| st.get("socket").and_then(Value::as_str))?;
    let path = runtime_dir().join("amice").join(format!("desk-{socket}.json"));
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Replace estimated window boxes with real ones, matching by app id and title.
/// Windows sharing both are matched in creation order.
pub fn apply_geometry(windows: &mut [Value], state: &Value) {
    let Some(published) = state.get("windows").and_then(Value::as_array) else {
        return;
    };
    let mut used = vec![false; published.len()];
    for win in windows {
        let found = published.iter().enumerate().position(|(i, p)| {
            !used[i] && p.get("app_id") == win.get("app_id") && p.get("title") == win.get("title")
        });
        if let Some(i) = found {
            used[i] = true;
            if let Some(bbox) = published[i].get("bbox") {
                win["bbox"] = bbox.clone();
            }
        }
    }
}

/// The app grid, search bar, categories and dock, in the `display_elements` shape.
pub fn shell_elements(query: Option<&str>, role: Option<&str>) -> Option<Value> {
    let state = state(None)?;
    let wanted = query.unwrap_or("").to_lowercase();
    let role = role.unwrap_or("").to_lowercase();
    let elements: Vec<Value> = state
        .get("shell")?
        .as_array()?
        .iter()
        .enumerate()
        .filter_map(|(id, item)| {
            let name = item.get("name")?.as_str()?;
            let kind = item.get("role")?.as_str()?;
            if !name.to_lowercase().contains(&wanted) || !kind.contains(&role) {
                return None;
            }
            let b: Vec<i64> = item.get("bbox")?.as_array()?.iter().filter_map(Value::as_i64).collect();
            if b.len() != 4 {
                return None;
            }
            let mut element = json!({
                "id": id,
                "role": kind,
                "name": name,
                "bbox": b,
                "center": [b[0] + b[2] / 2, b[1] + b[3] / 2],
                "in_viewport": true,
            });
            if item.get("selected").and_then(Value::as_bool) == Some(true) {
                element["states"] = json!(["SELECTED"]);
            }
            Some(element)
        })
        .collect();
    Some(json!({
        "ok": true,
        "window": Value::Null,
        "active_window": Value::Null,
        "count": elements.len(),
        "elements": elements,
    }))
}
