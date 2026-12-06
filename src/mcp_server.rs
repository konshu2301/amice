use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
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
use crate::inspector::{RefState, UnifiedInspector};
use crate::launcher::{DesktopEntry, search_applications};
use crate::paths::{dock_config_file, get_version, resolve_screenshot_path};
use crate::snapshot::{self, Snapshot};
use crate::wm::{list_windows_async, window_action_async};

mod args;
mod format;
mod reply;

use self::args::*;
use self::format::*;
use self::reply::{Extra, Reply};

const AMICE_INSTRUCTIONS: &str = r#"amice controls a nested Wayland desktop (amice-desk): sandboxed apps, AT-SPI inspection, browser CDP.

1. Launch: display_apps(action="launch", query="calculator") starts the display and returns the window's screen tree with refs (eN). Find apps with display_apps(query="browser").
2. Look: display_elements() returns the tree with stable refs (eN); narrow with in/find/role/ref; text cut with … shows eN [+K]: ref+text=true reads it whole. Low on tokens: outline first, read only named refs, screenshots last. No elements (canvas/custom UI)? Use display_screenshot + coordinates (omit max_width for 1:1).
3. Act: display_act(steps=[{"action":"click","ref":"e34"},{"action":"set_text","ref":"e6","text":"...","submit":true}]). Replies report UI changes; a failed step stops the rest.
4. Browsers: display_tabs(action="navigate", url="https://...") on Chromium/Brave; elsewhere key ctrl+l, type the URL, key Return.
5. Input actions auto-acquire agent control; finish with display_session(action="release")."#;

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
    if cfg.exists()
        && let Ok(raw) = fs::read_to_string(&cfg)
            && let Ok(parsed) = serde_json::from_str::<Vec<DesktopEntry>>(&raw) {
                return parsed;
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
    /// Last snapshot taken by display_elements / screen-reading actions; refs in it resolve clicks.
    snap: Arc<tokio::sync::Mutex<Option<Snapshot>>>,
    /// Set when input/navigation/window actions may have mutated the active UI since the last read.
    snap_dirty: Arc<AtomicBool>,
    tool_router: ToolRouter<Self>,
}

impl AmiceServer {
    pub fn new() -> Self {
        Self {
            inspector: Arc::new(UnifiedInspector::new()),
            snap: Arc::new(tokio::sync::Mutex::new(None)),
            snap_dirty: Arc::new(AtomicBool::new(false)),
            tool_router: Self::tool_router(),
        }
    }

    fn mark_snap_dirty(&self) {
        self.snap_dirty.store(true, Ordering::Release);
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

    async fn launch_and_wait(&self, command: &str) -> String {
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

        let res = launch_app(command);
        if res.get("ok").and_then(Value::as_bool) != Some(true) {
            let err = res
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("launch failed");
            let mut out = format!("error: {err}");
            let suggestions = search_applications(trimmed, "", 5, false);
            if !suggestions.is_empty() {
                out.push_str("\nsuggestions:");
                for s in &suggestions {
                    out.push('\n');
                    out.push_str(&format_app_line(s));
                }
            }
            out.push_str("\nhint: call display_apps(query=\"...\") to find an exact installed app.");
            return out;
        }

        if is_shell {
            let sock = res.get("socket").and_then(Value::as_str).unwrap_or("?");
            let pid = res.get("pid").and_then(Value::as_u64).unwrap_or(0);
            tokio::time::sleep(Duration::from_millis(200)).await;
            let mut out = format!("launched desktop shell ({sock}, pid {pid})");
            if let Some(screen) = self.read_screen_text(None, 40).await {
                let _ = write!(out, "\n{screen}");
            }
            return out;
        }

        let app_name = res.get("app").and_then(Value::as_str).unwrap_or("").to_string();
        let exec = res.get("exec").and_then(Value::as_str).unwrap_or(&app_name);
        let pid = res.get("pid").and_then(Value::as_u64).unwrap_or(0);
        let cdp_port = res.get("debug_port").and_then(Value::as_u64);
        let ready_win = self.wait_launched_window(&app_name, &before_ids, cdp_port).await;
        if let Some(w) = ready_win {
            if let Some(p) = cdp_port.and_then(|v| u16::try_from(v).ok()) {
                let cdp = crate::cdp::CdpClient::new(Some(p));
                cdp.wait_ready(1500).await;
            }
            let mut out = format!("launched {exec} (pid {pid}) · {}", format_window_line(&w));
            let app_filter = (!app_name.is_empty()).then_some(app_name.as_str());
            if let Some(screen) = self.read_screen_text(app_filter, 45).await {
                let _ = write!(out, "\n{screen}");
            }
            out
        } else {
            format!(
                "launched {exec} (pid {pid}) · window not mapped yet (call display_windows or display_elements in a moment)"
            )
        }
    }

    async fn run_insta_click_inner(
        &self,
        app: &str,
        name: &str,
        action: &str,
        text: &str,
        submit: bool,
        nth: usize,
        node_ref: &str,
        with_changes: bool,
    ) -> Result<String, String> {
        let Some(sock) = active_socket() else {
            return Err(not_running_text("display_act"));
        };
        let norm_act = normalize_click_action(action);
        if norm_act == "invalid" {
            return Err(format!(
                "error: unknown action '{action}' · use 'click', 'double_click', 'set_text', or 'type'"
            ));
        }

        let app_opt = (!app.is_empty()).then_some(app);
        let by_ref = !node_ref.trim().is_empty();
        if !by_ref && name.trim().is_empty() {
            return Err("error: provide 'ref' (from display_elements, preferred) or 'name'".to_string());
        }
        let (cx, cy, target_name, target_role, opened): (i32, i32, String, String, Vec<u32>) = if by_ref {
            self.resolve_ref_point(node_ref, app_opt).await?
        } else {
            let ctx = self
                .inspector
                .inspect_with_context(app_opt, true, false, Some(name), None, false)
                .await;

            if ctx.get("minimized").and_then(Value::as_bool) == Some(true) {
                let warn = ctx
                    .get("warning")
                    .and_then(Value::as_str)
                    .unwrap_or("target window is minimized");
                return Err(format!(
                    "error: {warn} · call display_windows(action=\"unminimize\") first"
                ));
            }

            let matches = ctx
                .get("elements")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if matches.is_empty() {
                let screen_hint = self
                    .read_screen_text(app_opt, 25)
                    .await
                    .unwrap_or_else(|| "hint: call display_elements() or click by x/y with display_act".to_string());
                return Err(format!("error: element '{name}' not found\n{screen_hint}"));
            }

            let idx = nth.min(matches.len() - 1);
            let mut target = matches[idx].clone();

            if target.get("in_viewport").and_then(Value::as_bool) == Some(false) {
                let _ = self.inspector.scroll_into_view(&mut target, app_opt).await;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }

            let Some(center) = target.get("center").and_then(Value::as_array).filter(|c| c.len() == 2) else {
                return Err("error: target element missing valid center coordinate".to_string());
            };
            let cx = center[0].as_i64().unwrap_or(0) as i32;
            let cy = center[1].as_i64().unwrap_or(0) as i32;
            let tname = target.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let trole = target.get("role").and_then(Value::as_str).unwrap_or("").to_string();
            (cx, cy, tname, trole, Vec::new())
        };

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
            return Err(format!("error: {e}"));
        }
        tokio::time::sleep(Duration::from_millis(60)).await;

        let tname = snapshot::clip(&target_name, 50);
        let trole = if target_role.is_empty() { "element" } else { &target_role };
        let ref_part = if by_ref {
            format!(" {}", node_ref.trim())
        } else {
            String::new()
        };
        let mut out = if tname.is_empty() {
            format!("{norm_act} {trole}{ref_part} @({cx},{cy})")
        } else {
            format!("{norm_act} {trole} \"{tname}\"{ref_part} @({cx},{cy})")
        };
        if matches!(norm_act, "set_text" | "type") && !text.is_empty() {
            let _ = write!(out, " = \"{}\"", snapshot::clip(text, 40));
            if submit {
                out.push_str(" [submit]");
            }
        }
        if !opened.is_empty() {
            let list: Vec<String> = opened.iter().map(|o| format!("e{o}")).collect();
            let _ = write!(out, " · opened {} first", list.join(" › "));
        }
        if with_changes {
            if let Some(diff) = self.read_after_action(app_opt, 220, true, false).await {
                let _ = write!(out, "\n{diff}");
            }
        } else {
            self.mark_snap_dirty();
        }
        Ok(out)
    }

