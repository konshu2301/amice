use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;

use atspi::{CoordType, ObjectRefOwned, State};
use atspi::connection::AccessibilityConnection;
use atspi::proxy::accessible::{AccessibleProxy, ObjectRefExt};
use atspi::proxy::proxy_ext::ProxyExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zbus::proxy::CacheProperties;

use crate::display::status as display_status;

const INTERACTIVE_ROLES: &[&str] = &[
    "button",
    "push button",
    "toggle button",
    "radio button",
    "check box",
    "entry",
    "password text",
    "text",
    "paragraph",
    "heading",
    "link",
    "menu item",
    "check menu item",
    "radio menu item",
    "combo box",
    "list item",
    "page tab",
    "slider",
    "spin button",
    "scroll bar",
    "tree table",
    "table cell",
    "static",
    "label",
    "document web",
    "dialog",
    "alert",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AtspiFrameInfo {
    pub app_name: String,
    pub title: String,
    pub bbox: [i32; 4],
    pub size: [i32; 2],
    pub states: Vec<String>,
    pub has_ssd: bool,
}

pub fn resolve_atspi_bus_address(explicit: Option<&str>) -> String {
    if let Some(e) = explicit {
        if !e.is_empty() {
            return e.to_string();
        }
    }
    let st = display_status();
    if st.get("running").and_then(Value::as_bool) == Some(true) {
        let metas = st.get("meta").and_then(Value::as_array);
        let latest = metas.and_then(|arr| arr.last());
        let is_confined = latest
            .map(|m| {
                m.get("is_snap").and_then(Value::as_bool).unwrap_or(false)
                    || m.get("is_flatpak").and_then(Value::as_bool).unwrap_or(false)
            })
            .unwrap_or(false);
        let private_a11y = st
            .get("a11y")
            .and_then(|a| a.get("address"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        if !is_confined {
            if let Some(addr) = private_a11y {
                return addr.to_string();
            }
        }
    }
    if let Ok(env_addr) = std::env::var("AT_SPI_BUS_ADDRESS") {
        if !env_addr.is_empty() {
            return env_addr;
        }
    }
    let uid = nix::unistd::getuid();
    for cand in [
        format!("/run/user/{uid}/at-spi/bus_0"),
        format!("/run/user/{uid}/at-spi/bus"),
    ] {
        if std::path::Path::new(&cand).exists() {
            return format!("unix:path={cand}");
        }
    }
    format!("unix:path=/run/user/{uid}/at-spi/bus_0")
}

async fn connect_atspi(bus_address: Option<&str>) -> Result<AccessibilityConnection, String> {
    let addr_str = resolve_atspi_bus_address(bus_address);
    let addr: zbus::Address = addr_str
        .parse()
        .map_err(|e| format!("Invalid AT-SPI address '{addr_str}': {e}"))?;
    AccessibilityConnection::from_address(addr)
        .await
        .map_err(|e| format!("AT-SPI bus connection failed ({addr_str}): {e}"))
}

async fn desktop_proxy(conn: &AccessibilityConnection) -> Result<AccessibleProxy<'_>, String> {
    AccessibleProxy::builder(conn.connection())
        .destination("org.a11y.atspi.Registry")
        .map_err(|e| e.to_string())?
        .path("/org/a11y/atspi/accessible/root")
        .map_err(|e| e.to_string())?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|e| e.to_string())
}

async fn get_bbox(node: &AccessibleProxy<'_>) -> [i32; 4] {
    let Ok(proxies) = node.proxies().await else {
        return [0, 0, 0, 0];
    };
    let Ok(comp) = proxies.component().await else {
        return [0, 0, 0, 0];
    };
    let mut rect = comp.get_extents(CoordType::Screen).await.unwrap_or((0, 0, 0, 0));
    if (rect.0 == 0 && rect.1 == 0) || rect.0 <= -100_000 || rect.1 <= -100_000 {
        if let Ok(win_rect) = comp.get_extents(CoordType::Window).await {
            if win_rect.0 > -100_000 && win_rect.1 > -100_000 && (win_rect.0 != 0 || win_rect.1 != 0) {
                rect = win_rect;
            }
        }
    }
    if rect.0 <= -100_000 || rect.1 <= -100_000 {
        return [0, 0, 0, 0];
    }
    [rect.0, rect.1, rect.2, rect.3]
}

async fn get_states(node: &AccessibleProxy<'_>) -> Vec<String> {
    let Ok(st_set) = node.get_state().await else {
        return Vec::new();
    };
    let checks = [
        (State::Visible, "VISIBLE"),
        (State::Showing, "SHOWING"),
        (State::Focused, "FOCUSED"),
        (State::Focusable, "FOCUSABLE"),
        (State::Checked, "CHECKED"),
        (State::Editable, "EDITABLE"),
        (State::Enabled, "ENABLED"),
        (State::Sensitive, "SENSITIVE"),
        (State::Active, "ACTIVE"),
    ];
    checks
        .iter()
        .filter_map(|&(flag, label)| st_set.contains(flag).then(|| label.to_string()))
        .collect()
}

async fn has_csd_header(win_node: &AccessibleProxy<'_>, conn: &zbus::Connection) -> bool {
    let mut queue: VecDeque<ObjectRefOwned> = VecDeque::new();
    if let Ok(children) = win_node.get_children().await {
        queue.extend(children);
    }
    let mut seen = 0usize;
    for _ in 0..18 {
        if queue.is_empty() || seen >= 2000 {
            break;
        }
        let level_len = queue.len();
        for _ in 0..level_len {
            let Some(obj_ref) = queue.pop_front() else {
                break;
            };
            seen += 1;
            if seen >= 2000 {
                break;
            }
            if obj_ref.is_null() {
                continue;
            }
            let Ok(child) = obj_ref.into_accessible_proxy(conn).await else {
                continue;
            };
            let role = child
                .get_role_name()
                .await
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            let name = child.name().await.unwrap_or_default().trim().to_lowercase();
            if matches!(role.as_str(), "header bar" | "title bar" | "page tab list") {
                return true;
            }
            if matches!(role.as_str(), "push button" | "button")
                && matches!(name.as_str(), "minimize" | "maximize" | "restore" | "close")
            {
                return true;
            }
            if let Ok(grandchildren) = child.get_children().await {
                queue.extend(grandchildren);
            }
        }
    }
    false
}

pub async fn list_window_frames(bus_address: Option<&str>) -> Vec<AtspiFrameInfo> {
    let Ok(conn) = connect_atspi(bus_address).await else {
        return Vec::new();
    };
    let Ok(root) = desktop_proxy(&conn).await else {
        return Vec::new();
    };
    let Ok(app_refs) = root.get_children().await else {
        return Vec::new();
    };

    let mut frames = Vec::new();
    for app_ref in app_refs {
        if app_ref.is_null() {
            continue;
        }
        let Ok(app_proxy) = app_ref.into_accessible_proxy(conn.connection()).await else {
            continue;
        };
        let app_name = app_proxy.name().await.unwrap_or_default();
        let Ok(win_refs) = app_proxy.get_children().await else {
            continue;
        };
        for wref in win_refs {
            if wref.is_null() {
                continue;
            }
            let Ok(win) = wref.into_accessible_proxy(conn.connection()).await else {
                continue;
            };
            let title = win.name().await.unwrap_or_default();
            let bbox = get_bbox(&win).await;
            let raw_states = get_states(&win).await;
            let states: Vec<String> = raw_states
                .into_iter()
                .map(|s| s.to_lowercase())
                .collect();
            let has_csd = has_csd_header(&win, conn.connection()).await;
            frames.push(AtspiFrameInfo {
                app_name: app_name.clone(),
                title,
                bbox,
                size: [bbox[2], bbox[3]],
                states,
                has_ssd: !has_csd,
            });
        }
    }
    frames
}

async fn find_application<'a>(
    root: &AccessibleProxy<'a>,
    conn: &'a zbus::Connection,
    pattern: &str,
) -> Option<AccessibleProxy<'a>> {
    let app_refs = root.get_children().await.ok()?;
    let pat = pattern.to_lowercase();
    let mut apps: Vec<(String, AccessibleProxy<'a>)> = Vec::new();
    for aref in app_refs {
        if aref.is_null() {
            continue;
        }
        if let Ok(app) = aref.into_accessible_proxy(conn).await {
            let name = app.name().await.unwrap_or_default();
            if name.eq_ignore_ascii_case(&pat) {
                return Some(app);
            }
            apps.push((name, app));
        }
    }
    for (name, app) in apps {
        if name.to_lowercase().contains(&pat) {
            return Some(app);
        }
    }
    None
}

