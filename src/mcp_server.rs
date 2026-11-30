use std::collections::HashSet;
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::client::{
    capture_png_file_opts, keyboard_key_combo, keyboard_type_text, pointer_button, pointer_click,
    pointer_click_with, pointer_double_click, pointer_drag, pointer_move_with, pointer_scroll,
    pointer_stroke,
};
use crate::display::{
    display_status_with_windows, launch_app, parse_command, start as display_start_inner,
    status as display_status, stop as display_stop_inner,
};
use crate::inspector::UnifiedInspector;
use crate::launcher::{DesktopEntry, get_installed_applications, search_applications};
use crate::paths::{dock_config_file, get_version, logs_dir};
use crate::wm::{list_windows_async, window_action_async};

const AMICE_INSTRUCTIONS: &str = r#"amice controls a nested Wayland desktop (amice-desk) with sandboxed apps, AT-SPI UI inspection, and browser CDP.

Core Rules:
1. Launch apps cleanly: display_launch(command="calculator") or display_search(query="browser", launch_first=true). It starts the display automatically and waits for the window.
2. Inspect before clicking: display_elements(query="...", role="button") returns names and [x, y] centers. If filtered query/role returns 0 elements, omit query/role to inspect all elements; if still 0 (canvas/Snap/custom UI), call display_screenshot first to see exact layout before clicking/drawing, and verify visually afterward.
3. Click by name first: display_insta_click(name="Submit", action="click") or set text with action="set_text", text="...", submit=true.
4. For drawing, sliders, or multi-step mouse/key sequences: prefer display_drag(x1, y1, x2, y2) or display_batch(steps=[...], fast=true) using compact 'drag', 'stroke' (points), or 'clicks' (points) steps inside visible canvas bounds.
5. For screenshots: pass crop=[x, y, w, h] / max_width=640 to display_screenshot to inspect state (omit max_width when measuring 1:1 click/draw pixel coordinates; pass inline_image=true only when no file-read tool is available).
6. For browsers: use display_tabs(action="navigate", url="https://...") on Chromium/Brave; on Firefox/non-CDP browsers use display_key('ctrl+l') -> display_type(url) -> display_key('Return').
7. Finish cleanly: display_control(action="release") returns control to the user.

Direct input (display_click, display_drag, display_type, display_key) auto-acquires agent control."#;

fn default_true() -> bool {
    true
}
fn default_limit_15() -> usize {
    15
}
fn default_limit_25() -> usize {
    25
}
fn default_limit_30() -> usize {
    30
}
fn default_dock_action() -> String {
    "list".to_string()
}
fn default_click_action() -> String {
    "click".to_string()
}
fn default_tab_action() -> String {
    "list".to_string()
}
fn default_button_left() -> String {
    "left".to_string()
}
fn default_dy_10() -> i32 {
    10
}
fn default_control_action() -> String {
    "status".to_string()
}
fn default_steps_12() -> usize {
    12
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayControlArgs {
    #[serde(default = "default_control_action")]
    #[schemars(
        description = "Control action: 'take' (lock display & show control gradient), 'release' (hide gradient & restore user input), or 'status'."
    )]
    pub action: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayWindowArgs {
    #[schemars(
        description = "Window action: 'focus', 'minimize', 'unminimize', 'maximize', 'unmaximize', 'restore', 'fullscreen', 'unfullscreen', 'close', 'minimize_all', 'toggle_minimize', or 'toggle_maximize'."
    )]
    pub action: String,
    #[serde(default)]
    #[schemars(
        description = "Target window title or app substring (e.g. 'Calculator', 'Chromium'). Empty targets the active window."
    )]
    pub window: String,
    #[serde(default)]
    #[schemars(
        description = "Exact numeric window id from display_windows (optional; overrides 'window' if set)."
    )]
    pub window_id: Option<i64>,
    #[serde(default)]
    #[schemars(description = "Optional app name/app_id filter when 'window' is omitted.")]
    pub app: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplaySearchArgs {
    #[serde(default)]
    #[schemars(
        description = "Search text matched against app name, command, category, or description (e.g. 'browser', 'calc', 'editor'). Empty lists apps."
    )]
    pub query: String,
    #[serde(default)]
    #[schemars(
        description = "Optional category filter: 'Development', 'Internet', 'Office', 'Graphics', 'Media', 'System', or 'Utilities'."
    )]
    pub category: String,
    #[serde(default = "default_limit_15")]
    #[schemars(description = "Maximum matching applications to return (default 15).")]
    pub limit: usize,
    #[serde(default)]
    #[schemars(description = "If true, immediately launch the top matching application.")]
    pub launch_first: bool,
    #[serde(default)]
    #[schemars(description = "If true, reload desktop catalog before searching.")]
    pub refresh: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayStartArgs {
    #[serde(default)]
    #[schemars(
        description = "Optional app/command to launch on start. Leave empty for the default Desktop Shell."
    )]
    pub command: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayLaunchArgs {
    #[schemars(
        description = "Application name, desktop ID, or executable (e.g. 'Calculator', 'chromium', 'gnome-text-editor'). Starts the display if stopped and waits for the window."
    )]
    pub command: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayDockArgs {
    #[serde(default = "default_dock_action")]
    #[schemars(description = "Dock action: 'list' (default), 'launch', 'add', or 'remove'.")]
    pub action: String,
    #[serde(default)]
    #[schemars(description = "App name/ID to launch when action='launch'.")]
    pub launch: String,
    #[serde(default)]
    #[schemars(description = "App name/ID to pin when action='add'.")]
    pub add: String,
    #[serde(default)]
    #[schemars(description = "App name/ID to unpin when action='remove'.")]
    pub remove: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayApplistArgs {
    #[serde(default)]
    #[schemars(
        description = "Optional category filter: 'Development', 'Internet', 'Office', 'Graphics', 'Media', 'System', or 'Utilities'."
    )]
    pub category: String,
    #[serde(default)]
    #[schemars(description = "Optional search filter inside the grid list.")]
    pub query: String,
    #[serde(default = "default_limit_25")]
    #[schemars(description = "Maximum entries to return (default 25).")]
    pub limit: usize,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayElementsArgs {
    #[serde(default)]
    #[schemars(
        description = "Target app or window name (e.g. 'chromium', 'calc'). Empty inspects the foreground window, or the desktop shell if no window is open."
    )]
    pub app: String,
    #[serde(default)]
    #[schemars(
        description = "Case-insensitive substring to filter UI elements by label/name (e.g. 'Submit', 'Search')."
    )]
    pub query: String,
    #[serde(default)]
    #[schemars(
        description = "Optional role/tag filter (e.g. 'button', 'text', 'link', 'entry', 'menu item')."
    )]
    pub role: String,
    #[serde(default = "default_limit_30")]
    #[schemars(description = "Maximum elements to return (default 30).")]
    pub limit: usize,
    #[serde(default = "default_true")]
    #[schemars(
        description = "Return only on-screen visible elements (default true). Set false to include off-screen scrollable items."
    )]
    pub in_viewport_only: bool,
    #[serde(default = "default_true")]
    #[schemars(
        description = "Include hex colors and layout palette (default true). Set false for smaller, faster geometry-only output."
    )]
    pub include_colors: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayInstaClickArgs {
    #[serde(default)]
    #[schemars(description = "Target app/window name (empty = active foreground window).")]
    pub app: String,
    #[schemars(
        description = "Visible label, text, or accessible name of the element to target (e.g. 'Clear', 'Search', 'Sign in')."
    )]
    pub name: String,
    #[serde(default = "default_click_action")]
    #[schemars(
        description = "Interaction: 'click' (default), 'double_click', 'set_text' (click, clear field, type text), or 'type' (click, append text)."
    )]
    pub action: String,
    #[serde(default)]
    #[schemars(description = "Text to enter when action is 'set_text' or 'type'.")]
    pub text: String,
    #[serde(default)]
    #[schemars(description = "Set true to press Return right after typing ('set_text' or 'type').")]
    pub submit: bool,
    #[serde(default)]
    #[schemars(description = "0-based match index if multiple elements share the same name (default 0).")]
    pub nth: usize,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayScrollArgs {
    #[serde(default = "default_dy_10")]
    #[schemars(description = "Vertical scroll steps: positive scrolls DOWN, negative scrolls UP (default 10).")]
    pub dy: i32,
    #[serde(default)]
    #[schemars(description = "Horizontal scroll steps: positive scrolls RIGHT, negative scrolls LEFT (default 0).")]
    pub dx: i32,
}