    /// Resolve a snapshot ref to its live desktop point, name and role. A ref inside a closed
    /// menu or collapsed section is revealed first by clicking its openers, outermost first.
    async fn resolve_ref_point(
        &self,
        node_ref: &str,
        app: Option<&str>,
    ) -> Result<(i32, i32, String, String, Vec<u32>), String> {
        let Some(r) = snapshot::parse_ref(node_ref) else {
            return Err(format!(
                "error: '{node_ref}' is not a ref · use a ref such as e34 from display_elements"
            ));
        };
        let known = {
            let g = self.snap.lock().await;
            g.as_ref().map(|s| (s.native, s.find_ref(r).map(|n| (n.name.clone(), n.role.clone(), n.screen))))
        };
        let (native, (name, role, screen)) = match known {
            Some((nat, Some(info))) => (nat, info),
            Some((nat, None)) => (nat, Default::default()),
            None => (false, Default::default()),
        };
        let mut opened: Vec<u32> = Vec::new();
        if !native {
            let mut waited = false;
            let mut no_browser = false;
            for _ in 0..8 {
                match self.inspector.probe_ref(r, app).await {
                    RefState::Visible(p) => {
                        if !p.by.is_empty() {
                            return Err(format!(
                                "error: e{r} \"{}\" is covered by {} · dismiss it first, or force the click with at:[{},{}]",
                                snapshot::clip(&name, 40),
                                p.by,
                                p.point[0],
                                p.point[1]
                            ));
                        }
                        return Ok((p.point[0], p.point[1], name, role, opened));
                    }
                    RefState::Gone => {
                        return Err(format!(
                            "error: e{r} is no longer on the page · call display_elements to get fresh refs"
                        ));
                    }
                    RefState::NoBrowser => {
                        no_browser = true;
                        break;
                    }
                    RefState::Hidden => {
                        let chain = self.inspector.opener_chain(r);
                        if chain.is_empty() {
                            return Err(format!(
                                "error: e{r} is hidden and its opener is unknown · open its menu or section first, then call display_elements"
                            ));
                        }
                        let Some(sock) = active_socket() else {
                            return Err(not_running_text("display_act"));
                        };
                        let mut clicked = false;
                        for &o in chain.iter().rev() {
                            if opened.contains(&o) {
                                continue;
                            }
                            if let RefState::Visible(op) = self.inspector.probe_ref(o, app).await {
                                if op.expanded == Some(true) {
                                    continue;
                                }
                                if !op.by.is_empty() {
                                    return Err(format!(
                                        "error: e{o} (opens e{r}) is covered by {} · dismiss it first",
                                        op.by
                                    ));
                                }
                                pointer_click("left", Some(op.point[0]), Some(op.point[1]), Some(sock.as_str()))
                                    .map_err(|e| format!("error: {e}"))?;
                                tokio::time::sleep(Duration::from_millis(250)).await;
                                opened.push(o);
                                clicked = true;
                                break;
                            }
                        }
                        if !clicked {
                            if !opened.is_empty() && !waited {
                                waited = true;
                                tokio::time::sleep(Duration::from_millis(400)).await;
                                continue;
                            }
                            let list: Vec<String> = chain.iter().map(|o| format!("e{o}")).collect();
                            return Err(format!(
                                "error: e{r} stays hidden · its openers ({}) cannot be clicked now",
                                list.join(", ")
                            ));
                        }
                    }
                }
            }
            if !no_browser {
                return Err(format!(
                    "error: e{r} stays hidden · open its menu or section first, then call display_elements"
                ));
            }
        }
        match screen {
            Some(p) => Ok((p[0], p[1], name, role, opened)),
            None => Err(format!(
                "error: unknown ref e{r} · call display_elements first"
            )),
        }
    }

