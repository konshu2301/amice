//! One-line text renderers for tool replies: the compact, LLM-facing output grammar.

use std::fmt::Write as _;

use serde_json::Value;

use crate::launcher::DesktopEntry;
use crate::paths::get_version;
use crate::snapshot;

pub(super) fn format_app_line(app: &DesktopEntry) -> String {
    let mut s = format!("{} · id={} · {}", app.name, app.id, app.exec);
    if !app.comment.is_empty() {
        let _ = write!(s, " · \"{}\"", snapshot::clip(&app.comment, 50));
    }
    if !app.categories.is_empty() {
        let _ = write!(s, " [{}]", app.categories.join(","));
    }
    s
}

/// `detail` tokens -> (colors, coords). Unknown tokens are an error so typos are not silent.
pub(super) fn parse_detail(detail: &str) -> Result<(bool, bool), String> {
    let (mut colors, mut coords) = (false, false);
    for tok in detail.split(',').map(|t| t.trim().to_ascii_lowercase()).filter(|t| !t.is_empty()) {
        match tok.as_str() {
            t if t.starts_with("color") => colors = true,
            t if t.starts_with("coord") => coords = true,
            other => {
                return Err(format!("error: unknown detail '{other}' · use 'colors', 'coords' or 'colors,coords'"));
            }
        }
    }
    Ok((colors, coords))
}

/// Reject crops that are empty or start off-screen.
pub(super) fn check_crop(crop: [i32; 4]) -> Result<(), String> {
    let [x, y, w, h] = crop;
    if w <= 0 || h <= 0 || x < 0 || y < 0 {
        return Err(format!("error: invalid crop {crop:?} · use crop=[x,y,w,h] with x,y >= 0 and w,h > 0"));
    }
    Ok(())
}

/// Pinned apps first (stable), then one page. Returns (page, total matches).
pub(super) fn page_apps(
    mut matches: Vec<DesktopEntry>,
    pinned: &std::collections::HashSet<String>,
    skip: usize,
    limit: usize,
) -> (Vec<DesktopEntry>, usize) {
    if !pinned.is_empty() {
        matches.sort_by_key(|m| !pinned.contains(&m.id));
    }
    let total = matches.len();
    (matches.into_iter().skip(skip).take(limit.max(1)).collect(), total)
}

/// One compact line per app: `name · id`, `* ` prefix when pinned.
pub(super) fn format_app_compact(app: &DesktopEntry, pinned: bool) -> String {
    format!("{}{} · {}", if pinned { "* " } else { "" }, app.name, app.id)
}

/// True when a pinned dock entry has an open window (matched on name, id or executable).
pub(super) fn dock_entry_running(app: &DesktopEntry, wins: &[Value]) -> bool {
    let base = app.command.rsplit('/').next().unwrap_or("").to_lowercase();
    let keys = [app.name.to_lowercase(), app.id.to_lowercase(), base];
    wins.iter().any(|w| {
        let a = w.get("app").and_then(Value::as_str).unwrap_or("").to_lowercase();
        a.len() >= 3 && keys.iter().any(|k| k.len() >= 3 && (k.contains(&a) || a.contains(k.as_str())))
    })
}

pub(super) fn format_dock_text(items: &[DesktopEntry], wins: &[Value]) -> String {
    let mut out = format!("dock ({} pinned, {} windows)", items.len(), wins.len());
    for it in items {
        let mark = if dock_entry_running(it, wins) { '*' } else { ' ' };
        let _ = write!(out, "\n{mark} {} · {}", it.name, it.exec);
    }
    if !items.is_empty() {
        out.push_str("\n* = running · display_windows() lists windows");
    }
    out
}

pub(super) fn format_window_line(w: &Value) -> String {
    let id = w.get("id").and_then(Value::as_i64).unwrap_or(0);
    let star = if w.get("activated").and_then(Value::as_bool) == Some(true) {
        "*"
    } else {
        ""
    };
    let app = w.get("app").and_then(Value::as_str).unwrap_or("app");
    let title = snapshot::clip(w.get("title").and_then(Value::as_str).unwrap_or(""), 50);
    let mut s = format!("#{id}{star} {app}");
    if !title.is_empty() {
        let _ = write!(s, " \"{title}\"");
    }
    if let Some(b) = w.get("bbox").and_then(Value::as_array).filter(|b| b.len() == 4) {
        let [x, y, bw, bh] = [0, 1, 2, 3].map(|k| b[k].as_i64().unwrap_or(0));
        let _ = write!(s, " · {x},{y} {bw}×{bh}");
    }
    if w.get("debug_protocol").and_then(Value::as_str) == Some("cdp") {
        if let Some(p) = w.get("debug_port").and_then(Value::as_u64) {
            let _ = write!(s, " · cdp:{p}");
        }
    }
    let mut flags = Vec::new();
    for (k, lbl) in [
        ("minimized", "minimized"),
        ("maximized", "maximized"),
        ("fullscreen", "fullscreen"),
        ("occluded", "occluded"),
    ] {
        if w.get(k).and_then(Value::as_bool) == Some(true) {
            flags.push(lbl);
        }
    }
    if !flags.is_empty() {
        let _ = write!(s, " [{}]", flags.join(","));
    }
    s
}

