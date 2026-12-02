use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::atspi_client::{
    application_pid, dump_ui_tree as atspi_dump_ui_tree,
    dump_ui_tree_capped as atspi_dump_ui_tree_capped, find_elements as atspi_find_elements,
    pids_related,
};
use crate::cdp::{CdpClient, RefLookup};
use crate::colors::annotate_elements_and_layout;
use crate::display::{current_socket, status as display_status};
use crate::snapshot::Snapshot;
use crate::wm::{find_window, list_windows_async};

/// The `origin` of a resolved window context (`[0, 0]` when absent).
fn origin_of(ctx: &Value) -> [i32; 2] {
    [0, 1].map(|i| ctx["origin"][i].as_i64().unwrap_or(0) as i32)
}

/// Where the page's top-left corner is on screen, from the window box and the page's own
/// size: the side borders are equal, the bottom border is a little thicker than the side
/// ones (zero when maximized), and the browser toolbar takes up the rest of the height.
fn page_origin(win: &Value, m: [f64; 3]) -> [f64; 2] {
    let [dpr, iw, ih] = m;
    let Some(b) = win.get("bbox").and_then(Value::as_array).filter(|b| b.len() == 4) else {
        return [0.0, 0.0];
    };
    let [x, y, w, h] = [0, 1, 2, 3].map(|i| b[i].as_f64().unwrap_or(0.0));
    let left = ((w - iw * dpr) / 2.0).max(0.0);
    let bottom = if left > 1.0 { left + 3.0 } else { 0.0 };
    let top = (h - ih * dpr - bottom).max(0.0);
    [x + left, y + top]
}

/// Turn page (CSS px) boxes into desktop pixels.
fn css_to_screen(items: &mut [Value], dpr: f64, origin: [f64; 2]) {
    let px = |v: &Value, o: f64| v.as_f64().map(|n| json!((o + n * dpr).round() as i64));
    for item in items.iter_mut() {
        let Some(obj) = item.as_object_mut() else { continue };
        if let Some(b) = obj.get_mut("bbox").and_then(Value::as_array_mut).filter(|b| b.len() == 4) {
            let new = [px(&b[0], origin[0]), px(&b[1], origin[1]), px(&b[2], 0.0), px(&b[3], 0.0)];
            for (slot, v) in b.iter_mut().zip(new) {
                if let Some(v) = v {
                    *slot = v;
                }
            }
        }
        if let Some(c) = obj.get_mut("center").and_then(Value::as_array_mut).filter(|c| c.len() == 2) {
            let new = [px(&c[0], origin[0]), px(&c[1], origin[1])];
            for (slot, v) in c.iter_mut().zip(new) {
                if let Some(v) = v {
                    *slot = v;
                }
            }
        }
    }
}

/// Where accessibility coordinate (0, 0) of a window is on screen.
fn window_origin(w: &Value, geometry_based: bool) -> [i32; 2] {
    let pick = |key: &str| {
        w.get(key)
            .and_then(Value::as_array)
            .filter(|a| a.len() >= 2)
            .map(|a| [0, 1].map(|i| a[i].as_i64().unwrap_or(0) as i32))
    };
    let surface = if geometry_based { None } else { pick("surface_origin") };
    surface.or_else(|| pick("bbox")).unwrap_or([0, 0])
}

fn pid_of(w: &Value) -> Option<u32> {
    w.get("pid").and_then(Value::as_u64).map(|p| p as u32)
}

/// A ref that is currently on screen.
pub struct RefProbe {
    pub point: [i32; 2],
    /// What sits on top of it ("" when nothing does).
    pub by: String,
    /// `aria-expanded` / `<details>` state when the element has one.
    pub expanded: Option<bool>,
}

pub enum RefState {
    Visible(RefProbe),
    /// Exists but has no box: inside a closed menu or collapsed section.
    Hidden,
    Gone,
    NoBrowser,
}

fn ref_floor_path() -> std::path::PathBuf {
    crate::paths::runtime_dir().join("amice").join("ref_floor")
}