    async fn read_screen_text(&self, app: Option<&str>, limit: usize) -> Option<String> {
        let fresh = self.inspector.capture_snapshot(app, false, false).await.ok()?;
        let rendered = fresh.render_scope("screen", 12, limit, 0);
        *self.snap.lock().await = Some(fresh);
        self.snap_dirty.store(false, Ordering::Release);
        Some(rendered)
    }

    async fn read_after_action(
        &self,
        app: Option<&str>,
        delay_ms: u64,
        full_on_switch: bool,
        skip_if_unchanged: bool,
    ) -> Option<String> {
        if delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
        let Ok(fresh) = self.inspector.capture_snapshot(app, false, false).await else {
            self.mark_snap_dirty();
            return None;
        };
        let mut g = self.snap.lock().await;
        let text = match g.as_ref() {
            Some(prev) => {
                if full_on_switch && snapshot::screen_changed_target(prev, &fresh) {
                    Some(fresh.render_scope("screen", 12, 45, 0))
                } else {
                    let diff = snapshot::render_diff(prev, &fresh);
                    if skip_if_unchanged && diff == "no visible changes" {
                        None
                    } else {
                        Some(diff)
                    }
                }
            }
            None => Some(fresh.render_scope("screen", 12, 45, 0)),
        };
        *g = Some(fresh);
        self.snap_dirty.store(false, Ordering::Release);
        text
    }

    async fn run_search_inner(&self, query: &str, category: &str, limit: usize, skip: usize, full: bool) -> String {
        let unfiltered = query.trim().is_empty() && category.trim().is_empty();
        let pinned: HashSet<String> = if unfiltered {
            load_dock_config().into_iter().map(|a| a.id).collect()
        } else {
            HashSet::new()
        };
        let (page, total) = page_apps(search_applications(query, category, 200, false), &pinned, skip, limit);
        let mut out = if unfiltered {
            format!("apps · {}-{} of {} (* = pinned)", (skip + 1).min(total), skip + page.len(), total)
        } else {
            let hint = if total == 0 { " · try a shorter query or category=…" } else { "" };
            format!("search \"{query}\" · {total} match{}{hint}", if total == 1 { "" } else { "es" })
        };
        for m in &page {
            out.push('\n');
            if full {
                out.push_str(&format_app_line(m));
            } else {
                out.push_str(&format_app_compact(m, pinned.contains(&m.id)));
            }
        }
        let shown = skip + page.len();
        if shown < total {
            let _ = write!(out, "\n… {} more · skip={shown}", total - shown);
        }
        out
    }