#[derive(Deserialize, JsonSchema)]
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
    #[schemars(description = "If true, also attach the PNG inline as MCP image content (useful when client has no file-read tool).")]
    pub inline_image: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayTabsArgs {
    #[serde(default = "default_tab_action")]
    #[schemars(description = "Tab action: 'list' (default), 'navigate', 'new', 'switch', or 'close'.")]
    pub action: String,
    #[serde(default)]
    #[schemars(description = "Tab target_id from action='list' or 'new' (used for 'switch' and 'close').")]
    pub target_id: String,
    #[serde(default)]
    #[schemars(description = "URL for 'navigate' or 'new' (e.g. 'https://example.com').")]
    pub url: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayTypeArgs {
    #[schemars(description = "Text to type into the currently focused control (supports ASCII and Unicode).")]
    pub text: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayKeyArgs {
    #[schemars(
        description = "Key name or shortcut, e.g. 'Return', 'Escape', 'Tab', 'BackSpace', 'Up', 'Down', 'ctrl+c', 'ctrl+v', 'ctrl+a', 'ctrl+l', 'alt+F4'."
    )]
    pub combo: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayClickArgs {
    #[serde(default)]
    #[schemars(description = "X pixel coordinate (0..width). Omit to click current pointer location.")]
    pub x: Option<i32>,
    #[serde(default)]
    #[schemars(description = "Y pixel coordinate (0..height). Omit to click current pointer location.")]
    pub y: Option<i32>,
    #[serde(default = "default_button_left")]
    #[schemars(description = "Mouse button: 'left' (default), 'right', or 'middle'.")]
    pub button: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayMoveArgs {
    #[schemars(description = "Target X pixel coordinate (0..width).")]
    pub x: i32,
    #[schemars(description = "Target Y pixel coordinate (0..height).")]
    pub y: i32,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayDragArgs {
    #[schemars(description = "Start X pixel coordinate (0..width).")]
    pub x1: i32,
    #[schemars(description = "Start Y pixel coordinate (0..height).")]
    pub y1: i32,
    #[schemars(description = "End X pixel coordinate (0..width).")]
    pub x2: i32,
    #[schemars(description = "End Y pixel coordinate (0..height).")]
    pub y2: i32,
    #[serde(default = "default_button_left")]
    #[schemars(description = "Mouse button: 'left' (default), 'right', or 'middle'.")]
    pub button: String,
    #[serde(default = "default_steps_12")]
    #[schemars(description = "Interpolation steps along the drag path (default 12, range 2..60).")]
    pub steps: usize,
}

#[derive(Deserialize, JsonSchema)]
pub struct BatchStep {
    #[schemars(
        description = "Step action: 'click', 'move', 'drag', 'stroke', 'clicks', 'down', 'up', 'type', 'key', 'wait', or 'insta_click'."
    )]
    pub action: String,
    #[serde(default)]
    #[schemars(description = "X coordinate for 'click', 'move', 'down', 'up', or 'drag' start.")]
    pub x: Option<i32>,
    #[serde(default)]
    #[schemars(description = "Y coordinate for 'click', 'move', 'down', 'up', or 'drag' start.")]
    pub y: Option<i32>,
    #[serde(default)]
    #[schemars(description = "End X coordinate for 'drag'.")]
    pub x2: Option<i32>,
    #[serde(default)]
    #[schemars(description = "End Y coordinate for 'drag'.")]
    pub y2: Option<i32>,
    #[serde(default)]
    #[schemars(description = "List of [x, y] points for 'clicks' (multi-point stamp) or 'stroke' (dragged polyline).")]
    pub points: Option<Vec<[i32; 2]>>,
    #[serde(default)]
    #[schemars(description = "Close 'stroke' polyline back to its first point.")]
    pub close: Option<bool>,
    #[serde(default)]
    #[schemars(description = "Interpolation steps per segment for 'drag' or 'stroke' (default 10).")]
    pub steps: Option<usize>,
    #[serde(default)]
    #[schemars(description = "Button for pointer actions: 'left', 'right', or 'middle'.")]
    pub button: Option<String>,
    #[serde(default)]
    #[schemars(description = "Text for 'type' or 'insta_click'.")]
    pub text: Option<String>,
    #[serde(default)]
    #[schemars(description = "Key or combo for 'key' (e.g. 'Return', 'ctrl+l').")]
    pub combo: Option<String>,
    #[serde(default)]
    #[schemars(description = "Sleep seconds for 'wait' (default 0.2).")]
    pub duration: Option<f64>,
    #[serde(default)]
    #[schemars(description = "Target app for 'insta_click'.")]
    pub app: Option<String>,
    #[serde(default)]
    #[schemars(description = "Target element name for 'insta_click'.")]
    pub name: Option<String>,
    #[serde(default)]
    #[schemars(description = "Sub-action for 'insta_click': 'click', 'double_click', 'set_text', 'type'.")]
    pub click_action: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayBatchArgs {
    #[schemars(description = "Ordered list of sequential automation steps.")]
    pub steps: Vec<BatchStep>,
    #[serde(default)]
    #[schemars(description = "Skip pointer glide animation and use minimal inter-step delay (10ms) for high-throughput batches.")]
    pub fast: bool,
    #[serde(default = "default_true")]
    #[schemars(description = "Return compact summary (total/succeeded/failures only) to save tokens (default true).")]
    pub compact: bool,
}

fn normalize_control_action(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "take" | "lock" | "acquire" | "on" | "start" | "engage" => "take",
        "release" | "unlock" | "done" | "off" | "user" | "stop" => "release",
        "" | "status" | "get" | "check" => "status",
        _ => "invalid",
    }
}

fn normalize_window_action(raw: &str) -> String {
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

fn normalize_tab_action(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "list" | "get" | "tabs" => "list".to_string(),
        "new" | "open" | "create" | "add" | "new_tab" => "new".to_string(),
        "navigate" | "goto" | "visit" | "load" | "open_url" | "go" => "navigate".to_string(),
        "switch" | "select" | "activate" | "focus" => "switch".to_string(),
        "close" | "remove" | "kill" | "delete" => "close".to_string(),
        other => other.to_string(),
    }
}

fn normalize_url(raw: &str) -> String {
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

fn normalize_click_action(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "" | "click" | "press" | "tap" | "left_click" => "click",
        "double_click" | "doubleclick" | "dblclick" | "double" => "double_click",
        "set_text" | "fill" | "replace" | "enter_text" | "input" | "set" => "set_text",
        "type" | "append" | "write" => "type",
        _ => "invalid",
    }
}

fn normalize_key_combo(raw: &str) -> String {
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

fn compact_app_entry(app: &DesktopEntry) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_string(), json!(app.id));
    obj.insert("name".to_string(), json!(app.name));
    obj.insert("exec".to_string(), json!(app.exec));
    obj.insert("command".to_string(), json!(app.command));
    if !app.categories.is_empty() {
        obj.insert("categories".to_string(), json!(app.categories));
    }
    if !app.comment.is_empty() {
        obj.insert("comment".to_string(), json!(app.comment));
    }
    Value::Object(obj)
}

