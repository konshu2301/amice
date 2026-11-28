use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::client::{
    capture_png_file, keyboard_key_combo, keyboard_type_text, pointer_click,
    pointer_double_click, pointer_move, pointer_scroll,
};
use crate::display::{
    display_status_with_windows, launch_app, parse_command, start as display_start_inner,
    status as display_status, stop as display_stop_inner,
};
use crate::inspector::UnifiedInspector;
use crate::launcher::{get_installed_applications, search_applications, DesktopEntry};
use crate::paths::{dock_config_file, get_version, logs_dir};
use crate::wm::{list_windows_async, window_action_async};

const AMICE_INSTRUCTIONS: &str = r#"amice provides an isolated nested Wayland display session (amice-desk) for the agent.
Apps launched inside the display run in a dedicated sandbox with an isolated GNOME Keyring,
private D-Bus session, and separate profiles stored under <project_root>/storage/.

Agent Workflow:
1. Acquire control when automating continuously (optional — input/control tools also auto-acquire): display_control(action="take")
2. Search / discover installed applications: display_search(query="browser")
3. Launch target app: display_launch("<app_name>") or display_search(query="...", launch_first=True)
4. Check display & window states: display_status(), display_windows()
5. Manage multiple windows: display_window(action="minimize|unminimize|maximize|unmaximize|restore|fullscreen|focus|close|minimize_all", window="...")
6. Inspect UI elements (active foreground window by default, includes colors & layout): display_elements(query="...")
7. Interact semantically: display_insta_click(name="...", text="...")
8. Direct input if needed: display_click(x, y), display_type("..."), display_key("...")
9. Release control back to the user when finished: display_control(action="release")"#;