    /// Run one `display_act` step. Ok = short summary, Err = error text.
    async fn run_step(&self, step: Step, glide: bool, sock: &str) -> Result<String, String> {
        let act = normalize_step_action(&step.action);
        let btn = step.button.as_deref().unwrap_or("left");
        let node_ref = step.node_ref.as_deref().map(str::trim).unwrap_or("");
        let name = step.name.as_deref().map(str::trim).unwrap_or("");
        let text = step.text.as_deref().unwrap_or("");
        let targeted = !node_ref.is_empty() || !name.is_empty();
        let at = |x: Option<i32>, y: Option<i32>| match (x, y) {
            (Some(x), Some(y)) => format!(" @({x},{y})"),
            _ => String::new(),
        };
        match act.as_str() {
            "click" | "double_click" | "type" | "set_text" if targeted || act == "set_text" => {
                self.run_insta_click_inner(
                    step.app.as_deref().unwrap_or(""),
                    name,
                    &act,
                    text,
                    step.submit.unwrap_or(false),
                    step.nth.unwrap_or(0),
                    node_ref,
                    false,
                )
                .await
            }
            "click" => pointer_click_with(btn, step.px(), step.py(), glide, Some(sock))
                .map(|()| format!("clicked {btn}{}", at(step.px(), step.py()))),
            "double_click" => pointer_double_click(step.px(), step.py(), Some(sock))
                .map(|()| format!("double-clicked{}", at(step.px(), step.py()))),
            "type" => {
                if text.is_empty() {
                    return Err("empty text · provide text to type".to_string());
                }
                keyboard_type_text(text, Some(sock)).map(|()| {
                    let mut s = format!("typed \"{}\"", snapshot::clip(text, 50));
                    if step.submit == Some(true) {
                        let _ = keyboard_key_combo("Return", Some(sock));
                        s.push_str(" [submit]");
                    }
                    s
                })
            }
            "key" => {
                let combo = normalize_key_combo(step.combo.as_deref().unwrap_or(""));
                if combo.is_empty() {
                    return Err("empty key combo".to_string());
                }
                keyboard_key_combo(&combo, Some(sock))
                    .map(|()| format!("pressed {combo}"))
                    .map_err(|e| format!("{e} · use keys like 'Return', 'Escape', 'Tab', 'BackSpace', 'Up', 'Down', or 'ctrl+c'"))
            }
            "scroll" => {
                let dx = step.sdx().unwrap_or(0);
                let dy = step.sdy().unwrap_or(if dx == 0 { 10 } else { 0 });
                if let (Some(x), Some(y)) = (step.px(), step.py()) { let _ = pointer_move_with(x, y, glide, Some(sock)); }
                pointer_scroll(dy, dx, Some(sock)).map(|()| {
                    if dx != 0 {
                        format!("scrolled dy={dy} dx={dx}")
                    } else {
                        format!("scrolled dy={dy}")
                    }
                })
            }
            "move" => {
                let (Some(x), Some(y)) = (step.px(), step.py()) else {
                    return Err("move needs x and y".to_string());
                };
                pointer_move_with(x, y, glide, Some(sock)).map(|()| format!("moved @({x},{y})"))
            }
            "down" => pointer_button(btn, true, step.px(), step.py(), glide, Some(sock))
                .map(|()| format!("{btn} down{}", at(step.px(), step.py()))),
            "up" => pointer_button(btn, false, step.px(), step.py(), glide, Some(sock))
                .map(|()| format!("{btn} up{}", at(step.px(), step.py()))),
            "drag" => {
                let (Some(x1), Some(y1), Some(x2), Some(y2)) = (step.px(), step.py(), step.tx(), step.ty()) else {
                    return Err("drag needs x, y, x2, y2".to_string());
                };
                pointer_drag(btn, x1, y1, x2, y2, step.steps.unwrap_or(10), glide, Some(sock))
                    .map(|()| format!("dragged {btn} ({x1},{y1})→({x2},{y2})"))
            }
            "stroke" => {
                let pts = step.points.unwrap_or_default();
                if pts.len() < 2 {
                    return Err("stroke needs at least 2 points".to_string());
                }
                pointer_stroke(btn, &pts, step.close.unwrap_or(false), step.steps.unwrap_or(10), glide, Some(sock))
                    .map(|()| format!("stroked {} points", pts.len()))
            }
            "clicks" => {
                let pts = step.points.unwrap_or_default();
                if pts.is_empty() {
                    return Err("clicks needs a non-empty points list".to_string());
                }
                let pause = if glide { 35 } else { 10 };
                for (i, [px, py]) in pts.iter().enumerate() {
                    pointer_click_with(btn, Some(*px), Some(*py), glide, Some(sock))?;
                    if i + 1 < pts.len() {
                        tokio::time::sleep(Duration::from_millis(pause)).await;
                    }
                }
                Ok(format!("clicked {} points", pts.len()))
            }
            "wait" => {
                let secs = step.duration.unwrap_or(0.2).clamp(0.0, 10.0);
                tokio::time::sleep(Duration::from_secs_f64(secs)).await;
                Ok(format!("waited {secs}s"))
            }
            other => Err(format!(
                "unknown action '{other}' · use click, double_click, type, set_text, key, scroll, move, drag, stroke, clicks, down, up, wait"
            )),
        }
    }
}

impl AmiceServer {
    async fn do_status(&self) -> String {
        format_status_text(&display_status_with_windows())
    }

    async fn do_windows(&self) -> String {
        format_windows_text(&list_windows_async(None).await)
    }

    async fn do_debug(&self) -> String {
        let st = display_status();
        let sock = st.get("socket").and_then(Value::as_str);
        let win_snap = if st.get("running").and_then(Value::as_bool) == Some(true) {
            list_windows_async(sock).await
        } else {
            json!({"running": false})
        };
        format_debug_text(&st, &win_snap)
    }

    async fn do_stop(&self) -> String {
        *self.snap.lock().await = None;
        self.mark_snap_dirty();
        let v = display_stop_inner();
        if v.get("ok").and_then(Value::as_bool) != Some(true) {
            let err = v.get("error").and_then(Value::as_str).unwrap_or("stop failed");
            return format!("error: {err}");
        }
        if v.get("was_running").and_then(Value::as_bool) == Some(false) {
            "already stopped".to_string()
        } else {
            "stopped amice-desk".to_string()
        }
    }

    async fn do_start(&self, command: &str) -> String {
        let cmd = parse_command(command);
        let res = display_start_inner(Some(cmd), None);
        if res.get("ok").and_then(Value::as_bool) != Some(true) {
            let err = res.get("error").and_then(Value::as_str).unwrap_or("start failed");
            return format!("error: {err}");
        }
        if res.get("already_running").and_then(Value::as_bool) == Some(true) {
            let mut out = format!("already running\n{}", format_status_text(&display_status_with_windows()));
            if let Some(screen) = self.read_screen_text(None, 35).await {
                let _ = write!(out, "\n{screen}");
            }
            return out;
        }
        let comp = res.get("compositor").and_then(Value::as_str).unwrap_or("amice-desk");
        let sock = res.get("socket").and_then(Value::as_str).unwrap_or("?");
        let pid = res.get("pid").and_then(Value::as_u64).unwrap_or(0);
        let app = res.get("app").and_then(Value::as_str).unwrap_or("");
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut out = if app.is_empty() {
            format!("started {comp} ({sock}, pid {pid})")
        } else {
            format!("started {comp} ({sock}, pid {pid}) · {app}")
        };
        if let Some(screen) = self.read_screen_text(None, 40).await {
            let _ = write!(out, "\n{screen}");
        }
        out
    }

    async fn do_control(&self, action: &str) -> String {
        let act = normalize_control_action(action);
        if act == "invalid" {
            return format!(
                "error: unknown control action '{}' · use status, start, stop, take, or release",
                action
            );
        }
        format_control_text(&crate::client::ctl_agent_control(act))
    }

    async fn do_launch(&self, command: &str) -> String {
        self.mark_snap_dirty();
        crate::client::engage_agent_control();
        self.launch_and_wait(command).await
    }