fn not_running_err(action: &str) -> Value {
    json!({
        "ok": false,
        "error": format!("Display is not running (cannot run {action})"),
        "hint": "Call display_start() or display_launch(command=\"...\") first.",
    })
}

fn active_socket() -> Option<String> {
    let st = display_status();
    if st.get("running").and_then(Value::as_bool) == Some(true) {
        st.get("socket").and_then(Value::as_str).map(ToString::to_string)
    } else {
        None
    }
}

fn load_dock_config() -> Vec<DesktopEntry> {
    let cfg = dock_config_file();
    if cfg.exists() {
        if let Ok(raw) = fs::read_to_string(&cfg) {
            if let Ok(parsed) = serde_json::from_str::<Vec<DesktopEntry>>(&raw) {
                return parsed;
            }
        }
    }
    Vec::new()
}

fn wait_cdp_port_ready(port: u16) {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    for _ in 0..10 {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(80)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[derive(Clone)]
pub struct AmiceServer {
    inspector: Arc<UnifiedInspector>,
    tool_router: ToolRouter<Self>,
}

impl AmiceServer {
    pub fn new() -> Self {
        Self {
            inspector: Arc::new(UnifiedInspector::new()),
            tool_router: Self::tool_router(),
        }
    }

    async fn wait_launched_window(
        &self,
        launched_app: &str,
        before_ids: &HashSet<i64>,
        cdp_port: Option<u64>,
    ) -> Option<Value> {
        let needle = launched_app.to_lowercase();
        let mut found = None;
        for _ in 0..24 {
            let snap = list_windows_async(None).await;
            if let Some(wins) = snap.get("windows").and_then(Value::as_array) {
                let candidate = wins
                    .iter()
                    .find(|w| {
                        let id = w.get("id").and_then(Value::as_i64).unwrap_or(-1);
                        let sz = w
                            .get("client_size")
                            .and_then(Value::as_array)
                            .and_then(|a| a.first())
                            .and_then(Value::as_i64)
                            .unwrap_or(0);
                        sz > 0 && !before_ids.contains(&id)
                    })
                    .or_else(|| {
                        wins.iter().find(|w| {
                            let sz = w
                                .get("client_size")
                                .and_then(Value::as_array)
                                .and_then(|a| a.first())
                                .and_then(Value::as_i64)
                                .unwrap_or(0);
                            let app_s = w.get("app").and_then(Value::as_str).unwrap_or("").to_lowercase();
                            let id_s = w.get("app_id").and_then(Value::as_str).unwrap_or("").to_lowercase();
                            sz > 0 && !needle.is_empty() && (app_s.contains(&needle) || id_s.contains(&needle))
                        })
                    });
                if let Some(w) = candidate {
                    found = Some(w.clone());
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        if let Some(port) = cdp_port.and_then(|p| u16::try_from(p).ok()) {
            tokio::task::spawn_blocking(move || wait_cdp_port_ready(port)).await.ok();
        }
        found
    }

    async fn launch_and_wait(&self, command: &str) -> Value {
        let trimmed = command.trim();
        let is_shell = trimmed.is_empty()
            || matches!(trimmed, "shell" | "amice" | "default" | "desktop" | "amice-desk");

        let before_ids: HashSet<i64> = list_windows_async(None)
            .await
            .get("windows")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|w| w.get("id").and_then(Value::as_i64))
                    .collect()
            })
            .unwrap_or_default();

        let mut res = launch_app(command);
        if res.get("ok").and_then(Value::as_bool) != Some(true) {
            let suggestions: Vec<Value> = search_applications(trimmed, "", 5, false)
                .iter()
                .map(compact_app_entry)
                .collect();
            if let Some(obj) = res.as_object_mut() {
                if !suggestions.is_empty() {
                    obj.insert("suggestions".to_string(), Value::Array(suggestions));
                }
                obj.insert(
                    "hint".to_string(),
                    json!("Call display_search(query=\"...\") to find an exact installed app."),
                );
            }
            return res;
        }

        if is_shell {
            return res;
        }

        let app_name = res.get("app").and_then(Value::as_str).unwrap_or("").to_string();
        let cdp_port = res.get("debug_port").and_then(Value::as_u64);
        let ready_win = self.wait_launched_window(&app_name, &before_ids, cdp_port).await;
        if let Some(obj) = res.as_object_mut() {
            obj.insert("ready".to_string(), json!(ready_win.is_some()));
            if let Some(w) = ready_win {
                obj.insert("window".to_string(), w);
            } else {
                obj.insert(
                    "hint".to_string(),
                    json!("Window did not map yet; call display_windows() in a moment."),
                );
            }
        }
        res
    }

    async fn run_insta_click_inner(
        &self,
        app: &str,
        name: &str,
        action: &str,
        text: &str,
        submit: bool,
        nth: usize,
    ) -> Value {
        let Some(sock) = active_socket() else {
            return not_running_err("display_insta_click");
        };
        let norm_act = normalize_click_action(action);
        if norm_act == "invalid" {
            return json!({
                "ok": false,
                "error": format!("Unknown action '{action}'"),
                "hint": "Use one of: 'click', 'double_click', 'set_text', 'type'.",
            });
        }

        let app_opt = (!app.is_empty()).then_some(app);
        let ctx = self
            .inspector
            .inspect_with_context(app_opt, true, false, Some(name), None, false)
            .await;

        if ctx.get("minimized").and_then(Value::as_bool) == Some(true) {
            return json!({
                "ok": false,
                "minimized": true,
                "window": ctx.get("window").cloned().unwrap_or(Value::Null),
                "error": ctx.get("warning").and_then(Value::as_str).unwrap_or("Target window is minimized"),
                "hint": "Call display_window(action=\"unminimize\") first.",
            });
        }

        let matches = ctx
            .get("elements")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if matches.is_empty() {
            let preview_ctx = self
                .inspector
                .inspect_with_context(app_opt, true, true, None, None, false)
                .await;
            let available: Vec<Value> = preview_ctx
                .get("elements")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .take(12)
                        .filter_map(|el| {
                            let ename = el.get("name").and_then(Value::as_str).filter(|s| !s.is_empty())?;
                            let erole = el.get("role").and_then(Value::as_str).unwrap_or("");
                            Some(json!({"name": ename, "role": erole, "center": el.get("center")}))
                        })
                        .collect()
                })
                .unwrap_or_default();
            return json!({
                "ok": false,
                "error": format!("Element '{name}' not found"),
                "window": ctx.get("window").cloned().unwrap_or(Value::Null),
                "available_elements": available,
                "hint": "Pick one of 'available_elements', call display_elements(query=\"...\"), or click coordinates via display_click(x, y).",
            });
        }

        let idx = nth.min(matches.len() - 1);
        let mut target = matches[idx].clone();

        if target.get("in_viewport").and_then(Value::as_bool) == Some(false) {
            let _ = self.inspector.scroll_into_view(&mut target, app_opt).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let Some(center) = target.get("center").and_then(Value::as_array) else {
            return json!({"ok": false, "error": "Target element missing center coordinate"});
        };
        if center.len() != 2 {
            return json!({"ok": false, "error": "Target element has malformed center"});
        }
        let cx = center[0].as_i64().unwrap_or(0) as i32;
        let cy = center[1].as_i64().unwrap_or(0) as i32;

        let res = match norm_act {
            "click" => pointer_click("left", Some(cx), Some(cy), Some(sock.as_str())),
            "double_click" => pointer_double_click(Some(cx), Some(cy), Some(sock.as_str())),
            "set_text" => {
                let mut r = pointer_click("left", Some(cx), Some(cy), Some(sock.as_str()));
                if r.is_ok() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    r = keyboard_key_combo("ctrl+a", Some(sock.as_str()));
                }
                if r.is_ok() {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    r = keyboard_key_combo("BackSpace", Some(sock.as_str()));
                }
                if r.is_ok() && !text.is_empty() {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    r = keyboard_type_text(text, Some(sock.as_str()));
                }
                if r.is_ok() && submit {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    r = keyboard_key_combo("Return", Some(sock.as_str()));
                }
                r
            }
            "type" => {
                let mut r = pointer_click("left", Some(cx), Some(cy), Some(sock.as_str()));
                if r.is_ok() && !text.is_empty() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    r = keyboard_type_text(text, Some(sock.as_str()));
                }
                if r.is_ok() && submit {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    r = keyboard_key_combo("Return", Some(sock.as_str()));
                }
                r
            }
            _ => Err("Invalid action".to_string()),
        };

        if let Err(e) = res {
            return json!({"ok": false, "error": e});
        }
        tokio::time::sleep(Duration::from_millis(60)).await;

        json!({
            "ok": true,
            "target": target.get("name").cloned().unwrap_or(json!("")),
            "role": target.get("role").cloned().unwrap_or(json!("")),
            "action": norm_act,
            "clicked_at": [cx, cy],
        })
    }

    async fn run_search_inner(&self, args: DisplaySearchArgs) -> Value {
        let all_apps = get_installed_applications(args.refresh);
        let limit = args.limit.clamp(1, 200);
        let matches = search_applications(&args.query, &args.category, limit, args.refresh);
        let compact: Vec<Value> = matches.iter().map(compact_app_entry).collect();
        let first_exec = matches.first().map(|a| (a.exec.clone(), a.name.clone()));

        let mut res = json!({
            "ok": true,
            "query": args.query,
            "count": compact.len(),
            "total_installed": all_apps.len(),
            "applications": compact,
        });
        if args.launch_first {
            if let Some((exec_cmd, name)) = first_exec {
                let launch_res = self.launch_and_wait(&exec_cmd).await;
                if let Some(obj) = res.as_object_mut() {
                    obj.insert("launched".to_string(), launch_res);
                    obj.insert("launched_app".to_string(), json!(name));
                }
            } else if let Some(obj) = res.as_object_mut() {
                obj.insert("launched".to_string(), json!({"ok": false, "error": "No matching app found"}));
                obj.insert("hint".to_string(), json!("Try a shorter keyword or display_applist()."));
            }
        }
        res
    }

    async fn exec_batch_step(&self, act: &str, step: BatchStep, glide: bool, sock: &str) -> Value {
        let btn = step.button.as_deref().unwrap_or("left");
        match act {
            "click" => batch_status("click", pointer_click_with(btn, step.x, step.y, glide, Some(sock))),
            "move" => batch_status(
                "move",
                pointer_move_with(step.x.unwrap_or(0), step.y.unwrap_or(0), glide, Some(sock)),
            ),
            "down" | "button_down" => {
                batch_status(act, pointer_button(btn, true, step.x, step.y, glide, Some(sock)))
            }
            "up" | "button_up" => {
                batch_status(act, pointer_button(btn, false, step.x, step.y, glide, Some(sock)))
            }
            "drag" => {
                let (Some(x1), Some(y1), Some(x2), Some(y2)) = (step.x, step.y, step.x2, step.y2) else {
                    return json!({"action": "drag", "ok": false, "error": "Missing x, y, x2, or y2"});
                };
                let steps = step.steps.unwrap_or(10);
                batch_status("drag", pointer_drag(btn, x1, y1, x2, y2, steps, glide, Some(sock)))
            }
            "stroke" => {
                let pts = step.points.unwrap_or_default();
                let close = step.close.unwrap_or(false);
                let steps = step.steps.unwrap_or(10);
                batch_status("stroke", pointer_stroke(btn, &pts, close, steps, glide, Some(sock)))
            }
            "clicks" => {
                let pts = step.points.unwrap_or_default();
                if pts.is_empty() {
                    return json!({"action": "clicks", "ok": false, "error": "Empty points list"});
                }
                let pause = if glide { 35 } else { 10 };
                let mut res = Ok(());
                for (i, [px, py]) in pts.iter().enumerate() {
                    if let Err(e) = pointer_click_with(btn, Some(*px), Some(*py), glide, Some(sock)) {
                        res = Err(e);
                        break;
                    }
                    if i + 1 < pts.len() {
                        tokio::time::sleep(Duration::from_millis(pause)).await;
                    }
                }
                batch_status("clicks", res)
            }
            "type" => batch_status(
                "type",
                keyboard_type_text(step.text.as_deref().unwrap_or(""), Some(sock)),
            ),
            "key" => {
                let combo = normalize_key_combo(step.combo.as_deref().unwrap_or(""));
                match keyboard_key_combo(&combo, Some(sock)) {
                    Ok(()) => json!({"action": "key", "ok": true, "combo": combo}),
                    Err(e) => json!({"action": "key", "ok": false, "error": e}),
                }
            }
            "wait" => {
                let secs = step.duration.unwrap_or(0.2).clamp(0.0, 10.0);
                tokio::time::sleep(Duration::from_secs_f64(secs)).await;
                json!({"action": "wait", "ok": true})
            }
            "insta_click" => {
                let r = self
                    .run_insta_click_inner(
                        step.app.as_deref().unwrap_or(""),
                        step.name.as_deref().unwrap_or(""),
                        step.click_action.as_deref().unwrap_or("click"),
                        step.text.as_deref().unwrap_or(""),
                        false,
                        0,
                    )
                    .await;
                let ok = r.get("ok").and_then(Value::as_bool).unwrap_or(false);
                json!({"action": "insta_click", "ok": ok, "result": r})
            }
            other => json!({
                "action": other,
                "ok": false,
                "error": "Unknown step action",
                "hint": "Valid steps: click, move, drag, stroke, clicks, down, up, type, key, wait, insta_click.",
            }),
        }
    }
}