pub(super) fn format_windows_text(snap: &Value) -> String {
    if snap.get("running").and_then(Value::as_bool) != Some(true) {
        return "stopped · call display_session(action=\"start\") or display_apps(action=\"launch\", ...)".to_string();
    }
    if snap.get("ok").and_then(Value::as_bool) != Some(true) {
        let err = snap.get("error").and_then(Value::as_str).unwrap_or("failed reading windows");
        return format!("error: {err}");
    }
    let ow = snap["output"]["width"].as_i64().unwrap_or(1280);
    let oh = snap["output"]["height"].as_i64().unwrap_or(720);
    let wins = snap.get("windows").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let min_c = snap.get("minimized_count").and_then(Value::as_u64).unwrap_or(0);
    let mut out = format!(
        "{ow}x{oh} · {} window{} ({min_c} minimized)",
        wins.len(),
        if wins.len() == 1 { "" } else { "s" }
    );
    for w in wins {
        out.push('\n');
        out.push_str(&format_window_line(w));
    }
    out
}

pub(super) fn format_status_text(st: &Value) -> String {
    if st.get("running").and_then(Value::as_bool) != Some(true) {
        return "stopped · call display_session(action=\"start\") or display_apps(action=\"launch\", query=\"...\")".to_string();
    }
    let comp = st.get("compositor").and_then(Value::as_str).unwrap_or("amice-desk");
    let pid = st.get("pid").and_then(Value::as_u64).unwrap_or(0);
    let sock = st.get("socket").and_then(Value::as_str).unwrap_or("?");
    let ver = st.get("version").and_then(Value::as_str).unwrap_or("");
    let ctrl_locked = st.get("agent_control").and_then(Value::as_bool) == Some(true);
    let ctrl_mode = st.get("agent_control_mode").and_then(Value::as_str).unwrap_or("user");
    let mut out = format!(
        "running · {comp} (pid {pid}, {sock}) · v{ver} · control: {}{}",
        if ctrl_locked { "agent" } else { "user" },
        if ctrl_mode != "user" && !ctrl_locked {
            format!(" ({ctrl_mode})")
        } else {
            String::new()
        }
    );
    if let Some(metas) = st.get("meta").and_then(Value::as_array) {
        let app_list: Vec<String> = metas
            .iter()
            .filter_map(|m| {
                let a = m.get("app").and_then(Value::as_str)?;
                if let Some(p) = m.get("debug_port").and_then(Value::as_u64) {
                    Some(format!("{a} (cdp:{p})"))
                } else {
                    Some(a.to_string())
                }
            })
            .collect();
        if !app_list.is_empty() {
            let _ = write!(out, "\napps: {}", app_list.join(", "));
        }
    }
    if let Some(w) = st.get("windows").and_then(|v| v.get("active_window")).filter(|v| v.is_object()) {
        let _ = write!(out, "\nactive: {}", format_window_line(w));
    } else if let Some(c) = st.get("windows").and_then(|v| v.get("count")).and_then(Value::as_u64) {
        let min_c = st.get("windows").and_then(|v| v.get("minimized_count")).and_then(Value::as_u64).unwrap_or(0);
        let _ = write!(out, "\nwindows: {c} ({min_c} minimized)");
    }
    out
}

pub(super) fn format_tabs_text(tabs: &[Value]) -> String {
    if tabs.is_empty() {
        return "tabs (0) · no CDP browser tabs".to_string();
    }
    let mut out = format!("tabs ({})", tabs.len());
    for (i, t) in tabs.iter().enumerate() {
        let star = if t.get("active").and_then(Value::as_bool) == Some(true) { "*" } else { "" };
        let title = snapshot::clip(t.get("title").and_then(Value::as_str).unwrap_or(""), 50);
        let url = snapshot::short_url(t.get("url").and_then(Value::as_str).unwrap_or(""));
        let _ = write!(out, "\nt{}{star} \"{title}\" · {url}", i + 1);
    }
    out
}

/// `"t2"` (position in the last `list`) or a full CDP target id to the target id.
pub(super) fn resolve_tab_id(tabs: &[Value], key: &str) -> Option<String> {
    let key = key.trim();
    let by_index = key
        .strip_prefix('t')
        .and_then(|n| n.parse::<usize>().ok())
        .and_then(|n| n.checked_sub(1))
        .and_then(|i| tabs.get(i));
    by_index
        .or_else(|| tabs.iter().find(|t| t.get("id").and_then(Value::as_str) == Some(key)))
        .and_then(|t| t.get("id").and_then(Value::as_str))
        .map(ToString::to_string)
}