    async fn do_window(&self, action: &str, window: &str) -> String {
        self.mark_snap_dirty();
        let act = normalize_window_action(action);
        let numeric_window = window.trim().parse::<i64>().ok();
        let window_query = (numeric_window.is_none() && !window.trim().is_empty()).then_some(window.trim());
        let v = window_action_async(&act, window_query, numeric_window, None, None).await;
        if v.get("ok").and_then(Value::as_bool) != Some(true) {
            let err = v.get("error").and_then(Value::as_str).unwrap_or("window action failed");
            return format!("error: {err}");
        }
        let target_line = v
            .get("window")
            .filter(|w| w.is_object())
            .map(format_window_line)
            .or_else(|| v.get("active_window").filter(|w| w.is_object()).map(format_window_line))
            .unwrap_or_else(|| {
                v.get("affected_count")
                    .and_then(Value::as_u64)
                    .map(|n| format!("{n} windows"))
                    .unwrap_or_else(|| "done".to_string())
            });
        let mut out = format!("window {act} → {target_line}");
        tokio::time::sleep(Duration::from_millis(80)).await;
        if let Some(screen) = self.read_screen_text(None, 35).await {
            let _ = write!(out, "\n{screen}");
        }
        out
    }

    async fn do_dock(&self, action: &str, target: &str) -> String {
        let mut items = load_dock_config();
        let cfg_path = dock_config_file();
        let target = target.trim();
        match action {
            "list" => {
                let win_snap = list_windows_async(None).await;
                let wins = win_snap.get("windows").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
                format_dock_text(&items, wins)
            }
            "add" if target.is_empty() => "error: pin needs query=<app name>".to_string(),
            "add" => {
                let Some(new_app) = search_applications(target, "", 1, false).into_iter().next() else {
                    return format!("error: cannot find application '{target}' to pin");
                };
                let name = new_app.name.clone();
                if !items.iter().any(|it| it.id == new_app.id) {
                    items.push(new_app);
                    if let Ok(text) = serde_json::to_string_pretty(&items) {
                        let _ = fs::write(&cfg_path, text);
                    }
                }
                format!("pinned \"{name}\" (dock: {})", items.len())
            }
            _ if target.is_empty() => "error: unpin needs query=<app name>".to_string(),
            _ => {
                let tgt = target.to_lowercase();
                let before = items.len();
                let kept: Vec<DesktopEntry> = items
                    .into_iter()
                    .filter(|it| it.name.to_lowercase() != tgt && it.id.to_lowercase() != tgt)
                    .collect();
                if kept.len() == before {
                    return format!("error: \"{target}\" is not pinned · see display_apps(action=\"dock\")");
                }
                if let Ok(text) = serde_json::to_string_pretty(&kept) {
                    let _ = fs::write(&cfg_path, text);
                }
                format!("removed \"{target}\" (dock: {})", kept.len())
            }
        }
    }
}

#[tool_router]
impl AmiceServer {
    #[tool(description = "Display session lifecycle and input control.")]
    async fn display_session(&self, Parameters(mut a): Parameters<SessionArgs>) -> Reply {
        let extra = std::mem::take(&mut a.extra);
        Reply::from(self.display_session_impl(a).await).with_ignored(&extra)
    }

    async fn display_session_impl(&self, a: SessionArgs) -> String {
        match a.action.trim().to_ascii_lowercase().as_str() {
            "" | "status" => self.do_status().await,
            "start" => self.do_start(&a.command).await,
            "stop" => self.do_stop().await,
            other => self.do_control(other).await,
        }
    }

    #[tool(description = "Windows and display state. Window actions report the updated screen.")]
    async fn display_windows(&self, Parameters(mut a): Parameters<WindowsArgs>) -> Reply {
        let extra = std::mem::take(&mut a.extra);
        Reply::from(self.display_windows_impl(a).await).with_ignored(&extra)
    }

    async fn display_windows_impl(&self, a: WindowsArgs) -> String {
        match a.action.trim().to_ascii_lowercase().as_str() {
            "" | "list" => self.do_windows().await,
            "status" => self.do_status().await,
            "debug" => self.do_debug().await,
            _ => self.do_window(&a.action, &a.window).await,
        }
    }

    #[tool(description = "Find and launch apps, manage the dock. launch starts the display, waits for the window and returns its screen tree.")]
    async fn display_apps(&self, Parameters(mut a): Parameters<AppsArgs>) -> Reply {
        let extra = std::mem::take(&mut a.extra);
        Reply::from(self.display_apps_impl(a).await).with_ignored(&extra)
    }

    async fn display_apps_impl(&self, a: AppsArgs) -> String {
        match a.action.trim().to_ascii_lowercase().as_str() {
            "" | "search" | "list" => {
                self.run_search_inner(
                    &a.query,
                    &a.category,
                    if a.limit == 0 { 15 } else { a.limit },
                    a.skip,
                    a.detail.eq_ignore_ascii_case("full"),
                )
                .await
            }
            "launch" | "open" | "run" => self.do_launch(&a.query).await,
            "dock" => self.do_dock("list", "").await,
            "pin" | "add" => self.do_dock("add", &a.query).await,
            "unpin" | "remove" => self.do_dock("remove", &a.query).await,
            other => format!("error: unknown apps action '{other}' · use search, launch, dock, pin, or unpin"),
        }
    }

    #[tool(annotations(read_only_hint = true), description = "Read the active window as a compact tree with stable refs (eN); no args = screen + page map. Lines: role \"name\" eN [↓/↑ off-screen] [=\"val\"] [states] [(k)]. Act via display_act.")]
    async fn display_elements(&self, Parameters(mut a): Parameters<DisplayElementsArgs>) -> Reply {
        let extra = std::mem::take(&mut a.extra);
        Reply::from(self.display_elements_impl(a).await).with_ignored(&extra)
    }