fn batch_status(action: &str, res: Result<(), String>) -> Value {
    match res {
        Ok(()) => json!({"action": action, "ok": true}),
        Err(e) => json!({"action": action, "ok": false, "error": e}),
    }
}

fn format_batch_reply(
    total: usize,
    succeeded: usize,
    failures: Vec<Value>,
    results: Vec<Value>,
    compact: bool,
) -> Value {
    let all_ok = failures.is_empty();
    if compact {
        let mut out = json!({
            "ok": all_ok,
            "total": total,
            "succeeded": succeeded,
        });
        if !all_ok {
            out["failed"] = Value::Array(failures);
        }
        return out;
    }
    json!({
        "ok": all_ok,
        "total": total,
        "succeeded": succeeded,
        "results": results,
    })
}

#[tool_router]
impl AmiceServer {
    #[tool(description = "Get display status (running, compositor, socket, active window summary, agent_control mode).")]
    async fn display_status(&self) -> String {
        display_status_with_windows().to_string()
    }

    #[tool(description = "List all open windows with id, app, title, state (activated/minimized/maximized/occluded), and [x, y, w, h] bbox.")]
    async fn display_windows(&self) -> String {
        list_windows_async(None).await.to_string()
    }

    #[tool(description = "Control window state: focus, minimize, unminimize, maximize, unmaximize, restore, fullscreen, close, or minimize_all.")]
    async fn display_window(&self, Parameters(args): Parameters<DisplayWindowArgs>) -> String {
        let act = normalize_window_action(&args.action);
        let numeric_window = args
            .window_id
            .or_else(|| args.window.trim().parse::<i64>().ok());
        let window_query = (numeric_window.is_none() && !args.window.trim().is_empty())
            .then_some(args.window.trim());
        let app_query = (!args.app.trim().is_empty()).then_some(args.app.trim());
        window_action_async(&act, window_query, numeric_window, app_query, None)
            .await
            .to_string()
    }