pub(super) fn format_control_text(v: &Value) -> String {
    if v.get("ok").and_then(Value::as_bool) != Some(true) {
        let err = v.get("error").and_then(Value::as_str).unwrap_or("control failed");
        return format!("error: {err}");
    }
    let locked = v.get("agent_control").and_then(Value::as_bool) == Some(true);
    let mode = v.get("mode").and_then(Value::as_str).unwrap_or(if locked { "agent" } else { "user" });
    format!("control: {} ({mode})", if locked { "locked" } else { "released" })
}

pub(super) fn format_debug_text(st: &Value, win_snap: &Value) -> String {
    if st.get("running").and_then(Value::as_bool) != Some(true) {
        return "stopped · call display_session(action=\"start\")".to_string();
    }
    let sock = st.get("socket").and_then(Value::as_str).unwrap_or("?");
    let pid = st.get("pid").and_then(Value::as_u64).unwrap_or(0);
    let comp = st.get("compositor").and_then(Value::as_str).unwrap_or("amice-desk");
    let bus = st.get("bus").and_then(|b| b.get("address")).and_then(Value::as_str).unwrap_or("-");
    let kr = st.get("keyring").and_then(|k| k.get("dir")).and_then(Value::as_str).unwrap_or("-");
    let mut out = format!(
        "{comp} v{} · pid {pid} · socket {sock}\nbus: {bus}\nkeyring: {kr}",
        get_version()
    );
    if let Some(metas) = st.get("meta").and_then(Value::as_array) {
        for m in metas {
            let app = m.get("app").and_then(Value::as_str).unwrap_or("?");
            let rt = m.get("runtime").and_then(Value::as_str).unwrap_or("-");
            let proto = m.get("debug_protocol").and_then(Value::as_str).unwrap_or("-");
            let port = m.get("debug_port").and_then(Value::as_u64).map(|p| format!(":{p}")).unwrap_or_default();
            let prof = m.get("profile_dir").and_then(Value::as_str).unwrap_or("-");
            let _ = write!(out, "\napp: {app} · runtime {rt} · {proto}{port} · {prof}");
        }
    }
    let n = win_snap.get("windows").and_then(Value::as_array).map_or(0, Vec::len);
    let _ = write!(out, "\nwindows: {n} · display_windows() lists them");
    out
}

pub(super) fn not_running_text(action: &str) -> String {
    format!("error: display is not running (cannot run {action}) · call display_session(action=\"start\") or display_apps(action=\"launch\", ...) first")
}

/// `display_act` reply head: the one step's summary, or `n/total ok` plus the failing step.
pub(super) fn format_act_text(total: usize, kinds: &[String], done: &[String], failure: Option<&(usize, String)>) -> String {
    let bare = |e: &str| e.trim_start_matches("error: ").to_string();
    match (total, failure) {
        (1, None) => done.first().cloned().unwrap_or_default(),
        (1, Some((_, e))) => format!("error: {}", bare(e)),
        (_, None) => match done.last() {
            Some(last) => format!("{total}/{total} ok · {last}"),
            None => format!("{total}/{total} ok"),
        },
        (_, Some((i, e))) => format!(
            "error: {}/{total} ok · step {i} ({}): {}",
            done.len(),
            kinds.get(*i).map(String::as_str).unwrap_or("step"),
            bare(e)
        ),
    }
}

#[cfg(test)]
mod app_compact_tests {
    use super::*;

    #[test]
    fn detail_and_crop_validation() {
        assert_eq!(parse_detail("").unwrap(), (false, false));
        assert_eq!(parse_detail("Colors, coords").unwrap(), (true, true));
        assert!(parse_detail("colros").unwrap_err().starts_with("error: unknown detail 'colros'"));
        assert!(check_crop([0, 0, 0, 0]).is_err() && check_crop([-1, 0, 5, 5]).is_err());
        assert!(check_crop([0, 0, 10, 10]).is_ok());
    }

    #[test]
    fn pinned_first_then_pages() {
        let mk = |id: &str| DesktopEntry { id: id.into(), name: id.into(), ..Default::default() };
        let pinned: std::collections::HashSet<String> = ["c".to_string()].into();
        let (p, total) = page_apps(vec![mk("a"), mk("b"), mk("c"), mk("d")], &pinned, 0, 2);
        assert_eq!((p.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), total), (vec!["c", "a"], 4));
        let (p, _) = page_apps(vec![mk("a"), mk("b"), mk("c"), mk("d")], &pinned, 2, 5);
        assert_eq!(p.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), vec!["b", "d"]);
    }

    #[test]
    fn compact_line_is_name_and_id_with_pin_marker() {
        let app = DesktopEntry { name: "Calculator".into(), id: "calc.desktop".into(), exec: "/usr/bin/calc".into(), ..Default::default() };
        assert_eq!(format_app_compact(&app, false), "Calculator · calc.desktop");
        assert_eq!(format_app_compact(&app, true), "* Calculator · calc.desktop");
    }
}