fn default_true() -> bool {
    true
}
fn default_limit_20() -> usize {
    20
}
fn default_limit_50() -> usize {
    50
}
fn default_limit_60() -> usize {
    60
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

#[derive(Deserialize, JsonSchema)]
pub struct DisplayControlArgs {
    #[serde(default = "default_control_action")]
    #[schemars(description = "Agent control action: 'take' (lock display & show control gradient), 'release' (hide gradient & restore user input), or 'status'.")]
    pub action: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayWindowArgs {
    #[schemars(description = "Window action: minimize, unminimize, maximize, unmaximize, restore, fullscreen, unfullscreen, focus, activate, close, minimize_all, toggle_minimize, toggle_maximize")]
    pub action: String,
    #[serde(default)]
    pub window: String,
    #[serde(default)]
    pub window_id: Option<i64>,
    #[serde(default)]
    pub app: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplaySearchArgs {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub category: String,
    #[serde(default = "default_limit_20")]
    pub limit: usize,
    #[serde(default)]
    pub launch_first: bool,
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayStartArgs {
    #[serde(default)]
    pub command: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayLaunchArgs {
    pub command: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayDockArgs {
    #[serde(default = "default_dock_action")]
    pub action: String,
    #[serde(default)]
    pub launch: String,
    #[serde(default)]
    pub add: String,
    #[serde(default)]
    pub remove: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayApplistArgs {
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub query: String,
    #[serde(default = "default_limit_50")]
    pub limit: usize,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayElementsArgs {
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub query: String,
    #[serde(default = "default_limit_60")]
    pub limit: usize,
    #[serde(default)]
    pub in_viewport_only: bool,
    #[serde(default = "default_true")]
    pub include_colors: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayInstaClickArgs {
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_click_action")]
    pub action: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub nth: usize,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayScrollArgs {
    #[serde(default = "default_dy_10")]
    pub dy: i32,
    #[serde(default)]
    pub dx: i32,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayScreenshotArgs {
    #[serde(default)]
    pub output_path: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayTabsArgs {
    #[serde(default = "default_tab_action")]
    pub action: String,
    #[serde(default)]
    pub target_id: String,
    #[serde(default)]
    pub url: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayTypeArgs {
    pub text: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayKeyArgs {
    pub combo: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayClickArgs {
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    #[serde(default = "default_button_left")]
    pub button: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayMoveArgs {
    pub x: i32,
    pub y: i32,
}

#[derive(Deserialize, JsonSchema)]
pub struct BatchStep {
    pub action: String,
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    #[serde(default)]
    pub button: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub combo: Option<String>,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub click_action: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct DisplayBatchArgs {
    pub steps: Vec<BatchStep>,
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

    async fn run_insta_click_inner(
        &self,
        app: &str,
        name: &str,
        action: &str,
        text: &str,
        nth: usize,
    ) -> Value {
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
            });
        }

        let Some(matches) = ctx.get("elements").and_then(Value::as_array) else {
            return json!({"ok": false, "error": format!("Element '{name}' not found in active application")});
        };
        if matches.is_empty() {
            return json!({"ok": false, "error": format!("Element '{name}' not found in active application")});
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
        let sock = active_socket();

        let res = match action {
            "click" => pointer_click("left", Some(cx), Some(cy), sock.as_deref()),
            "double_click" => pointer_double_click(Some(cx), Some(cy), sock.as_deref()),
            "set_text" => {
                let mut r = pointer_click("left", Some(cx), Some(cy), sock.as_deref());
                if r.is_ok() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    r = keyboard_key_combo("ctrl+a", sock.as_deref());
                }
                if r.is_ok() {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    r = keyboard_key_combo("backspace", sock.as_deref());
                }
                if r.is_ok() {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    r = keyboard_type_text(text, sock.as_deref());
                }
                r
            }
            "type" => {
                let mut r = pointer_click("left", Some(cx), Some(cy), sock.as_deref());
                if r.is_ok() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    r = keyboard_type_text(text, sock.as_deref());
                }
                r
            }
            other => return json!({"ok": false, "error": format!("Unknown action '{other}'")}),
        };

        if let Err(e) = res {
            return json!({"ok": false, "error": e});
        }

        json!({
            "ok": true,
            "target": target.get("name").cloned().unwrap_or(json!("")),
            "role": target.get("role").cloned().unwrap_or(json!("")),
            "action": action,
            "clicked_at": [cx, cy],
        })
    }

    fn run_search_inner(&self, args: DisplaySearchArgs) -> Value {
        let all_apps = get_installed_applications(args.refresh);
        let matches = search_applications(&args.query, &args.category, args.limit, args.refresh);
        let mut res = json!({
            "ok": true,
            "query": args.query,
            "count": matches.len(),
            "total_installed": all_apps.len(),
            "applications": matches,
        });
        if args.launch_first {
            if let Some(top) = res
                .get("applications")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .cloned()
            {
                let exec_cmd = top.get("exec").and_then(Value::as_str).unwrap_or("");
                let name = top.get("name").and_then(Value::as_str).unwrap_or("");
                let launch_res = launch_app(exec_cmd);
                if let Some(obj) = res.as_object_mut() {
                    obj.insert("launched".to_string(), launch_res);
                    obj.insert("launched_app".to_string(), json!(name));
                }
            }
        }
        res
    }
}

#[tool_router]
impl AmiceServer {
    #[tool(description = "Return the active amice display state, compositor, window summary, and metadata.")]
    async fn display_status(&self) -> String {
        display_status_with_windows().to_string()
    }

    #[tool(description = "Sense all open compositor windows and their states: id, app_id, app, title, minimized, maximized, activated, fullscreen, visible, occluded, and bbox.")]
    async fn display_windows(&self) -> String {
        list_windows_async(None).await.to_string()
    }

    #[tool(description = "Manage multi-window state inside the amice display (minimize, unminimize, maximize, unmaximize, restore, fullscreen, unfullscreen, focus, activate, close, minimize_all, toggle_minimize, toggle_maximize).")]
    async fn display_window(&self, Parameters(args): Parameters<DisplayWindowArgs>) -> String {
        window_action_async(
            &args.action,
            (!args.window.is_empty()).then_some(args.window.as_str()),
            args.window_id,
            (!args.app.is_empty()).then_some(args.app.as_str()),
            None,
        )
        .await
        .to_string()
    }

    #[tool(description = "Search installed desktop applications across XDG, Snap, and Flatpak catalogs like the system search bar.")]
    async fn display_search(&self, Parameters(args): Parameters<DisplaySearchArgs>) -> String {
        self.run_search_inner(args).to_string()
    }

    #[tool(description = "Alias for display_search application discovery and launch pipeline.")]
    async fn display_search_apps(&self, Parameters(args): Parameters<DisplaySearchArgs>) -> String {
        self.run_search_inner(args).to_string()
    }

    #[tool(description = "Start the nested amice Wayland display compositor (defaults to Desktop Shell with Dock & App List).")]
    async fn display_start(&self, Parameters(args): Parameters<DisplayStartArgs>) -> String {
        let cmd = parse_command(&args.command);
        display_start_inner(Some(cmd), None).to_string()
    }

    #[tool(description = "Acquire, release, or inspect agent control lock ('take', 'release', 'status'). Shows the control gradient and restricts host user manipulation while active.")]
    async fn display_control(&self, Parameters(args): Parameters<DisplayControlArgs>) -> String {
        crate::client::ctl_agent_control(&args.action).to_string()
    }

    #[tool(description = "Launch an application in the amice display. Starts the display if not running.")]
    async fn display_launch(&self, Parameters(args): Parameters<DisplayLaunchArgs>) -> String {
        crate::client::engage_agent_control();
        launch_app(&args.command).to_string()
    }

    #[tool(description = "Terminate the amice display session, private bus, and running apps.")]
    async fn display_stop(&self) -> String {
        display_stop_inner().to_string()
    }

    #[tool(description = "Inspect or interact with the desktop dock ('list', 'launch', 'add', 'remove').")]
    async fn display_dock(&self, Parameters(args): Parameters<DisplayDockArgs>) -> String {
        let mut items = load_dock_config();
        let cfg_path = dock_config_file();

        let val = if args.action == "list" && args.launch.is_empty() && args.add.is_empty() && args.remove.is_empty() {
            let win_snap = list_windows_async(None).await;
            let running_windows = win_snap
                .get("windows")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            json!({
                "ok": true,
                "count": items.len(),
                "dock": items,
                "running_windows": running_windows,
                "running_count": running_windows.len(),
                "has_app_grid_button": true,
            })
        } else if args.action == "launch" || !args.launch.is_empty() {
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
                    launch_app(&m.exec)
                }
                None => json!({"ok": false, "error": format!("Application '{}' not found in dock", args.launch)}),
            }
        } else if args.action == "add" || !args.add.is_empty() {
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
        } else if args.action == "remove" || !args.remove.is_empty() {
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
            json!({"ok": false, "error": format!("Unknown dock action '{}'", args.action)})
        };
        val.to_string()
    }

    #[tool(description = "Query the complete desktop application list / grid filtered by category or search query.")]
    async fn display_applist(&self, Parameters(args): Parameters<DisplayApplistArgs>) -> String {
        if args.query.is_empty() && args.category.is_empty() {
            let all = get_installed_applications(false);
            let total = all.len();
            let slice: Vec<_> = all.into_iter().take(args.limit).collect();
            json!({
                "ok": true,
                "count": total,
                "applications": slice,
            })
            .to_string()
        } else {
            let matches = search_applications(&args.query, &args.category, args.limit, false);
            json!({
                "ok": true,
                "query": args.query,
                "category": args.category,
                "count": matches.len(),
                "applications": matches,
            })
            .to_string()
        }
    }

    #[tool(description = "Inspect interactive UI elements on the target or foreground window with window state, button colors, and layout colors (set include_colors=false for geometry-only inspection).")]
    async fn display_elements(&self, Parameters(args): Parameters<DisplayElementsArgs>) -> String {
        let mut ctx = self
            .inspector
            .inspect_with_context(
                (!args.app.is_empty()).then_some(args.app.as_str()),
                true,
                args.in_viewport_only,
                (!args.query.trim().is_empty()).then_some(args.query.trim()),
                None,
                args.include_colors,
            )
            .await;

        let all_elements = ctx
            .get("elements")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let total = all_elements.len();
        let limited: Vec<Value> = all_elements.into_iter().take(args.limit).collect();

        let mut res = serde_json::Map::new();
        res.insert("ok".to_string(), json!(true));
        res.insert("count".to_string(), json!(total));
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
        }
        Value::Object(res).to_string()
    }

    #[tool(description = "Perform a semantic action on a UI element found by name ('click', 'double_click', 'set_text', 'type').")]
    async fn display_insta_click(&self, Parameters(args): Parameters<DisplayInstaClickArgs>) -> String {
        self.run_insta_click_inner(&args.app, &args.name, &args.action, &args.text, args.nth)
            .await
            .to_string()
    }

    #[tool(description = "Scroll vertically (dy, positive=down, negative=up) or horizontally (dx).")]
    async fn display_scroll(&self, Parameters(args): Parameters<DisplayScrollArgs>) -> String {
        let sock = active_socket();
        match pointer_scroll(args.dy, args.dx, sock.as_deref()) {
            Ok(()) => json!({"ok": true, "scrolled": {"dy": args.dy, "dx": args.dx}}).to_string(),
            Err(e) => json!({"ok": false, "error": e}).to_string(),
        }
    }

    #[tool(description = "Capture a PNG screenshot of the amice nested Wayland display natively.")]
    async fn display_screenshot(&self, Parameters(args): Parameters<DisplayScreenshotArgs>) -> String {
        let st = display_status();
        if st.get("running").and_then(Value::as_bool) != Some(true) {
            return json!({"ok": false, "error": "Display is not running"}).to_string();
        }
        let target_path = if args.output_path.is_empty() {
            logs_dir().join("screenshot.png")
        } else {
            PathBuf::from(&args.output_path)
        };
        let sock = st.get("socket").and_then(Value::as_str);
        match capture_png_file(&target_path, sock) {
            Ok(size) => json!({
                "ok": true,
                "path": target_path.to_string_lossy().to_string(),
                "size": size,
            })
            .to_string(),
            Err(e) => json!({"ok": false, "error": format!("Screenshot failed: {e}")}).to_string(),
        }
    }

    #[tool(description = "Manage browser tabs for CDP-enabled browser applications ('list', 'switch', 'new', 'close', 'navigate').")]
    async fn display_tabs(&self, Parameters(args): Parameters<DisplayTabsArgs>) -> String {
        match args.action.as_str() {
            "list" => json!({"ok": true, "tabs": self.inspector.list_tabs().await}),
            "switch" => {
                crate::client::engage_agent_control();
                let ok = self.inspector.switch_tab(&args.target_id).await;
                json!({"ok": ok, "target_id": args.target_id})
            }
            "new" => {
                crate::client::engage_agent_control();
                let url = if args.url.is_empty() {
                    "about:blank"
                } else {
                    args.url.as_str()
                };
                let tab = self.inspector.new_tab(url).await;
                json!({"ok": true, "tab": tab})
            }
            "close" => {
                crate::client::engage_agent_control();
                let ok = self
                    .inspector
                    .close_tab((!args.target_id.is_empty()).then_some(args.target_id.as_str()))
                    .await;
                json!({"ok": ok, "target_id": args.target_id})
            }
            "navigate" => {
                if args.url.is_empty() {
                    json!({"ok": false, "error": "Missing url argument"})
                } else {
                    crate::client::engage_agent_control();
                    let ok = self.inspector.navigate(&args.url).await;
                    json!({"ok": ok, "navigated_to": args.url})
                }
            }
            other => json!({"ok": false, "error": format!("Unknown tab action '{other}'")}),
        }
        .to_string()
    }

    #[tool(description = "Type arbitrary text string directly into the active display window.")]
    async fn display_type(&self, Parameters(args): Parameters<DisplayTypeArgs>) -> String {
        let sock = active_socket();
        match keyboard_type_text(&args.text, sock.as_deref()) {
            Ok(()) => json!({"ok": true, "typed": args.text}).to_string(),
            Err(e) => json!({"ok": false, "error": e}).to_string(),
        }
    }

    #[tool(description = "Execute a key combo (e.g. 'Return', 'Escape', 'ctrl+c', 'BackSpace').")]
    async fn display_key(&self, Parameters(args): Parameters<DisplayKeyArgs>) -> String {
        let sock = active_socket();
        match keyboard_key_combo(&args.combo, sock.as_deref()) {
            Ok(()) => json!({"ok": true, "combo": args.combo}).to_string(),
            Err(e) => json!({"ok": false, "error": e}).to_string(),
        }
    }

    #[tool(description = "Click mouse button at specific (x, y) coordinates or current position.")]
    async fn display_click(&self, Parameters(args): Parameters<DisplayClickArgs>) -> String {
        let sock = active_socket();
        match pointer_click(&args.button, args.x, args.y, sock.as_deref()) {
            Ok(()) => json!({"ok": true, "clicked": [args.x, args.y], "button": args.button}).to_string(),
            Err(e) => json!({"ok": false, "error": e}).to_string(),
        }
    }

    #[tool(description = "Move pointer to absolute coordinates (x, y) on the display.")]
    async fn display_move(&self, Parameters(args): Parameters<DisplayMoveArgs>) -> String {
        let sock = active_socket();
        match pointer_move(args.x, args.y, sock.as_deref()) {
            Ok(()) => json!({"ok": true, "moved_to": [args.x, args.y]}).to_string(),
            Err(e) => json!({"ok": false, "error": e}).to_string(),
        }
    }

    #[tool(description = "Execute multiple automation steps sequentially ('click', 'move', 'type', 'key', 'wait', 'insta_click').")]
    async fn display_batch(&self, Parameters(args): Parameters<DisplayBatchArgs>) -> String {
        let sock = active_socket();
        let mut results = Vec::with_capacity(args.steps.len());
        for step in args.steps {
            match step.action.as_str() {
                "click" => {
                    let btn = step.button.as_deref().unwrap_or("left");
                    let res = pointer_click(btn, step.x, step.y, sock.as_deref());
                    results.push(match res {
                        Ok(()) => json!({"action": "click", "ok": true}),
                        Err(e) => json!({"action": "click", "ok": false, "error": e}),
                    });
                }
                "move" => {
                    let res = pointer_move(step.x.unwrap_or(0), step.y.unwrap_or(0), sock.as_deref());
                    results.push(match res {
                        Ok(()) => json!({"action": "move", "ok": true}),
                        Err(e) => json!({"action": "move", "ok": false, "error": e}),
                    });
                }
                "type" => {
                    let txt = step.text.as_deref().unwrap_or("");
                    let res = keyboard_type_text(txt, sock.as_deref());
                    results.push(match res {
                        Ok(()) => json!({"action": "type", "ok": true}),
                        Err(e) => json!({"action": "type", "ok": false, "error": e}),
                    });
                }
                "key" => {
                    let combo = step.combo.as_deref().unwrap_or("");
                    let res = keyboard_key_combo(combo, sock.as_deref());
                    results.push(match res {
                        Ok(()) => json!({"action": "key", "ok": true}),
                        Err(e) => json!({"action": "key", "ok": false, "error": e}),
                    });
                }
                "wait" => {
                    let secs = step.duration.unwrap_or(0.2).max(0.0);
                    tokio::time::sleep(Duration::from_secs_f64(secs)).await;
                    results.push(json!({"action": "wait", "ok": true}));
                }
                "insta_click" => {
                    let r = self
                        .run_insta_click_inner(
                            step.app.as_deref().unwrap_or(""),
                            step.name.as_deref().unwrap_or(""),
                            step.click_action.as_deref().unwrap_or("click"),
                            step.text.as_deref().unwrap_or(""),
                            0,
                        )
                        .await;
                    results.push(json!({"action": "insta_click", "result": r}));
                }
                other => {
                    results.push(json!({"action": other, "ok": false, "error": "Unknown step action"}));
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        json!({"ok": true, "results": results}).to_string()
    }

    #[tool(description = "Inspect active amice display targets, ports, windows, and control routes.")]
    async fn display_debug(&self) -> String {
        let st = display_status();
        if st.get("running").and_then(Value::as_bool) != Some(true) {
            return json!({"ok": true, "running": false}).to_string();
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