    #[tool(description = "Search installed desktop apps by name/keyword/category, optionally launching the top match (launch_first=true).")]
    async fn display_search(&self, Parameters(args): Parameters<DisplaySearchArgs>) -> String {
        self.run_search_inner(args).await.to_string()
    }

    #[tool(description = "Start the nested display session (leave command empty for the Desktop Shell).")]
    async fn display_start(&self, Parameters(args): Parameters<DisplayStartArgs>) -> String {
        let cmd = parse_command(&args.command);
        display_start_inner(Some(cmd), None).to_string()
    }

    #[tool(description = "Lock ('take'), unlock ('release'), or check ('status') agent control mode on the display.")]
    async fn display_control(&self, Parameters(args): Parameters<DisplayControlArgs>) -> String {
        let act = normalize_control_action(&args.action);
        if act == "invalid" {
            return json!({
                "ok": false,
                "error": format!("Unknown control action '{}'", args.action),
                "hint": "Use 'take', 'release', or 'status'.",
            })
            .to_string();
        }
        crate::client::ctl_agent_control(act).to_string()
    }

    #[tool(description = "Launch an app by name, desktop ID, or command (starts display if needed and waits until its window is ready).")]
    async fn display_launch(&self, Parameters(args): Parameters<DisplayLaunchArgs>) -> String {
        crate::client::engage_agent_control();
        self.launch_and_wait(&args.command).await.to_string()
    }

    #[tool(description = "Stop the nested display session and close all sandboxed apps.")]
    async fn display_stop(&self) -> String {
        display_stop_inner().to_string()
    }