async fn node_text_fallback(node: &AccessibleProxy<'_>) -> String {
    let Ok(proxies) = node.proxies().await else {
        return String::new();
    };
    let Ok(txt) = proxies.text().await else {
        return String::new();
    };
    txt.get_text(0, -1)
        .await
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn walk_node<'a>(
    node: AccessibleProxy<'a>,
    conn: &'a zbus::Connection,
    depth: usize,
    max_depth: usize,
    max_nodes: usize,
    interactive_only: bool,
    results: &'a mut Vec<Value>,
) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        if depth > max_depth || results.len() >= max_nodes {
            return;
        }
        let mut name = node.name().await.unwrap_or_default().trim().to_string();
        if name.is_empty() {
            name = node_text_fallback(&node).await;
        }
        let role = node
            .get_role_name()
            .await
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let desc = node.description().await.unwrap_or_default().trim().to_string();
        let bbox = get_bbox(&node).await;
        let states = get_states(&node).await;

        let is_candidate = if interactive_only {
            INTERACTIVE_ROLES.contains(&role.as_str()) || !name.is_empty()
        } else {
            true
        };

        if is_candidate && bbox[2] > 0 && bbox[3] > 0 {
            let cx = bbox[0] + bbox[2] / 2;
            let cy = bbox[1] + bbox[3] / 2;
            let in_vp = states.iter().any(|s| s == "SHOWING")
                && (bbox[0] + bbox[2] > 0)
                && (bbox[1] + bbox[3] > 0);
            let id = results.len();
            results.push(json!({
                "id": id,
                "name": name,
                "role": role,
                "description": desc,
                "bbox": bbox,
                "center": [cx, cy],
                "states": states,
                "in_viewport": in_vp,
                "depth": depth,
            }));
            if results.len() >= max_nodes {
                return;
            }
        }

        if let Ok(children) = node.get_children().await {
            for ch in children {
                if results.len() >= max_nodes {
                    break;
                }
                if ch.is_null() {
                    continue;
                }
                if let Ok(ch_proxy) = ch.into_accessible_proxy(conn).await {
                    walk_node(
                        ch_proxy,
                        conn,
                        depth + 1,
                        max_depth,
                        max_nodes,
                        interactive_only,
                        results,
                    )
                    .await;
                }
            }
        }
    })
}

