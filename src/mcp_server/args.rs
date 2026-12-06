//! Tool argument structs (the MCP input schema) and the alias normalizers that
//! forgive small-model spellings ("goto" -> navigate, "enter" -> Return, ...).

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::reply::Extra;

/// Trim schemars boilerplate that is re-sent on every `tools/list`: `"default": null`,
/// integer `format` (int32/uint) and `"minimum": 0`. Nullable types are kept so clients
/// that send explicit nulls for optional fields still validate.
pub(super) fn slim_schema(schema: &mut schemars::Schema) {
    if let Some(obj) = schema.as_object_mut() {
        if obj.get("default").is_some_and(Value::is_null) {
            obj.remove("default");
        }
        if obj.get("minimum").and_then(Value::as_u64) == Some(0) {
            obj.remove("minimum");
        }
        if obj.get("type").is_some() {
            obj.remove("format");
        }
    }
    schemars::transform::transform_subschemas(&mut slim_schema, schema);
}

#[derive(Deserialize, JsonSchema)]
#[schemars(transform = slim_schema)]
pub struct SessionArgs {
    #[serde(default)]
    #[schemars(description = "status (default) | start | stop (closes ALL apps) | take (lock input to agent) | release (return control to user).")]
    pub action: String,
    #[serde(default)]
    #[schemars(description = "For start: app/command to open (empty = Desktop Shell).")]
    pub command: String,
    #[serde(flatten)]
    #[schemars(skip)]
    pub extra: Extra,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(transform = slim_schema)]
pub struct WindowsArgs {
    #[serde(default)]
    #[schemars(description = "list (default) | status | debug | focus | minimize | unminimize | maximize | unmaximize | restore | fullscreen | unfullscreen | close | minimize_all.")]
    pub action: String,
    #[serde(default)]
    #[schemars(description = "Window id, or title/app substring. Empty = active window.")]
    pub window: String,
    #[serde(flatten)]
    #[schemars(skip)]
    pub extra: Extra,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(transform = slim_schema)]
pub struct AppsArgs {
    #[serde(default)]
    #[schemars(description = "search (default; empty query lists apps) | launch | dock | pin | unpin.")]
    pub action: String,
    #[serde(default)]
    #[schemars(description = "Search text, or the app (name, id or command) for launch/pin/unpin.")]
    pub query: String,
    #[serde(default)]
    #[schemars(description = "Category: Development, Internet, Office, Graphics, Media, System, Utilities.")]
    pub category: String,
    #[serde(default)]
    #[schemars(description = "Max results (default 15).")]
    pub limit: usize,
    #[serde(default)]
    #[schemars(description = "Skip this many results (paging).")]
    pub skip: usize,
    #[serde(default)]
    #[schemars(description = "'full' adds exec path, description and categories.")]
    pub detail: String,
    #[serde(flatten)]
    #[schemars(skip)]
    pub extra: Extra,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(transform = slim_schema)]
pub struct DisplayElementsArgs {
    #[serde(default, alias = "query")]
    #[schemars(description = "Search the whole page by visible text/label; each match shows its ref and path.")]
    pub find: String,
    #[serde(default)]
    #[schemars(description = "Role filter: link, button, textbox, h2... Alone, lists all matching elements. role=text pages through every text block (limit/skip).")]
    pub role: String,
    #[serde(default, rename = "ref")]
    #[schemars(description = "Inspect one ref in context: path, neighbours, children (e.g. 'e34'). A text block cut with … shows a ref; ref + text=true reads it in full.")]
    pub node_ref: String,
    #[serde(default, rename = "in")]
    #[schemars(description = "Scope: 'screen', 'outline', 'map' (8/section), 'all', a ref ('e34'), or section/landmark name.")]
    pub scope: String,
    #[serde(default)]
    #[schemars(description = "Include readable prose/paragraph text inside the view (default false).")]
    pub text: bool,
    #[serde(default)]
    #[schemars(description = "Only what changed since the previous inspection.")]
    pub changes: bool,
    #[serde(default)]
    #[schemars(description = "Extras: 'colors' (palette + hex), 'coords' (@(x,y) w×h), or 'colors,coords'.")]
    pub detail: String,
    #[serde(default)]
    #[schemars(description = "Tree depth below scope (0 = auto: 6 for section, 12 for screen).")]
    pub depth: usize,
    #[serde(default)]
    #[schemars(description = "Max lines (0 = auto: 12 find, 40 section, 60 screen, 80 default/outline, 120 map).")]
    pub limit: usize,
    #[serde(default)]
    #[schemars(description = "Continue a paged result: pass the skip=K from its last line.")]
    pub skip: usize,
    #[serde(default)]
    #[schemars(description = "Target window/app name (default: foreground window).")]
    pub app: String,
    #[serde(flatten)]
    #[schemars(skip)]
    pub extra: Extra,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(transform = slim_schema)]