    #[tool(description = "List, launch, pin ('add'), or unpin ('remove') apps on the desktop dock.")]
    async fn display_dock(&self, Parameters(args): Parameters<DisplayDockArgs>) -> String {
        let mut items = load_dock_config();
        let cfg_path = dock_config_file();
        let act = args.action.trim().to_ascii_lowercase();

        let val = if act == "list" && args.launch.is_empty() && args.add.is_empty() && args.remove.is_empty() {
            let win_snap = list_windows_async(None).await;
            let running_windows = win_snap
                .get("windows")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let compact_dock: Vec<Value> = items.iter().map(compact_app_entry).collect();
            json!({
                "ok": true,
                "count": compact_dock.len(),
                "dock": compact_dock,
                "running_windows": running_windows,
                "running_count": running_windows.len(),
                "has_app_grid_button": true,
            })
        } else if act == "launch" || !args.launch.is_empty() {
            let target = args.launch.trim().to_lowercase();
            let matched = items
                .iter()
                .find(|it| {
                    it.name.to_lowercase().contains(&target) || it.id.eq_ignore_ascii_case(&target)
                })
                .cloned()
                .or_else(|| search_applications(&target, "", 1, false).into_iter().next());
            match matched {
                Some(m) => {
                    crate::client::engage_agent_control();
                    self.launch_and_wait(&m.exec).await
                }
                None => json!({
                    "ok": false,
                    "error": format!("Application '{}' not found in dock or catalog", args.launch),
                    "hint": "Call display_search(query=\"...\") to find the app name.",
                }),
            }
        } else if act == "add" || !args.add.is_empty() {
            let target = args.add.trim();
            if target.is_empty() {
                json!({"ok": false, "error": "Specify 'add' application name to pin"})
            } else if let Some(new_app) = search_applications(target, "", 1, false).into_iter().next() {
                let name = new_app.name.clone();
                if !items.iter().any(|it| it.id == new_app.id) {
                    items.push(new_app);
                    if let Ok(text) = serde_json::to_string_pretty(&items) {
                        let _ = fs::write(&cfg_path, text);
                    }
                }
                json!({"ok": true, "pinned": name, "dock_count": items.len()})
            } else {
                json!({"ok": false, "error": format!("Cannot find application '{target}' to pin")})
            }
        } else if act == "remove" || !args.remove.is_empty() {
            let target = args.remove.trim();
            if target.is_empty() {
                json!({"ok": false, "error": "Specify 'remove' application name to unpin"})
            } else {
                let tgt = target.to_lowercase();
                let filtered: Vec<DesktopEntry> = items
                    .into_iter()
                    .filter(|it| it.name.to_lowercase() != tgt && it.id.to_lowercase() != tgt)
                    .collect();
                if let Ok(text) = serde_json::to_string_pretty(&filtered) {
                    let _ = fs::write(&cfg_path, text);
                }
                json!({"ok": true, "removed": target, "dock_count": filtered.len()})
            }
        } else {
            json!({
                "ok": false,
                "error": format!("Unknown dock action '{}'", args.action),
                "hint": "Use action='list', 'launch', 'add', or 'remove'.",
            })
        };
        val.to_string()
    }

    #[tool(description = "List apps available in the Desktop App Grid, optionally filtered by category or query.")]
    async fn display_applist(&self, Parameters(args): Parameters<DisplayApplistArgs>) -> String {
        let limit = args.limit.clamp(1, 200);
        if args.query.is_empty() && args.category.is_empty() {
            let all = get_installed_applications(false);
            let total = all.len();
            let slice: Vec<Value> = all.iter().take(limit).map(compact_app_entry).collect();
            json!({
                "ok": true,
                "count": total,
                "applications": slice,
            })
            .to_string()
        } else {
            let matches = search_applications(&args.query, &args.category, limit, false);
            let compact: Vec<Value> = matches.iter().map(compact_app_entry).collect();
            json!({
                "ok": true,
                "query": args.query,
                "category": args.category,
                "count": compact.len(),
                "applications": compact,
            })
            .to_string()
        }
    }

    #[tool(description = "List visible UI elements (name, role, [x, y] center, colors) of the active window or desktop shell. Use before clicking.")]
    async fn display_elements(&self, Parameters(args): Parameters<DisplayElementsArgs>) -> String {
        let query = (!args.query.trim().is_empty()).then_some(args.query.trim());
        let role = (!args.role.trim().is_empty()).then_some(args.role.trim());
        let mut ctx = self
            .inspector
            .inspect_with_context(
                (!args.app.is_empty()).then_some(args.app.as_str()),
                true,
                args.in_viewport_only,
                query,
                role,
                args.include_colors,
            )
            .await;

        let all_elements = ctx
            .get("elements")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let total = all_elements.len();
        let limit = args.limit.clamp(1, 200);
        let limited: Vec<Value> = all_elements.into_iter().take(limit).collect();

        let mut res = serde_json::Map::new();
        res.insert("ok".to_string(), json!(true));
        res.insert("count".to_string(), json!(total));
        res.insert("returned".to_string(), json!(limited.len()));
        res.insert("elements".to_string(), Value::Array(limited));
        res.insert("window".to_string(), ctx.get("window").cloned().unwrap_or(Value::Null));
        res.insert(
            "active_window".to_string(),
            ctx.get("active_window").cloned().unwrap_or(Value::Null),
        );
        if args.include_colors {
            if let Some(lc) = ctx.as_object_mut().and_then(|m| m.remove("layout_colors")) {
                res.insert("layout_colors".to_string(), lc);
            }
        }
        if ctx.get("minimized").and_then(Value::as_bool) == Some(true) {
            res.insert("minimized".to_string(), json!(true));
            res.insert(
                "warning".to_string(),
                ctx.get("warning").cloned().unwrap_or(Value::Null),
            );
            res.insert(
                "hint".to_string(),
                json!("Target window is minimized; call display_window(action=\"unminimize\")."),
            );
        } else if total == 0 {
            let hint = if query.is_some() || role.is_some() {
                "No elements matched query/role filters; omit query and role to list active window elements, or interact directly with the focused window."
            } else {
                "No AT-SPI elements exposed for this window; use display_screenshot (with crop/max_width) and display_click/display_drag."
            };
            res.insert("hint".to_string(), json!(hint));
        }
        Value::Object(res).to_string()
    }

    #[tool(description = "Find a UI element by its visible name/label and click, double-click, or type into it (auto-scrolls if needed).")]
    async fn display_insta_click(&self, Parameters(args): Parameters<DisplayInstaClickArgs>) -> String {
        self.run_insta_click_inner(
            &args.app,
            &args.name,
            &args.action,
            &args.text,
            args.submit,
            args.nth,
        )
        .await
        .to_string()
    }

    #[tool(description = "Scroll the mouse wheel vertically (dy: +down / -up) or horizontally (dx).")]
    async fn display_scroll(&self, Parameters(args): Parameters<DisplayScrollArgs>) -> String {
        let Some(sock) = active_socket() else {
            return not_running_err("display_scroll").to_string();
        };
        match pointer_scroll(args.dy, args.dx, Some(sock.as_str())) {
            Ok(()) => json!({"ok": true, "scrolled": {"dy": args.dy, "dx": args.dx}}).to_string(),
            Err(e) => json!({"ok": false, "error": e}).to_string(),
        }
    }