    async fn display_elements_impl(&self, a: DisplayElementsArgs) -> String {
        if active_socket().is_none() {
            return not_running_text("display_elements");
        }
        let (want_colors, want_coords) = match parse_detail(&a.detail) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let req_app = a.app.trim();
        let app = (!req_app.is_empty()).then_some(req_app);
        let scope_low = a.scope.trim().to_lowercase();
        let is_default_or_screen = a.node_ref.trim().is_empty()
            && a.find.trim().is_empty()
            && a.role.trim().is_empty()
            && (scope_low.is_empty() || matches!(scope_low.as_str(), "screen" | "visible" | "viewport"));
        let need_refresh = {
            let g = self.snap.lock().await;
            match g.as_ref() {
                None => true,
                Some(cached) => {
                    a.changes
                        || self.snap_dirty.load(Ordering::Acquire)
                        || (a.skip == 0 && is_default_or_screen)
                        || !cached.requested_app.eq_ignore_ascii_case(req_app)
                        || (a.text && !cached.with_text)
                        || (a.skip == 0 && cached.with_text != a.text)
                        || (want_colors && !cached.with_colors)
                }
            }
        };

        let mut prev: Option<Snapshot> = None;
        if need_refresh {
            match self.inspector.capture_snapshot(app, a.text, want_colors).await {
                Ok(fresh) => {
                    prev = self.snap.lock().await.replace(fresh);
                    self.snap_dirty.store(false, Ordering::Release);
                }
                Err(e) => return format!("error: {e}"),
            }
        }
        let mut guard = self.snap.lock().await;
        let Some(s) = guard.as_mut() else {
            return "error: no snapshot available".to_string();
        };
        s.show_colors = want_colors;
        s.show_coords = want_coords;

        if a.changes {
            return match &prev {
                Some(p) => snapshot::render_diff(p, s),
                None => "no earlier snapshot to compare with · call display_elements() first".to_string(),
            };
        }
        if !a.node_ref.trim().is_empty() {
            return match snapshot::parse_ref(&a.node_ref) {
                Some(r) => s.render_locate(r),
                None => format!("error: '{}' is not a ref (like e34)", snapshot::clip(&a.node_ref, 20)),
            };
        }
        let lim = if a.limit == 0 { 0 } else { a.limit.clamp(1, 500) };
        if !a.find.trim().is_empty() || !a.role.trim().is_empty() {
            return s.render_find(&a.find, &a.role, if lim == 0 { 12 } else { lim }, a.skip);
        }
        if !a.scope.trim().is_empty() {
            return s.render_scope(&a.scope, a.depth.min(12), lim, a.skip);
        }
        s.render_default(if lim == 0 { 80 } else { lim }, a.skip)
    }

    #[tool(description = "Run input steps in order, then report what changed on screen. A failed step stops the rest.")]
    async fn display_act(&self, Parameters(mut a): Parameters<ActArgs>) -> Reply {
        let extra = std::mem::take(&mut a.extra);
        let step_note = Extra::steps_note(a.steps.iter().map(|s| &s.extra));
        Reply::from(self.display_act_impl(a).await).with_ignored(&extra).with_step_note(step_note)
    }

    async fn display_act_impl(&self, args: ActArgs) -> String {
        let Some(sock) = active_socket() else {
            return not_running_text("display_act");
        };
        if args.steps.is_empty() {
            return "error: no steps · pass steps=[{\"action\":\"click\",\"ref\":\"e7\"}]".to_string();
        }
        self.mark_snap_dirty();
        let glide = !args.fast;
        let pause_ms = if args.fast { 10 } else { 40 };
        let total = args.steps.len();
        let kinds: Vec<String> = args.steps.iter().map(|s| normalize_step_action(&s.action)).collect();
        let mut done: Vec<String> = Vec::with_capacity(total);
        let mut failure: Option<(usize, String)> = None;
        for (idx, step) in args.steps.into_iter().enumerate() {
            match self.run_step(step, glide, &sock).await {
                Ok(summary) => done.push(summary),
                Err(e) => {
                    failure = Some((idx, e));
                    break;
                }
            }
            if idx + 1 < total {
                tokio::time::sleep(Duration::from_millis(pause_ms)).await;
            }
        }
        let mut out = format_act_text(total, &kinds, &done, failure.as_ref());
        let ran = &kinds[..done.len()];
        if ran.iter().any(|k| !matches!(k.as_str(), "move" | "wait")) {
            let after = if ran.last().map(String::as_str) == Some("scroll") {
                tokio::time::sleep(Duration::from_millis(90)).await;
                self.read_screen_text(None, 45).await
            } else {
                self.read_after_action(None, 140, true, false).await
            };
            if let Some(text) = after {
                let _ = write!(out, "\n{text}");
            }
        }
        out
    }

    #[tool(description = "Save a PNG screenshot of the display (supports optional crop=[x,y,w,h] or ref=eN, max_width downscaling, and inline_image=true).")]
    async fn display_screenshot(&self, Parameters(mut args): Parameters<DisplayScreenshotArgs>) -> CallToolResult {
        let extra = std::mem::take(&mut args.extra);
        let Some(sock) = active_socket() else {
            return CallToolResult::error(vec![ContentBlock::text(not_running_text("display_screenshot"))]);
        };
        if args.crop.is_none() && let Some(r) = snapshot::parse_ref(&args.node_ref) {
            match self.snap.lock().await.as_ref().and_then(|s| s.find_ref(r)).and_then(|n| n.bbox) {
                Some(b) => args.crop = Some(b),
                None => return CallToolResult::error(vec![ContentBlock::text(format!("error: e{r} has no on-screen box · scroll it into view and call display_elements first"))]),
            }
        }
        if let Some(Err(e)) = args.crop.map(check_crop) {
            return CallToolResult::error(vec![ContentBlock::text(e)]);
        }
        let target_path = match resolve_screenshot_path(&args.output_path) {
            Ok(p) => p,
            Err(e) => return CallToolResult::error(vec![ContentBlock::text(e)]),
        };
        match capture_png_file_opts(&target_path, args.crop, args.max_width, Some(sock.as_str())) {
            Ok(meta) => {
                let w = meta["width"].as_u64().unwrap_or(0);
                let h = meta["height"].as_u64().unwrap_or(0);
                let sz = meta["size"].as_u64().unwrap_or(0);
                let p = meta["path"].as_str().unwrap_or("");
                let mut txt = format!("screenshot {w}×{h} ({sz} B) → {p}");
                if let (Some(dw), Some(dh)) = (meta["display_width"].as_i64(), meta["display_height"].as_i64())
                    && (dw as u64 != w || dh as u64 != h) {
                        let _ = write!(txt, " · click coords use {dw}×{dh}");
                    }
                if let Some(note) = extra.note() {
                    txt.push('\n');
                    txt.push_str(&note);
                }
                let mut blocks = vec![ContentBlock::text(txt)];
                if args.inline_image
                    && let Ok(bytes) = fs::read(&target_path) {
                        blocks.push(ContentBlock::image(B64.encode(bytes), "image/png"));
                    }
                CallToolResult::success(blocks)
            }
            Err(e) => CallToolResult::error(vec![ContentBlock::text(format!("error: screenshot failed: {e}"))]),
        }
    }