pub async fn dump_ui_tree(
    app_name: Option<&str>,
    interactive_only: bool,
    max_depth: usize,
    bus_address: Option<&str>,
) -> Vec<Value> {
    dump_ui_tree_capped(app_name, interactive_only, max_depth, 200, bus_address).await
}

pub async fn dump_ui_tree_capped(
    app_name: Option<&str>,
    interactive_only: bool,
    max_depth: usize,
    max_nodes: usize,
    bus_address: Option<&str>,
) -> Vec<Value> {
    let Ok(conn) = connect_atspi(bus_address).await else {
        return Vec::new();
    };
    let Ok(root) = desktop_proxy(&conn).await else {
        return Vec::new();
    };

    let target_app = if let Some(pat) = app_name.filter(|s| !s.is_empty()) {
        find_application(&root, conn.connection(), pat).await
    } else {
        None
    };

    let app = match target_app {
        Some(a) => a,
        None => {
            if app_name.is_some_and(|s| !s.is_empty()) {
                return Vec::new();
            }
            let Ok(children) = root.get_children().await else {
                return Vec::new();
            };
            let mut chosen = None;
            let mut first = None;
            for ch in children {
                if ch.is_null() {
                    continue;
                }
                if let Ok(ap) = ch.into_accessible_proxy(conn.connection()).await {
                    if first.is_none() {
                        first = Some(ap.clone());
                    }
                    if ap.child_count().await.unwrap_or(0) > 0 {
                        chosen = Some(ap);
                        break;
                    }
                }
            }
            match chosen.or(first) {
                Some(a) => a,
                None => return Vec::new(),
            }
        }
    };

    let Ok(wins) = app.get_children().await else {
        return Vec::new();
    };
    let mut results = Vec::new();
    for wref in wins {
        if results.len() >= max_nodes {
            break;
        }
        if wref.is_null() {
            continue;
        }
        if let Ok(win) = wref.into_accessible_proxy(conn.connection()).await {
            walk_node(
                win,
                conn.connection(),
                0,
                max_depth,
                max_nodes,
                interactive_only,
                &mut results,
            )
            .await;
        }
    }
    results
}

pub async fn find_elements(
    query: &str,
    role: Option<&str>,
    app_name: Option<&str>,
    bus_address: Option<&str>,
) -> Vec<Value> {
    let elements = dump_ui_tree(app_name, true, 50, bus_address).await;
    let q = query.trim().to_lowercase();
    let role_filter = role.map(|r| r.to_lowercase());

    let mut exact = Vec::new();
    let mut name_matches = Vec::new();
    let mut desc_matches = Vec::new();

    for el in elements {
        let name = el
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        let desc = el
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        let el_role = el
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();

        if let Some(rf) = &role_filter {
            if !el_role.contains(rf.as_str()) {
                continue;
            }
        }

        if q == name {
            exact.push(el);
        } else if name.contains(&q) {
            name_matches.push(el);
        } else if desc.contains(&q) {
            desc_matches.push(el);
        }
    }

    let sort_vp = |v: &mut Vec<Value>| {
        v.sort_by_key(|el| !el.get("in_viewport").and_then(Value::as_bool).unwrap_or(true));
    };
    sort_vp(&mut exact);
    sort_vp(&mut name_matches);
    sort_vp(&mut desc_matches);

    exact.extend(name_matches);
    exact.extend(desc_matches);
    exact
}