    #[tool(description = "Save a PNG screenshot of the display (supports optional crop=[x,y,w,h], max_width downscaling, and inline_image=true).")]
    async fn display_screenshot(&self, Parameters(args): Parameters<DisplayScreenshotArgs>) -> CallToolResult {
        let Some(sock) = active_socket() else {
            return CallToolResult::error(vec![ContentBlock::text(
                not_running_err("display_screenshot").to_string(),
            )]);
        };
        let target_path = if args.output_path.is_empty() {
            logs_dir().join("screenshot.png")
        } else {
            PathBuf::from(&args.output_path)
        };
        match capture_png_file_opts(&target_path, args.crop, args.max_width, Some(sock.as_str())) {
            Ok(meta) => {
                let mut blocks = vec![ContentBlock::text(meta.to_string())];
                if args.inline_image {
                    if let Ok(bytes) = fs::read(&target_path) {
                        blocks.push(ContentBlock::image(B64.encode(bytes), "image/png"));
                    }
                }
                CallToolResult::success(blocks)
            }
            Err(e) => CallToolResult::error(vec![ContentBlock::text(
                json!({"ok": false, "error": format!("Screenshot failed: {e}")}).to_string(),
            )]),
        }
    }

    #[tool(description = "Control browser tabs via CDP: list open tabs, navigate to a URL, open a new tab, switch tabs, or close a tab.")]
    async fn display_tabs(&self, Parameters(args): Parameters<DisplayTabsArgs>) -> String {
        let act = normalize_tab_action(&args.action);
        match act.as_str() {
            "list" => json!({"ok": true, "tabs": self.inspector.list_tabs().await}),
            "switch" => {
                if args.target_id.trim().is_empty() {
                    return json!({
                        "ok": false,
                        "error": "Missing target_id for tab switch",
                        "tabs": self.inspector.list_tabs().await,
                        "hint": "Pass a tab 'id' from 'tabs' as target_id.",
                    })
                    .to_string();
                }
                crate::client::engage_agent_control();
                let ok = self.inspector.switch_tab(args.target_id.trim()).await;
                json!({"ok": ok, "target_id": args.target_id.trim()})
            }
            "new" => {
                crate::client::engage_agent_control();
                let url = normalize_url(&args.url);
                let tab = self.inspector.new_tab(&url).await;
                tokio::time::sleep(Duration::from_millis(120)).await;
                json!({"ok": !tab.is_null(), "tab": tab, "url": url})
            }
            "close" => {
                crate::client::engage_agent_control();
                let ok = self
                    .inspector
                    .close_tab((!args.target_id.trim().is_empty()).then_some(args.target_id.trim()))
                    .await;
                json!({"ok": ok, "target_id": args.target_id.trim()})
            }
            "navigate" => {
                if args.url.trim().is_empty() {
                    json!({
                        "ok": false,
                        "error": "Missing url argument",
                        "hint": "Provide url='https://example.com'.",
                    })
                } else {
                    crate::client::engage_agent_control();
                    let url = normalize_url(&args.url);
                    let ok = self.inspector.navigate(&url).await;
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    let mut out = json!({"ok": ok, "navigated_to": url});
                    if !ok {
                        out["error"] = json!("No CDP browser tab available");
                        out["tabs"] = json!(self.inspector.list_tabs().await);
                        out["hint"] = json!(
                            "display_tabs only supports CDP browsers (Chromium/Chrome/Brave). For Firefox or non-CDP browsers, use display_key('ctrl+l'), display_type(url_or_query), and display_key('Return')."
                        );
                    }
                    out
                }
            }
            other => json!({
                "ok": false,
                "error": format!("Unknown tab action '{other}'"),
                "hint": "Use action='list', 'navigate', 'new', 'switch', or 'close'.",
            }),
        }
        .to_string()
    }

    #[tool(description = "Type text into whichever input field currently has focus.")]
    async fn display_type(&self, Parameters(args): Parameters<DisplayTypeArgs>) -> String {
        let Some(sock) = active_socket() else {
            return not_running_err("display_type").to_string();
        };
        if args.text.is_empty() {
            return json!({"ok": false, "error": "Empty text", "hint": "Provide non-empty text to type."})
                .to_string();
        }
        match keyboard_type_text(&args.text, Some(sock.as_str())) {
            Ok(()) => {
                tokio::time::sleep(Duration::from_millis(40)).await;
                json!({"ok": true, "typed": args.text}).to_string()
            }
            Err(e) => json!({"ok": false, "error": e}).to_string(),
        }
    }

    #[tool(description = "Press a key or keyboard shortcut (e.g. 'Return', 'Escape', 'Tab', 'ctrl+c', 'ctrl+l').")]
    async fn display_key(&self, Parameters(args): Parameters<DisplayKeyArgs>) -> String {
        let Some(sock) = active_socket() else {
            return not_running_err("display_key").to_string();
        };
        let normalized = normalize_key_combo(&args.combo);
        if normalized.is_empty() {
            return json!({"ok": false, "error": "Empty key combo"}).to_string();
        }
        match keyboard_key_combo(&normalized, Some(sock.as_str())) {
            Ok(()) => {
                tokio::time::sleep(Duration::from_millis(60)).await;
                json!({"ok": true, "combo": normalized}).to_string()
            }
            Err(e) => json!({
                "ok": false,
                "error": e,
                "hint": "Use key names like 'Return', 'Escape', 'Tab', 'BackSpace', 'Up', 'Down', or combos like 'ctrl+c'.",
            })
            .to_string(),
        }
    }