    #[tool(description = "Control browser tabs via CDP: list open tabs, navigate to a URL, open a new tab, switch tabs, or close a tab. Reports updated screen.")]
    async fn display_tabs(&self, Parameters(mut a): Parameters<DisplayTabsArgs>) -> Reply {
        let extra = std::mem::take(&mut a.extra);
        Reply::from(self.display_tabs_impl(a).await).with_ignored(&extra)
    }

    async fn display_tabs_impl(&self, args: DisplayTabsArgs) -> String {
        let act = normalize_tab_action(&args.action);
        match act.as_str() {
            "list" => format_tabs_text(&self.inspector.list_tabs().await),
            "switch" => {
                let key = args.target_id.trim();
                let tabs = self.inspector.list_tabs().await;
                if key.is_empty() {
                    return format!("error: missing target_id · pass a tab from below\n{}", format_tabs_text(&tabs));
                }
                let Some(tid) = resolve_tab_id(&tabs, key) else {
                    return format!("error: tab '{key}' not found\n{}", format_tabs_text(&tabs));
                };
                self.mark_snap_dirty();
                crate::client::engage_agent_control();
                if !self.inspector.switch_tab(&tid).await {
                    return format!("error: could not switch to '{key}'\n{}", format_tabs_text(&tabs));
                }
                tokio::time::sleep(Duration::from_millis(80)).await;
                let mut out = format!("switched tab → {key}");
                if let Some(screen) = self.read_screen_text(None, 45).await {
                    let _ = write!(out, "\n{screen}");
                }
                out
            }
            "new" => {
                self.mark_snap_dirty();
                crate::client::engage_agent_control();
                let url = normalize_url(&args.url);
                let tab = self.inspector.new_tab(&url).await;
                if tab.is_null() {
                    return format!("error: failed opening tab {url}");
                }
                tokio::time::sleep(Duration::from_millis(120)).await;
                let tid = tab.get("id").and_then(Value::as_str).unwrap_or("");
                let tabs = self.inspector.list_tabs().await;
                let pos = tabs.iter().position(|t| t.get("id").and_then(Value::as_str) == Some(tid));
                let handle = pos.map(|i| format!("t{} ", i + 1)).unwrap_or_default();
                let mut out = format!("opened tab {handle}· {url}");
                if let Some(screen) = self.read_screen_text(None, 45).await {
                    let _ = write!(out, "\n{screen}");
                }
                out
            }
            "close" => {
                self.mark_snap_dirty();
                crate::client::engage_agent_control();
                let key = args.target_id.trim();
                let tid = if key.is_empty() {
                    None
                } else {
                    let tabs = self.inspector.list_tabs().await;
                    match resolve_tab_id(&tabs, key) {
                        Some(id) => Some(id),
                        None => return format!("error: tab '{key}' not found\n{}", format_tabs_text(&tabs)),
                    }
                };
                if !self.inspector.close_tab(tid.as_deref()).await {
                    return "error: could not close tab".to_string();
                }
                tokio::time::sleep(Duration::from_millis(80)).await;
                let mut out = if key.is_empty() {
                    "closed tab".to_string()
                } else {
                    format!("closed tab {key}")
                };
                if let Some(screen) = self.read_screen_text(None, 35).await {
                    let _ = write!(out, "\n{screen}");
                }
                out
            }
            "navigate" => {
                if args.url.trim().is_empty() {
                    return "error: missing url · provide url='https://example.com'".to_string();
                }
                self.mark_snap_dirty();
                crate::client::engage_agent_control();
                let url = normalize_url(&args.url);
                if !self.inspector.navigate(&url).await {
                    let tabs = format_tabs_text(&self.inspector.list_tabs().await);
                    return format!(
                        "error: no CDP browser tab available\n{tabs}\nhint: for Firefox/non-CDP browsers use display_act(steps=[{{\"action\":\"key\",\"combo\":\"ctrl+l\"}},{{\"action\":\"type\",\"text\":\"URL\",\"submit\":true}}])."
                    );
                }
                tokio::time::sleep(Duration::from_millis(120)).await;
                let mut out = format!("navigated → {url}");
                if let Some(screen) = self.read_screen_text(None, 45).await {
                    let _ = write!(out, "\n{screen}");
                }
                out
            }
            other => format!(
                "error: unknown tab action '{other}' · use action='list', 'navigate', 'new', 'switch', or 'close'"
            ),
        }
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
    fn format_app_line_is_compact_without_path_bloat() {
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
        let line = format_app_line(&entry);
        assert!(line.contains("Calculator · id=org.gnome.Calculator · gnome-calculator"));
        assert!(line.contains("[Utility]"));
        assert!(!line.contains("/usr/share/applications"));
    }

    #[test]
    fn format_act_text_is_one_line_for_one_step_and_surfaces_failures() {
        let k = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            format_act_text(1, &k(&["click"]), &["clicked left @(3,4)".to_string()], None),
            "clicked left @(3,4)"
        );
        assert_eq!(
            format_act_text(1, &k(&["drag"]), &[], Some(&(0, "error: boom".to_string()))),
            "error: boom"
        );
        assert_eq!(
            format_act_text(3, &k(&["a", "b", "c"]), &["x".into(), "y".into(), "z".into()], None),
            "3/3 ok · z"
        );
        let s = format_act_text(3, &k(&["click", "drag", "key"]), &["x".into()], Some(&(1, "boom".to_string())));
        assert_eq!(s, "error: 1/3 ok · step 1 (drag): boom");
    }

