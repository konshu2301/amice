use std::future::Future;
use std::pin::Pin;

use atspi::{CoordType, State};
use atspi::connection::AccessibilityConnection;
use atspi::proxy::accessible::{AccessibleProxy, ObjectRefExt};
use atspi::proxy::proxy_ext::ProxyExt;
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
    "text box",
    "switch",
    "terminal",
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

/// The accessibility bus to read: only ever the private desktop's own one. There is no
/// fallback to the host's bus, which would expose the user's real applications.
pub fn resolve_atspi_bus_address(explicit: Option<&str>) -> Option<String> {
    if let Some(e) = explicit.filter(|e| !e.is_empty()) {
        return Some(e.to_string());
    }
    let st = display_status();
    if st.get("running").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    st["a11y"]["address"].as_str().filter(|s| !s.is_empty()).map(ToString::to_string)
}

async fn connect_atspi(bus_address: Option<&str>) -> Result<AccessibilityConnection, String> {
    let addr_str = resolve_atspi_bus_address(bus_address)
        .ok_or_else(|| "The private desktop has no accessibility bus".to_string())?;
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
        .filter(|&&(flag, _)| st_set.contains(flag))
        .map(|&(_, label)| label.to_string())
        .collect()
}

fn parent_pid(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

fn lineage(pid: u32) -> Vec<u32> {
    let mut chain = vec![pid];
    let mut cur = pid;
    for _ in 0..8 {
        match parent_pid(cur) {
            Some(p) if p > 1 => {
                chain.push(p);
                cur = p;
            }
            _ => break,
        }
    }
    chain
}

/// Same process, or one is an ancestor of the other (launcher scripts, wrappers).
pub fn pids_related(a: u32, b: u32) -> bool {
    a == b || lineage(a).contains(&b) || lineage(b).contains(&a)
}

async fn app_pid(dbus: &zbus::fdo::DBusProxy<'_>, app: &AccessibleProxy<'_>) -> Option<u32> {
    dbus.get_connection_unix_process_id(app.inner().destination().clone())
        .await
        .ok()
}

async fn find_application_by_pid<'a>(
    root: &AccessibleProxy<'a>,
    conn: &'a zbus::Connection,
    pid: u32,
) -> Option<AccessibleProxy<'a>> {
    let dbus = zbus::fdo::DBusProxy::new(conn).await.ok()?;
    let mut related = None;
    for aref in root.get_children().await.ok()? {
        if aref.is_null() {
            continue;
        }
        let Ok(app) = aref.into_accessible_proxy(conn).await else {
            continue;
        };
        let Some(p) = app_pid(&dbus, &app).await else {
            continue;
        };
        if p == pid {
            return Some(app);
        }
        if related.is_none() && pids_related(p, pid) {
            related = Some(app);
        }
    }
    related
}

/// Process id of the accessibility application whose name matches `app_name`.
pub async fn application_pid(app_name: &str, bus_address: Option<&str>) -> Option<u32> {
    let conn = connect_atspi(bus_address).await.ok()?;
    let root = desktop_proxy(&conn).await.ok()?;
    let app = find_application(&root, conn.connection(), app_name).await?;
    let dbus = zbus::fdo::DBusProxy::new(conn.connection()).await.ok()?;
    app_pid(&dbus, &app).await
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
    pid: Option<u32>,
    interactive_only: bool,
    max_depth: usize,
    bus_address: Option<&str>,
) -> Vec<Value> {
    dump_ui_tree_capped(app_name, pid, interactive_only, max_depth, 200, bus_address).await
}

pub async fn dump_ui_tree_capped(
    app_name: Option<&str>,
    pid: Option<u32>,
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

    let mut target_app = match pid {
        Some(p) => find_application_by_pid(&root, conn.connection(), p).await,
        None => None,
    };
    if target_app.is_none() {
        if let Some(pat) = app_name.filter(|s| !s.is_empty()) {
            target_app = find_application(&root, conn.connection(), pat).await;
        }
    }

    let app = match target_app {
        Some(a) => a,
        None => {
            if pid.is_some() || app_name.is_some_and(|s| !s.is_empty()) {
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
    // GTK4 reports positions from the window geometry; other toolkits from the whole surface.
    let geometry_based = match app.proxies().await {
        Ok(p) => match p.application().await {
            Ok(a) => {
                let name = a.toolkit_name().await.unwrap_or_default().to_lowercase();
                name.contains("gtk") && a.version().await.unwrap_or_default().starts_with('4')
            }
            Err(_) => false,
        },
        Err(_) => false,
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
            let first = results.len();
            let frame = win.name().await.unwrap_or_default();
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
            // Remember which window each element belongs to; the caller offsets per window.
            for item in &mut results[first..] {
                item["window"] = json!(frame);
                if geometry_based {
                    item["geometry_based"] = json!(true);
                }
            }
        }
    }
    results
}

pub async fn find_elements(
    query: &str,
    role: Option<&str>,
    app_name: Option<&str>,
    pid: Option<u32>,
    bus_address: Option<&str>,
) -> Vec<Value> {
    let elements = dump_ui_tree(app_name, pid, true, 50, bus_address).await;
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
