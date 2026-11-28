use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::atspi_client::{
    dump_ui_tree as atspi_dump_ui_tree, dump_ui_tree_capped as atspi_dump_ui_tree_capped,
    find_elements as atspi_find_elements,
};
use crate::cdp::CdpClient;
use crate::colors::annotate_elements_and_layout;
use crate::display::status as display_status;
use crate::wm::{find_window, list_windows_async};

pub struct UnifiedInspector {
    cdp: Arc<Mutex<Option<CdpClient>>>,
}

impl UnifiedInspector {
    pub fn new() -> Self {
        Self {
            cdp: Arc::new(Mutex::new(None)),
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

        let (target_win, eff_app) = if let Some(app) = app_name.filter(|s| !s.is_empty()) {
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

        let mut origin = [0i32, 0i32];
        let is_min = target_win
            .get("minimized")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !target_win.is_null() && !is_min {
            if let Some(bbox) = target_win.get("bbox").and_then(Value::as_array) {
                if bbox.len() == 4 {
                    origin[0] = bbox[0].as_i64().unwrap_or(0) as i32;
                    origin[1] = bbox[1].as_i64().unwrap_or(0) as i32;
                }
            }
        }

        json!({
            "window": target_win,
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
        let origin = ctx
            .get("origin")
            .and_then(Value::as_array)
            .filter(|a| a.len() == 2)
            .map(|a| [a[0].as_i64().unwrap_or(0) as i32, a[1].as_i64().unwrap_or(0) as i32])
            .unwrap_or([0, 0]);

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

        if let Some(port) = cdp_port {
            let client = self.ensure_cdp_for_port(port).await;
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
                atspi_find_elements(q, role, eff_ref, None).await
            } else if cdp_port.is_some() {
                atspi_dump_ui_tree_capped(eff_ref, interactive_only, 12, 80, None).await
            } else {
                atspi_dump_ui_tree(eff_ref, interactive_only, 50, None).await
            };
        }

        if in_viewport_only {
            items.retain(|it| it.get("in_viewport").and_then(Value::as_bool).unwrap_or(true));
        }

        Self::shift_elements(&mut items, origin);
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

            let sock = display_status()
                .get("socket")
                .and_then(Value::as_str)
                .map(ToString::to_string);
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

    pub async fn scroll_into_view(&self, element: &mut Value, app_name: Option<&str>) -> Option<[i32; 2]> {
        let client = self.get_any_cdp_client().await?;
        let id = element.get("id").and_then(Value::as_i64)?;
        let new_center = client.scroll_into_view(id).await?;
        let ctx = self.resolve_window_context(app_name).await;
        let origin = ctx
            .get("origin")
            .and_then(Value::as_array)
            .filter(|a| a.len() == 2)
            .map(|a| [a[0].as_i64().unwrap_or(0) as i32, a[1].as_i64().unwrap_or(0) as i32])
            .unwrap_or([0, 0]);
        let shifted = [new_center[0] + origin[0], new_center[1] + origin[1]];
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
        client.navigate(url).await
    }
}