pub struct DisplayScreenshotArgs {
    #[serde(default)]
    #[schemars(description = "Optional output PNG path (defaults to storage/logs/screenshot.png).")]
    pub output_path: String,
    #[serde(default)]
    #[schemars(description = "Optional crop region [x, y, width, height] to shrink image size and vision tokens.")]
    pub crop: Option<[i32; 4]>,
    #[serde(default)]
    #[schemars(description = "Optional max width in pixels to downscale the PNG (e.g. 640).")]
    pub max_width: Option<u32>,
    #[serde(default)]
    #[serde(rename = "ref")]
    #[schemars(description = "Crop to this element's box (e.g. 'e34'); ignored when crop is set.")]
    pub node_ref: String,
    #[serde(default)]
    #[schemars(description = "If true, also attach the PNG inline as MCP image content (useful when client has no file-read tool).")]
    pub inline_image: bool,
    #[serde(flatten)]
    #[schemars(skip)]
    pub extra: Extra,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(transform = slim_schema)]
pub struct DisplayTabsArgs {
    #[serde(default)]
    #[schemars(description = "list (default) | navigate | new | switch | close.")]
    pub action: String,
    #[serde(default)]
    #[schemars(description = "Tab from list, e.g. 't2' (for switch/close; close with none closes the active tab).")]
    pub target_id: String,
    #[serde(default)]
    #[schemars(description = "URL for 'navigate' or 'new' (e.g. 'https://example.com').")]
    pub url: String,
    #[serde(flatten)]
    #[schemars(skip)]
    pub extra: Extra,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(transform = slim_schema)]
pub struct ActArgs {
    #[schemars(description = "Ordered steps, run in one call. One step is fine: [{\"action\":\"click\",\"ref\":\"e7\"}].")]
    pub steps: Vec<Step>,
    #[serde(default)]
    #[schemars(description = "No pointer glide, 10ms between steps (drawing, big batches).")]
    pub fast: bool,
    #[serde(flatten)]
    #[schemars(skip)]
    pub extra: Extra,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(transform = slim_schema)]
pub struct Step {
    #[schemars(description = "click|double_click|type|set_text|key|scroll|move|drag|stroke|clicks|down|up|wait")]
    pub action: String,
    #[serde(default, rename = "ref")]
    #[schemars(description = "Target ref from display_elements (preferred over name).")]
    pub node_ref: Option<String>,
    #[serde(default)]
    #[schemars(description = "Target by visible label when there is no ref.")]
    pub name: Option<String>,
    #[serde(default)]
    #[schemars(description = "[[x,y],...] for clicks (stamp) or stroke (polyline).")]
    pub points: Option<Vec<[i32; 2]>>,
    #[serde(default)]
    #[schemars(description = "left (default) | right | middle.")]
    pub button: Option<String>,
    #[serde(default)]
    #[schemars(description = "Text for type / set_text.")]
    pub text: Option<String>,
    #[serde(default)]
    #[schemars(description = "Press Return after typing.")]
    pub submit: Option<bool>,
    #[serde(default)]
    #[schemars(description = "Key or combo for key: Return, Escape, ctrl+l, alt+F4.")]
    pub combo: Option<String>,
    #[serde(default)]
    #[schemars(description = "Seconds to wait (default 0.2).")]
    pub duration: Option<f64>,
    #[serde(default)]
    #[schemars(description = "Target app/window for ref or name.")]
    pub app: Option<String>,
    #[serde(default)]
    #[schemars(description = "0-based match index when several elements share the name.")]
    pub nth: Option<usize>,
    #[serde(default)]
    #[schemars(description = "Pixel [x,y] (click/move/down/up, drag start).")]
    pub at: Option<[i32; 2]>,
    #[serde(default)]
    #[schemars(description = "Drag end [x,y].")]
    pub to: Option<[i32; 2]>,
    #[serde(default)]
    #[schemars(description = "Scroll [dx,dy] steps: +dy down (default [0,10]), +dx right.")]
    pub scroll: Option<[i32; 2]>,
    // Legacy flat fields: still accepted, hidden from the schema.
    #[serde(default)]
    #[schemars(skip)]
    pub x: Option<i32>,
    #[serde(default)]
    #[schemars(skip)]
    pub y: Option<i32>,
    #[serde(default)]
    #[schemars(skip)]
    pub x2: Option<i32>,
    #[serde(default)]
    #[schemars(skip)]
    pub y2: Option<i32>,
    #[serde(default)]
    #[schemars(skip)]
    pub dx: Option<i32>,
    #[serde(default)]
    #[schemars(skip)]
    pub dy: Option<i32>,
    #[serde(default)]
    #[schemars(skip)]
    pub close: Option<bool>,
    #[serde(default)]
    #[schemars(skip)]
    pub steps: Option<usize>,
    #[serde(flatten)]
    #[schemars(skip)]
    pub extra: Extra,
}

pub(super) fn normalize_control_action(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "take" | "lock" | "acquire" | "on" | "engage" => "take",
        "release" | "unlock" | "done" | "off" | "user" => "release",
        "" | "status" | "get" | "check" => "status",
        _ => "invalid",
    }
}