    #[test]
    fn step_actions_normalize_to_the_act_vocabulary() {
        assert_eq!(normalize_step_action("insta_click"), "click");
        assert_eq!(normalize_step_action("dblclick"), "double_click");
        assert_eq!(normalize_step_action("fill"), "set_text");
        assert_eq!(normalize_step_action("hotkey"), "key");
        assert_eq!(normalize_step_action("Button-Down"), "down");
        assert_eq!(normalize_step_action("stroke"), "stroke");
        assert_eq!(normalize_control_action("stop"), "invalid");
    }

    #[test]
    fn tool_schemas_carry_no_schemars_boilerplate() {
        for (name, schema) in [
            ("Step", schemars::schema_for!(Step)),
            ("ActArgs", schemars::schema_for!(ActArgs)),
            ("DisplayElementsArgs", schemars::schema_for!(DisplayElementsArgs)),
            ("AppsArgs", schemars::schema_for!(AppsArgs)),
        ] {
            let s = serde_json::to_string(&schema).unwrap();
            assert!(!s.contains("\"default\":null"), "{name}: {s}");
            assert!(!s.contains("\"format\""), "{name}: {s}");
            assert!(!s.contains("\"minimum\""), "{name}: {s}");
        }
        let step = serde_json::to_string(&schemars::schema_for!(Step)).unwrap();
        assert!(step.contains("\"null\""), "optional Step fields must stay nullable: {step}");
    }

    #[test]
    fn tab_handles_resolve_by_position_or_full_id() {
        let tabs = vec![json!({"id": "AAA111", "url": "https://a.test"}), json!({"id": "BBB222", "url": "https://b.test"})];
        assert_eq!(resolve_tab_id(&tabs, "t2").as_deref(), Some("BBB222"));
        assert_eq!(resolve_tab_id(&tabs, " t1 ").as_deref(), Some("AAA111"));
        assert_eq!(resolve_tab_id(&tabs, "AAA111").as_deref(), Some("AAA111"));
        assert_eq!(resolve_tab_id(&tabs, "t0"), None);
        assert_eq!(resolve_tab_id(&tabs, "t3"), None);
        assert_eq!(resolve_tab_id(&tabs, "zzz"), None);
    }

    #[test]
    fn dock_marks_running_apps_without_repeating_the_window_list() {
        let mk = |name: &str, id: &str, cmd: &str| DesktopEntry {
            id: id.into(),
            name: name.into(),
            generic_name: String::new(),
            comment: String::new(),
            exec: cmd.into(),
            command: cmd.into(),
            args: vec![],
            icon: String::new(),
            wm_class: String::new(),
            categories: vec![],
            mime_types: vec![],
            keywords: vec![],
            terminal: false,
            desktop_file: String::new(),
        };
        let items = vec![mk("Calculator", "org.gnome.Calculator", "gnome-calculator"), mk("Chromium", "chromium", "/usr/bin/chromium")];
        let wins = vec![json!({"id": 1, "app": "chromium", "title": "Wiki"})];
        let s = format_dock_text(&items, &wins);
        assert!(s.starts_with("dock (2 pinned, 1 windows)"));
        assert!(s.contains("\n  Calculator · gnome-calculator"));
        assert!(s.contains("\n* Chromium · /usr/bin/chromium"));
        assert!(!s.contains("Wiki"));
        assert_eq!(format_dock_text(&[], &[]), "dock (0 pinned, 0 windows)");
    }

    #[test]
    fn compact_status_windows_tabs_and_args_aliases() {
        let st = json!({
            "running": true,
            "compositor": "amice-desk",
            "pid": 42,
            "socket": "wayland-1",
            "version": "0.1.0",
            "agent_control": false,
            "agent_control_mode": "user",
            "meta": [{"app": "chromium", "debug_port": 9222}],
            "windows": {
                "active_window": {
                    "id": 2,
                    "app": "chromium",
                    "title": "Wayland",
                    "activated": true,
                    "bbox": [40, 36, 1200, 640],
                    "debug_protocol": "cdp",
                    "debug_port": 9222
                }
            }
        });
        let s = format_status_text(&st);
        assert!(s.contains("running · amice-desk (pid 42, wayland-1)"));
        assert!(s.contains("chromium (cdp:9222)"));
        assert!(s.contains("#2* chromium \"Wayland\" · 40,36 1200×640 · cdp:9222"));

        let tabs = format_tabs_text(&[json!({"active": true, "id": "T1", "title": "Wiki", "url": "https://en.wikipedia.org"})]);
        assert_eq!(tabs, "tabs (1)\nt1* \"Wiki\" · en.wikipedia.org");

        let parsed: DisplayElementsArgs = serde_json::from_value(json!({
            "query": "software",
            "detail": "colors,coords",
            "in": "screen",
            "ref": "e9"
        }))
        .unwrap();
        assert_eq!(parsed.find, "software");
        assert_eq!(parsed.detail, "colors,coords");
        assert_eq!(parsed.scope, "screen");
        assert_eq!(parsed.node_ref, "e9");
    }
}