    #[tool(description = "Click the mouse button ('left', 'right', or 'middle') at pixel (x, y) or current position.")]
    async fn display_click(&self, Parameters(args): Parameters<DisplayClickArgs>) -> String {
        let Some(sock) = active_socket() else {
            return not_running_err("display_click").to_string();
        };
        match pointer_click_with(&args.button, args.x, args.y, true, Some(sock.as_str())) {
            Ok(()) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
                json!({"ok": true, "clicked": [args.x, args.y], "button": args.button}).to_string()
            }
            Err(e) => json!({"ok": false, "error": e}).to_string(),
        }
    }

    #[tool(description = "Press, drag smoothly from (x1, y1) to (x2, y2), and release a mouse button (ideal for painting, sliders, selection, or window drags).")]
    async fn display_drag(&self, Parameters(args): Parameters<DisplayDragArgs>) -> String {
        let Some(sock) = active_socket() else {
            return not_running_err("display_drag").to_string();
        };
        match pointer_drag(
            &args.button,
            args.x1,
            args.y1,
            args.x2,
            args.y2,
            args.steps,
            true,
            Some(sock.as_str()),
        ) {
            Ok(()) => json!({
                "ok": true,
                "dragged": [[args.x1, args.y1], [args.x2, args.y2]],
                "button": args.button,
            })
            .to_string(),
            Err(e) => json!({"ok": false, "error": e}).to_string(),
        }
    }

    #[tool(description = "Move the cursor smoothly to pixel coordinates (x, y).")]
    async fn display_move(&self, Parameters(args): Parameters<DisplayMoveArgs>) -> String {
        let Some(sock) = active_socket() else {
            return not_running_err("display_move").to_string();
        };
        match pointer_move_with(args.x, args.y, true, Some(sock.as_str())) {
            Ok(()) => json!({"ok": true, "moved_to": [args.x, args.y]}).to_string(),
            Err(e) => json!({"ok": false, "error": e}).to_string(),
        }
    }

    #[tool(description = "Run multiple UI steps in one call ('click', 'move', 'drag', 'stroke', 'clicks', 'down', 'up', 'type', 'key', 'wait', 'insta_click') with optional fast=true & compact=true.")]
    async fn display_batch(&self, Parameters(args): Parameters<DisplayBatchArgs>) -> String {
        let Some(sock) = active_socket() else {
            return not_running_err("display_batch").to_string();
        };
        let glide = !args.fast;
        let pause_ms = if args.fast { 10 } else { 40 };
        let total = args.steps.len();
        let mut results = Vec::with_capacity(if args.compact { 0 } else { total });
        let mut failures = Vec::new();
        let mut succeeded = 0usize;

        for (idx, step) in args.steps.into_iter().enumerate() {
            let act = step.action.trim().to_ascii_lowercase();
            let entry = self.exec_batch_step(&act, step, glide, &sock).await;
            let is_ok = entry.get("ok").and_then(Value::as_bool).unwrap_or(false);
            if is_ok {
                succeeded += 1;
            } else {
                let mut fail = entry.clone();
                if let Some(obj) = fail.as_object_mut() {
                    obj.insert("step".to_string(), json!(idx));
                }
                failures.push(fail);
            }
            if !args.compact {
                results.push(entry);
            }
            if idx + 1 < total {
                tokio::time::sleep(Duration::from_millis(pause_ms)).await;
            }
        }
        format_batch_reply(total, succeeded, failures, results, args.compact).to_string()
    }

    #[tool(description = "Inspect active display diagnostics: socket, compositor PID, debug protocol/ports, and open windows.")]
    async fn display_debug(&self) -> String {
        let st = display_status();
        if st.get("running").and_then(Value::as_bool) != Some(true) {
            return json!({
                "ok": true,
                "running": false,
                "hint": "Call display_start() to launch the display.",
            })
            .to_string();
        }
        let sock = st.get("socket").and_then(Value::as_str);
        let win_snap = list_windows_async(sock).await;
        let metas = st
            .get("meta")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let meta = metas.last().cloned().unwrap_or_else(|| json!({}));
        json!({
            "ok": true,
            "running": true,
            "version": get_version(),
            "compositor": st.get("compositor").cloned().unwrap_or(json!("amice-desk")),
            "pid": st.get("pid"),
            "socket": sock,
            "app": meta.get("app"),
            "debug_protocol": meta.get("debug_protocol"),
            "debug_port": meta.get("debug_port"),
            "bus": st.get("bus").and_then(|b| b.get("address")),
            "profile_dir": meta.get("profile_dir"),
            "keyring_dir": st.get("keyring").and_then(|k| k.get("dir")),
            "active_window": win_snap.get("active_window"),
            "windows": win_snap.get("windows").cloned().unwrap_or_else(|| json!([])),
            "apps_meta": metas,
        })
        .to_string()
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for AmiceServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("amice", get_version()))
            .with_instructions(AMICE_INSTRUCTIONS)
    }
}

pub async fn run_mcp_stdio() -> Result<(), Box<dyn std::error::Error>> {
    let server = AmiceServer::new()
        .serve(rmcp::transport::stdio())
        .await?;
    server.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_common_small_model_tool_aliases() {
        assert_eq!(normalize_control_action("lock"), "take");
        assert_eq!(normalize_control_action("done"), "release");
        assert_eq!(normalize_control_action(""), "status");

        assert_eq!(normalize_window_action("activate"), "focus");
        assert_eq!(normalize_window_action("min-all"), "minimize_all");
        assert_eq!(normalize_window_action("hide"), "minimize");

        assert_eq!(normalize_tab_action("open"), "new");
        assert_eq!(normalize_tab_action("goto"), "navigate");
        assert_eq!(normalize_tab_action("select"), "switch");

        assert_eq!(normalize_url("example.com"), "https://example.com");
        assert_eq!(normalize_url("https://a.test/x"), "https://a.test/x");
        assert_eq!(normalize_url("data:text/html,hi"), "data:text/html,hi");

        assert_eq!(normalize_click_action("press"), "click");
        assert_eq!(normalize_click_action("fill"), "set_text");
        assert_eq!(normalize_click_action("doubleclick"), "double_click");

        assert_eq!(normalize_key_combo("enter"), "Return");
        assert_eq!(normalize_key_combo("cmd+l"), "super+l");
        assert_eq!(normalize_key_combo("ctl+esc"), "ctrl+Escape");
    }

    #[test]
    fn compact_app_entry_keeps_useful_fields_without_bloat() {
        let entry = DesktopEntry {
            id: "org.gnome.Calculator".into(),
            name: "Calculator".into(),
            generic_name: "Calculator".into(),
            comment: "Math".into(),
            exec: "gnome-calculator".into(),
            command: "gnome-calculator".into(),
            args: vec!["gnome-calculator".into()],
            icon: "org.gnome.Calculator".into(),
            wm_class: String::new(),
            categories: vec!["Utility".into()],
            mime_types: vec![],
            keywords: vec!["calc".into()],
            terminal: false,
            desktop_file: "/usr/share/applications/org.gnome.Calculator.desktop".into(),
        };
        let compact = compact_app_entry(&entry);
        assert_eq!(compact["name"], json!("Calculator"));
        assert_eq!(compact["exec"], json!("gnome-calculator"));
        assert!(compact.get("desktop_file").is_none());
        assert!(compact.get("icon").is_none());
    }

    #[test]
    fn format_batch_reply_compacts_successes_and_surfaces_failures() {
        let ok_compact = format_batch_reply(5, 5, vec![], vec![], true);
        assert_eq!(ok_compact, json!({"ok": true, "total": 5, "succeeded": 5}));

        let err_compact = format_batch_reply(
            3,
            2,
            vec![json!({"step": 1, "action": "drag", "ok": false, "error": "boom"})],
            vec![],
            true,
        );
        assert_eq!(err_compact["ok"], json!(false));
        assert_eq!(err_compact["failed"][0]["step"], json!(1));
    }
}