pub struct UnifiedInspector {
    cdp: Arc<Mutex<Option<CdpClient>>>,
    /// Next unused snapshot ref. Persisted under `$XDG_RUNTIME_DIR/amice/ref_floor` so restarts
    /// don't reset refs while a browser page remains open and later navigates.
    ref_floor: AtomicU32,
    /// element ref -> ref of the control that reveals it; survives across snapshots.
    openers: std::sync::Mutex<HashMap<u32, u32>>,
}

impl UnifiedInspector {
    pub fn new() -> Self {
        let initial = std::fs::read_to_string(ref_floor_path())
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&n| n >= 1)
            .unwrap_or(1);
        Self {
            cdp: Arc::new(Mutex::new(None)),
            ref_floor: AtomicU32::new(initial),
            openers: std::sync::Mutex::new(HashMap::new()),
        }
    }

    fn active_meta(&self, app_name: Option<&str>) -> Option<Value> {
        let st = display_status();
        if st.get("running").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let metas = st.get("meta").and_then(Value::as_array)?;
        if let Some(app) = app_name.filter(|s| !s.is_empty()) {
            let q = app.to_lowercase();
            for m in metas.iter().rev() {
                let m_app = m.get("app").and_then(Value::as_str).unwrap_or("").to_lowercase();
                if m_app.contains(&q) {
                    return Some(m.clone());
                }
            }
            return None;
        }
        metas.last().cloned()
    }

    async fn resolve_window_context(&self, app_name: Option<&str>) -> Value {
        let snap = list_windows_async(None).await;
        if snap.get("running").and_then(Value::as_bool) != Some(true) {
            return json!({
                "window": Value::Null,
                "active_window": Value::Null,
                "effective_app": app_name,
                "origin": [0, 0],
            });
        }
        let win_list = snap
            .get("windows")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let active_win = snap.get("active_window").cloned().unwrap_or(Value::Null);

        let (mut target_win, eff_app) = if let Some(app) = app_name.filter(|s| !s.is_empty()) {
            let tw = find_window(None, None, Some(app), &win_list).unwrap_or(Value::Null);
            (tw, Some(app.to_string()))
        } else {
            let tw = active_win.clone();
            let eff = tw
                .get("app")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| "shell".to_string());
            (tw, Some(eff))
        };

        // The window name did not match: find the accessibility app by name, then its window by pid.
        if target_win.is_null() {
            if let Some(app) = app_name.filter(|s| !s.is_empty()) {
                if let Some(p) = application_pid(app, None).await {
                    target_win = win_list
                        .iter()
                        .find(|w| pid_of(w) == Some(p))
                        .or_else(|| win_list.iter().find(|w| pid_of(w).is_some_and(|q| pids_related(p, q))))
                        .cloned()
                        .unwrap_or(Value::Null);
                }
            }
        }

        let mut origin = [0i32, 0i32];
        let is_min = target_win
            .get("minimized")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !target_win.is_null() && !is_min {
            origin = window_origin(&target_win, false);
        }

        json!({
            "window": target_win,
            "windows": win_list,
            "active_window": active_win,
            "effective_app": eff_app,
            "origin": origin,
        })
    }

    async fn ensure_cdp_for_port(&self, port: u16) -> CdpClient {
        let mut guard = self.cdp.lock().await;
        if let Some(existing) = guard.as_ref() {
            if existing.port == port {
                return existing.clone();
            }
        }
        let client = CdpClient::new(Some(port));
        *guard = Some(client.clone());
        client
    }

    async fn resolve_cdp_port(&self, app_name: Option<&str>, target_win: Option<&Value>) -> Option<u16> {
        if let Some(win) = target_win {
            if win.get("debug_protocol").and_then(Value::as_str) == Some("cdp") {
                if let Some(p) = win.get("debug_port").and_then(Value::as_u64) {
                    return Some(p as u16);
                }
            }
        }
        if let Some(meta) = self.active_meta(app_name) {
            if meta.get("debug_protocol").and_then(Value::as_str) == Some("cdp") {
                if let Some(p) = meta.get("debug_port").and_then(Value::as_u64) {
                    return Some(p as u16);
                }
            }
        }
        None
    }

    async fn get_any_cdp_client(&self) -> Option<CdpClient> {
        let snap = list_windows_async(None).await;
        if snap.get("ok").and_then(Value::as_bool) == Some(true) {
            if let Some(aw) = snap.get("active_window") {
                if aw.get("debug_protocol").and_then(Value::as_str) == Some("cdp") {
                    if let Some(p) = aw.get("debug_port").and_then(Value::as_u64) {
                        return Some(self.ensure_cdp_for_port(p as u16).await);
                    }
                }
            }
        }
        let st = display_status();
        if st.get("running").and_then(Value::as_bool) == Some(true) {
            if let Some(metas) = st.get("meta").and_then(Value::as_array) {
                for m in metas.iter().rev() {
                    if m.get("debug_protocol").and_then(Value::as_str) == Some("cdp") {
                        if let Some(p) = m.get("debug_port").and_then(Value::as_u64) {
                            return Some(self.ensure_cdp_for_port(p as u16).await);
                        }
                    }
                }
            }
        }
        None
    }

    fn shift_elements(items: &mut [Value], origin: [i32; 2]) {
        let [ox, oy] = origin;
        if ox == 0 && oy == 0 {
            return;
        }
        for item in items.iter_mut() {
            let Some(obj) = item.as_object_mut() else {
                continue;
            };
            if let Some(bbox) = obj.get_mut("bbox").and_then(Value::as_array_mut) {
                if bbox.len() == 4 {
                    if let (Some(x), Some(y)) = (bbox[0].as_i64(), bbox[1].as_i64()) {
                        bbox[0] = json!(x + ox as i64);
                        bbox[1] = json!(y + oy as i64);
                    }
                }
            }
            if let Some(center) = obj.get_mut("center").and_then(Value::as_array_mut) {
                if center.len() == 2 {
                    if let (Some(cx), Some(cy)) = (center[0].as_i64(), center[1].as_i64()) {
                        center[0] = json!(cx + ox as i64);
                        center[1] = json!(cy + oy as i64);
                    }
                }
            }
        }
    }

    /// Offset accessibility elements, each by the origin of the window it belongs to.
    fn shift_per_window(items: &mut [Value], default_win: &Value, wins: &[Value], pid: Option<u32>) {
        for item in items.iter_mut() {
            let (name, geometry_based) = match item.as_object_mut() {
                Some(o) => (
                    o.remove("window").and_then(|v| v.as_str().map(ToString::to_string)).unwrap_or_default(),
                    o.remove("geometry_based").and_then(|v| v.as_bool()).unwrap_or(false),
                ),
                None => continue,
            };
            let own = (!name.is_empty())
                .then(|| {
                    wins.iter().find(|w| {
                        w.get("title").and_then(Value::as_str) == Some(name.as_str())
                            && match (pid, pid_of(w)) {
                                (Some(a), Some(b)) => pids_related(a, b),
                                _ => true,
                            }
                    })
                })
                .flatten();
            let origin = match own.or((!default_win.is_null()).then_some(default_win)) {
                Some(w) => window_origin(w, geometry_based),
                None => [0, 0],
            };
            Self::shift_elements(std::slice::from_mut(item), origin);
        }
    }

    pub async fn inspect_with_context(
        &self,
        app_name: Option<&str>,
        interactive_only: bool,
        in_viewport_only: bool,
        query: Option<&str>,
        role: Option<&str>,
        include_colors: bool,
    ) -> Value {
        let ctx = self.resolve_window_context(app_name).await;
        let win = ctx.get("window").cloned().unwrap_or(Value::Null);
        let asks_shell = app_name.is_none_or(|a| matches!(a, "" | "shell" | "amice" | "desktop"));
        if win.is_null() && asks_shell {
            if let Some(res) = crate::client::shell_elements(query, role, in_viewport_only, include_colors) {
                return res;
            }
        }
        let active_window = ctx.get("active_window").cloned().unwrap_or(Value::Null);
        let eff_app = ctx
            .get("effective_app")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let wins: Vec<Value> = ctx["windows"].as_array().cloned().unwrap_or_default();
        let win_pid = pid_of(&win);

        if win.get("minimized").and_then(Value::as_bool) == Some(true) {
            let title = win
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| win.get("app").and_then(Value::as_str))
                .unwrap_or("window");
            return json!({
                "ok": true,
                "elements": [],
                "window": win,
                "active_window": active_window,
                "minimized": true,
                "warning": format!("Window '{title}' is minimized; unminimize or focus it to interact."),
            });
        }

        let eff_ref = eff_app.as_deref();
        let cdp_port = self
            .resolve_cdp_port(eff_ref, (!win.is_null()).then_some(&win))
            .await;

        let mut items: Vec<Value> = Vec::new();
        let mut cdp_layout: Option<Value> = None;
        let mut used_cdp_ok = false;
        let mut cdp_client: Option<CdpClient> = None;

        if let Some(port) = cdp_port {
            let client = self.ensure_cdp_for_port(port).await;
            cdp_client = Some(client.clone());
            if include_colors {
                if let Ok((els, layout)) = client
                    .find_elements_with_colors(query.unwrap_or(""), role)
                    .await
                {
                    items = els;
                    cdp_layout = Some(layout);
                    used_cdp_ok = true;
                }
            } else if let Some(q) = query.filter(|s| !s.is_empty()) {
                if let Ok(els) = client.find_elements(q, role, false).await {
                    items = els;
                    used_cdp_ok = true;
                }
            } else if let Ok(els) = client.dump_ui_tree(false).await {
                items = els;
                used_cdp_ok = true;
            }
        }

        if !used_cdp_ok {
            items = if let Some(q) = query.filter(|s| !s.is_empty()) {
                atspi_find_elements(q, role, eff_ref, win_pid, None).await
            } else if cdp_port.is_some() {
                atspi_dump_ui_tree_capped(eff_ref, win_pid, interactive_only, 12, 80, None).await
            } else {
                atspi_dump_ui_tree(eff_ref, win_pid, interactive_only, 50, None).await
            };
        }

        if in_viewport_only {
            items.retain(|it| it.get("in_viewport").and_then(Value::as_bool).unwrap_or(true));
        }

        match cdp_client.filter(|_| used_cdp_ok) {
            Some(client) => match client.viewport_metrics().await {
                Some(m) => {
                    let o = if win.is_null() { [0.0, 0.0] } else { page_origin(&win, m) };
                    css_to_screen(&mut items, m[0], o);
                }
                None => Self::shift_per_window(&mut items, &win, &wins, win_pid),
            },
            None => Self::shift_per_window(&mut items, &win, &wins, win_pid),
        }
        if !win.is_null() {
            crate::client::append_ssd_controls(&win, &mut items, query, role);
        }

        let mut out = serde_json::Map::new();
        out.insert("ok".to_string(), json!(true));
        out.insert("window".to_string(), win.clone());
        out.insert("active_window".to_string(), active_window);
        out.insert("minimized".to_string(), json!(false));

        if include_colors {
            let win_bbox_vec: Option<Vec<i32>> = win
                .get("bbox")
                .and_then(Value::as_array)
                .filter(|a| a.len() == 4)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_i64().map(|n| n as i32))
                        .collect()
                })
                .filter(|v: &Vec<i32>| v.len() == 4);

            let sock = current_socket();
            let mut layout = annotate_elements_and_layout(
                &mut items,
                win_bbox_vec.as_deref(),
                sock.as_deref(),
                cdp_layout.as_ref(),
            );
            if win.get("occluded").and_then(Value::as_bool) == Some(true) {
                if let Some(obj) = layout.as_object_mut() {
                    obj.insert("occluded".to_string(), json!(true));
                }
            }
            out.insert("layout_colors".to_string(), layout);
        }

        out.insert("elements".to_string(), Value::Array(items));
        Value::Object(out)
    }

    /// Capture the whole window as a hierarchical snapshot: the browser DOM when the window
    /// has a CDP port, otherwise the accessibility/shell tree.
    pub async fn capture_snapshot(
        &self,
        app_name: Option<&str>,
        include_text: bool,
        include_colors: bool,
    ) -> Result<Snapshot, String> {
        let req_app = app_name.unwrap_or("").trim();
        let ctx = self.resolve_window_context(app_name).await;
        let win = ctx.get("window").cloned().unwrap_or(Value::Null);
        if win.get("minimized").and_then(Value::as_bool) == Some(true) {
            return Err("window is minimized; call display_windows(action=\"unminimize\") first".to_string());
        }
        let eff_app = ctx
            .get("effective_app")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let label = win
            .get("app")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .or_else(|| eff_app.clone())
            .unwrap_or_else(|| "shell".to_string());
        if let Some(port) = self
            .resolve_cdp_port(eff_app.as_deref(), (!win.is_null()).then_some(&win))
            .await
        {
            let client = self.ensure_cdp_for_port(port).await;
            let base = self.ref_floor.load(Ordering::Relaxed);
            if let Ok(v) = client.snapshot(include_text, include_colors, base).await {
                let mut snap = Snapshot::from_page(&v, &label, req_app, include_text)?;
                if !snap.openers.is_empty() {
                    let mut g = self.openers.lock().unwrap_or_else(|e| e.into_inner());
                    if g.len() > 50_000 {
                        g.clear();
                    }
                    g.extend(snap.openers.iter().copied());
                }
                if let Some(max) = snap.nodes.iter().map(|n| n.r).max() {
                    let next = max.saturating_add(1);
                    let prev = self.ref_floor.fetch_max(next, Ordering::Relaxed);
                    if next > prev {
                        let path = ref_floor_path();
                        if let Some(p) = path.parent() {
                            let _ = std::fs::create_dir_all(p);
                        }
                        let _ = std::fs::write(&path, next.to_string());
                    }
                }
                match client.viewport_metrics().await {
                    Some(m) => {
                        let o = if win.is_null() { [0.0, 0.0] } else { page_origin(&win, m) };
                        snap.shift_to_screen(m[0], o);
                    }
                    None => {
                        let o = origin_of(&ctx);
                        snap.shift_to_screen(1.0, [o[0] as f64, o[1] as f64]);
                    }
                }
                return Ok(snap);
            }
        }
        let res = self
            .inspect_with_context(app_name, true, false, None, None, include_colors)
            .await;
        let items = res.get("elements").and_then(Value::as_array).cloned().unwrap_or_default();
        let title = win.get("title").and_then(Value::as_str).unwrap_or("").to_string();
        let mut size = win
            .get("client_size")
            .and_then(Value::as_array)
            .filter(|a| a.len() == 2)
            .map(|a| [0, 1].map(|i| a[i].as_i64().unwrap_or(0) as i32))
            .unwrap_or([0, 0]);
        if size == [0, 0] {
            if let Some(st) = crate::client::state(None) {
                let w = st["output"]["width"].as_i64().unwrap_or(0) as i32;
                let h = st["output"]["height"].as_i64().unwrap_or(0) as i32;
                if w > 0 && h > 0 {
                    size = [w, h];
                }
            }
        }
        Ok(Snapshot::from_items_with_layout(
            &items,
            &label,
            req_app,
            &title,
            size,
            res.get("layout_colors"),
        ))
    }

    /// Resolve a browser snapshot ref to a point on screen, scrolling to it if needed.
    /// Controls that must be opened to reveal `r`, nearest first.
    pub fn opener_chain(&self, r: u32) -> Vec<u32> {
        let g = self.openers.lock().unwrap_or_else(|e| e.into_inner());
        crate::snapshot::opener_chain(&g, r)
    }

    /// Where a browser snapshot ref is now (scrolling it into view if needed).
    pub async fn probe_ref(&self, r: u32, app_name: Option<&str>) -> RefState {
        let ctx = self.resolve_window_context(app_name).await;
        let win = ctx.get("window").cloned().unwrap_or(Value::Null);
        let eff_app = ctx.get("effective_app").and_then(Value::as_str).map(ToString::to_string);
        let client = match self
            .resolve_cdp_port(eff_app.as_deref(), (!win.is_null()).then_some(&win))
            .await
        {
            Some(port) => Some(self.ensure_cdp_for_port(port).await),
            None => self.get_any_cdp_client().await,
        };
        let Some(client) = client else {
            return RefState::NoBrowser;
        };
        match client.scroll_ref_into_view(r).await {
            RefLookup::Gone => RefState::Gone,
            RefLookup::Hidden => RefState::Hidden,
            RefLookup::At { point: c, by, expanded } => {
                let point = match client.viewport_metrics().await {
                    Some(m) => {
                        let o = page_origin(&ctx["window"], m);
                        [0, 1].map(|i| (o[i] + c[i] as f64 * m[0]).round() as i32)
                    }
                    None => {
                        let o = origin_of(&ctx);
                        [c[0] + o[0], c[1] + o[1]]
                    }
                };
                RefState::Visible(RefProbe { point, by, expanded })
            }
        }
    }

    pub async fn scroll_into_view(&self, element: &mut Value, app_name: Option<&str>) -> Option<[i32; 2]> {
        let client = self.get_any_cdp_client().await?;
        let id = element.get("id").and_then(Value::as_i64)?;
        let new_center = client.scroll_into_view(id).await?;
        let ctx = self.resolve_window_context(app_name).await;
        let shifted = match client.viewport_metrics().await {
            Some(m) => {
                let o = page_origin(&ctx["window"], m);
                [0, 1].map(|i| (o[i] + new_center[i] as f64 * m[0]).round() as i32)
            }
            None => {
                let origin = origin_of(&ctx);
                [new_center[0] + origin[0], new_center[1] + origin[1]]
            }
        };
        if let Some(obj) = element.as_object_mut() {
            obj.insert("center".to_string(), json!(shifted));
            obj.insert("in_viewport".to_string(), json!(true));
        }
        Some(shifted)
    }

    pub async fn list_tabs(&self) -> Vec<Value> {
        let Some(client) = self.get_any_cdp_client().await else {
            return Vec::new();
        };
        client.list_tabs().await.unwrap_or_default()
    }

    pub async fn switch_tab(&self, target_id: &str) -> bool {
        let Some(mut client) = self.get_any_cdp_client().await else {
            return false;
        };
        let ok = client.switch_tab(target_id).await;
        if ok {
            *self.cdp.lock().await = Some(client);
        }
        ok
    }

    pub async fn new_tab(&self, url: &str) -> Value {
        let Some(mut client) = self.get_any_cdp_client().await else {
            return json!({"ok": false, "error": "Not supported on current application"});
        };
        match client.new_tab(url).await {
            Ok(tab) => {
                client.wait_ready(1500).await;
                *self.cdp.lock().await = Some(client);
                tab
            }
            Err(e) => json!({"ok": false, "error": e}),
        }
    }

    pub async fn close_tab(&self, target_id: Option<&str>) -> bool {
        let Some(mut client) = self.get_any_cdp_client().await else {
            return false;
        };
        let ok = client.close_tab(target_id).await;
        if ok {
            *self.cdp.lock().await = Some(client);
        }
        ok
    }

    pub async fn navigate(&self, url: &str) -> bool {
        let Some(client) = self.get_any_cdp_client().await else {
            return false;
        };
        let ok = client.navigate(url).await;
        if ok {
            client.wait_ready(1500).await;
        }
        ok
    }
}