pub(super) fn normalize_window_action(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "activate" | "switch" | "raise" => "focus".to_string(),
        "hide" | "min" | "iconify" => "minimize".to_string(),
        "show" | "unmin" => "unminimize".to_string(),
        "max" => "maximize".to_string(),
        "unmax" => "unmaximize".to_string(),
        "min_all" | "show_desktop" => "minimize_all".to_string(),
        "quit" | "exit" | "kill" => "close".to_string(),
        other => other.to_string(),
    }
}

pub(super) fn normalize_tab_action(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "list" | "get" | "tabs" => "list".to_string(),
        "new" | "open" | "create" | "add" | "new_tab" => "new".to_string(),
        "navigate" | "goto" | "visit" | "load" | "open_url" | "go" => "navigate".to_string(),
        "switch" | "select" | "activate" | "focus" => "switch".to_string(),
        "close" | "remove" | "kill" | "delete" => "close".to_string(),
        other => other.to_string(),
    }
}

pub(super) fn normalize_url(raw: &str) -> String {
    let u = raw.trim();
    if u.is_empty() {
        return "about:blank".to_string();
    }
    if u.contains("://")
        || u.starts_with("about:")
        || u.starts_with("chrome:")
        || u.starts_with("data:")
        || u.starts_with("file:")
    {
        u.to_string()
    } else {
        format!("https://{u}")
    }
}

pub(super) fn normalize_click_action(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "" | "click" | "press" | "tap" | "left_click" => "click",
        "double_click" | "doubleclick" | "dblclick" | "double" => "double_click",
        "set_text" | "fill" | "replace" | "enter_text" | "input" | "set" => "set_text",
        "type" | "append" | "write" => "type",
        _ => "invalid",
    }
}

pub(super) fn normalize_key_combo(raw: &str) -> String {
    let parts: Vec<String> = raw
        .split('+')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return String::new();
    }
    let last = parts.len() - 1;
    parts
        .into_iter()
        .enumerate()
        .map(|(i, tok)| {
            let low = tok.to_ascii_lowercase();
            if i < last {
                match low.as_str() {
                    "ctl" | "control" => "ctrl".to_string(),
                    "cmd" | "win" | "meta" | "logo" => "super".to_string(),
                    "option" => "alt".to_string(),
                    _ => low,
                }
            } else {
                match low.as_str() {
                    "enter" => "Return".to_string(),
                    "esc" => "Escape".to_string(),
                    "del" => "Delete".to_string(),
                    "bs" => "BackSpace".to_string(),
                    "pgup" | "pageup" => "page_up".to_string(),
                    "pgdn" | "pagedown" => "page_down".to_string(),
                    _ => tok,
                }
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

pub(super) fn normalize_step_action(raw: &str) -> String {
    let low = raw.trim().to_ascii_lowercase().replace('-', "_");
    match low.as_str() {
        "key" | "keypress" | "hotkey" | "shortcut" => "key".to_string(),
        "scroll" | "wheel" => "scroll".to_string(),
        "button_down" => "down".to_string(),
        "button_up" => "up".to_string(),
        "insta_click" => "click".to_string(),
        _ => match normalize_click_action(&low) {
            "invalid" => low,
            a => a.to_string(),
        },
    }
}

impl Step {
    pub fn px(&self) -> Option<i32> {
        self.at.map(|p| p[0]).or(self.x)
    }
    pub fn py(&self) -> Option<i32> {
        self.at.map(|p| p[1]).or(self.y)
    }
    pub fn tx(&self) -> Option<i32> {
        self.to.map(|p| p[0]).or(self.x2)
    }
    pub fn ty(&self) -> Option<i32> {
        self.to.map(|p| p[1]).or(self.y2)
    }
    pub fn sdx(&self) -> Option<i32> {
        self.scroll.map(|p| p[0]).or(self.dx)
    }
    pub fn sdy(&self) -> Option<i32> {
        self.scroll.map(|p| p[1]).or(self.dy)
    }
}

#[cfg(test)]
mod step_tests {
    use super::*;

    fn step(json: &str) -> Step {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn at_to_scroll_and_legacy_fields_resolve() {
        let s = step(r#"{"action":"drag","at":[1,2],"to":[3,4]}"#);
        assert_eq!((s.px(), s.py(), s.tx(), s.ty()), (Some(1), Some(2), Some(3), Some(4)));
        let l = step(r#"{"action":"click","x":5,"y":6,"dx":0,"dy":-3}"#);
        assert_eq!((l.px(), l.py(), l.sdx(), l.sdy()), (Some(5), Some(6), Some(0), Some(-3)));
        let sc = step(r#"{"action":"scroll","scroll":[2,0]}"#);
        assert_eq!((sc.sdx(), sc.sdy()), (Some(2), Some(0)));
        assert!(l.extra.note().is_none(), "legacy fields are not 'ignored'");
    }
}
