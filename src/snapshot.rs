//! Compact, hierarchical page snapshots for agents.
//!
//! A snapshot is the whole accessible page kept server-side as a tree. The model never
//! receives all of it: it asks for windows into it (on-screen, outline, collapsed map,
//! one section, a text search, one element in context) and gets a small indented text tree back.
//!
//! Line format (one node per line, two spaces of indent per level):
//!
//! ```text
//! role "name" eN ↓ ="value" [flag,flag] (k)
//! ```
//!
//! * `eN`   stable ref, pass it to `display_act(steps=[{ref=...}])` or `display_elements(ref=...)`
//! * `↓ ↑`  element is below / above the visible screen (clicking scrolls it into view)
//! * `="v"` current value of a field
//! * `[..]` only non-default states: focused, disabled, checked, selected, expanded, ...
//! * `(k)`  number of actions (links, buttons, fields) inside a container

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use serde_json::Value;

const ACTION_ROLES: &[&str] = &[
    "link", "button", "textbox", "searchbox", "checkbox", "radio", "combobox", "menuitem",
    "menuitemcheckbox", "menuitemradio", "tab", "switch", "slider", "spinbutton", "option",
    "treeitem", "clickable",
];

/// Containers that give a path meaning ("in navigation Contents") and appear in the page map.
const MAP_ROLES: &[&str] = &[
    "banner", "navigation", "main", "contentinfo", "complementary", "search", "form", "region",
    "dialog", "alertdialog", "tablist", "toolbar", "menu", "menubar", "listbox", "radiogroup",
    "tree", "group", "article",
];

/// Live/status roles that carry informative messages without being clicked.
const INFO_ROLES: &[&str] = &["alert", "status", "log"];

/// Roles in native (AT-SPI) trees that carry no action by themselves.
const PLAIN_NATIVE_ROLES: &[&str] = &[
    "text", "label", "static", "static text", "paragraph", "separator", "filler", "panel",
    "section", "image", "icon", "unknown", "redundant object", "document frame", "scroll pane",
    "viewport", "layered pane", "drawing area", "canvas", "application", "frame", "window",
];

/// Structural AT-SPI roles kept as parent containers when reconstructing native trees.
const NATIVE_CONTAINER_ROLES: &[&str] = &[
    "menubar", "menu", "toolbar", "tablist", "dialog", "alert", "list", "tree",
];

fn is_action_role(r: &str) -> bool {
    ACTION_ROLES.contains(&r)
}

fn is_map_role(r: &str) -> bool {
    MAP_ROLES.contains(&r)
}

fn is_info_role(r: &str) -> bool {
    INFO_ROLES.contains(&r)
}

fn normalize_native_role(raw: &str) -> String {
    match raw.trim().to_lowercase().as_str() {
        "push button" | "toggle button" => "button".to_string(),
        "check box" => "checkbox".to_string(),
        "radio button" => "radio".to_string(),
        "menu item" => "menuitem".to_string(),
        "check menu item" => "menuitemcheckbox".to_string(),
        "radio menu item" => "menuitemradio".to_string(),
        "page tab" => "tab".to_string(),
        "page tab list" => "tablist".to_string(),
        "menu bar" => "menubar".to_string(),
        "tool bar" => "toolbar".to_string(),
        "combo box" => "combobox".to_string(),
        "spin button" => "spinbutton".to_string(),
        "entry" | "text box" | "password text" => "textbox".to_string(),
        "scroll bar" => "scrollbar".to_string(),
        "list item" => "listitem".to_string(),
        "table cell" => "cell".to_string(),
        "tree table" => "tree".to_string(),
        other => other.replace(' ', "_"),
    }
}

/// Openers of `r`, nearest first (menu button, then the button that opens that menu, ...).
pub fn opener_chain(map: &HashMap<u32, u32>, r: u32) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    let mut cur = r;
    while let Some(&o) = map.get(&cur) {
        if o == r || out.contains(&o) || out.len() >= 6 {
            break;
        }
        out.push(o);
        cur = o;
    }
    out
}

/// Collapse whitespace, neutralise quotes, and cut to `max` characters.
pub fn clip(s: &str, max: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ").replace('"', "'");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut out: String = flat.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Strict text budget: listings preview a text block at PREVIEW_CAP chars; `ref` + `text=true` reads one block up to EXPAND_CAP.
const PREVIEW_CAP: usize = 300;
const EXPAND_CAP: usize = 1500;

pub fn short_url(url: &str) -> String {
    let s = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))
        .unwrap_or(url.trim())
        .trim_end_matches('#')
        .trim_end_matches('/');
    if s.is_empty() || s == "about:blank" {
        return String::new();
    }
    clip(s, 48)
}

fn base_url(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

/// `"e34"`, `"E34"` or `"34"` to `34`.
pub fn parse_ref(s: &str) -> Option<u32> {
    let t = s.trim();
    let t = t.strip_prefix(['e', 'E']).unwrap_or(t);
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    t.parse().ok()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Vis {
    On,
    Above,
    Below,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub r: u32,
    pub parent: Option<usize>,
    pub role: String,
    pub name: String,
    pub value: String,
    pub level: u8,
    pub flags: String,
    pub vis: Vis,
    pub act: bool,
    /// Bounding box `[x, y, w, h]` in desktop screen pixels (when shifted) or CSS px.
    pub bbox: Option<[i32; 4]>,
    /// Compact CSS/framebuffer color summary (e.g. `#ffffff/#202122`), populated when `colors=true`.
    pub color: String,
    /// Screen click point, only for native (non-browser) snapshots.
    pub screen: Option<[i32; 2]>,
    pub children: Vec<usize>,
    depth: usize,
    end: usize,
    ind: usize,
}

pub struct Snapshot {
    /// `(element ref, ref of the control that reveals it)` for elements inside menus/sections.
    pub openers: Vec<(u32, u32)>,
    pub app: String,
    pub requested_app: String,
    pub title: String,
    pub url: String,
    pub doc: String,
    pub native: bool,
    pub with_text: bool,
    pub with_colors: bool,
    pub show_colors: bool,
    pub show_coords: bool,
    pub palette: String,
    pub size: [i32; 2],
    pub scroll_pct: i32,
    pub truncated: bool,
    pub nodes: Vec<Node>,
    pub modal: Option<usize>,
    acts_below: Vec<usize>,
    on_sub: Vec<bool>,
    act_pref: Vec<usize>,
    by_ref: HashMap<u32, usize>,
}

fn format_layout_palette(layout: &Value) -> String {
    if !layout.is_object() {
        return String::new();
    }
    let mut parts = Vec::new();
    if let Some(th) = layout.get("theme").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        parts.push(th.to_string());
    }
    if let Some(bg) = layout.get("background").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        parts.push(format!("bg {bg}"));
    }
    if let Some(fg) = layout.get("foreground").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        parts.push(format!("fg {fg}"));
    }
    if let Some(acc) = layout.get("accent").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        parts.push(format!("accent {acc}"));
    }
    parts.join(" · ")
}

fn format_item_color(c: &Value) -> String {
    let Some(obj) = c.as_object() else {
        return String::new();
    };
    let bg = obj.get("background").and_then(Value::as_str).unwrap_or("");
    let fg = obj.get("foreground").and_then(Value::as_str).unwrap_or("");
    let br = obj.get("border").and_then(Value::as_str).unwrap_or("");
    let mut s = if !bg.is_empty() && !fg.is_empty() {
        format!("{bg}/{fg}")
    } else if !bg.is_empty() {
        bg.to_string()
    } else {
        fg.to_string()
    };
    if !br.is_empty() && !s.is_empty() {
        let _ = write!(s, " b:{br}");
    }
    s
}

impl Snapshot {
    /// Build from the page script's compact rows:
    /// `[ref, parentIdx, role, name, flags, level, x, y, w, h, vis, value, (color)]`.
    pub fn from_page(v: &Value, app: &str, requested_app: &str, with_text: bool) -> Result<Self, String> {
        let rows = v.get("n").and_then(Value::as_array).ok_or("snapshot has no rows")?;
        let openers: Vec<(u32, u32)> = v
            .get("op")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|p| Some((p.get(0)?.as_u64()? as u32, p.get(1)?.as_u64()? as u32)))
                    .collect()
            })
            .unwrap_or_default();
        let mut nodes = Vec::with_capacity(rows.len());
        let mut has_colors = false;
        for (idx, row) in rows.iter().enumerate() {
            let a = row.as_array().ok_or("malformed snapshot row")?;
            let s = |k: usize| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let n = |k: usize| a.get(k).and_then(Value::as_i64).unwrap_or(0);
            let parent = a
                .get(1)
                .and_then(Value::as_i64)
                .filter(|&p| p >= 0 && (p as usize) < idx)
                .map(|p| p as usize);
            let role = s(2);
            let col = s(12);
            if !col.is_empty() {
                has_colors = true;
            }
            let (bw, bh) = (n(8) as i32, n(9) as i32);
            let bbox = (bw > 0 && bh > 0).then_some([n(6) as i32, n(7) as i32, bw, bh]);
            nodes.push(Node {
                r: n(0) as u32,
                parent,
                act: is_action_role(&role),
                role,
                name: s(3),
                value: s(11),
                level: n(5).clamp(0, 6) as u8,
                flags: s(4),
                vis: match n(10) {
                    1 => Vis::Above,
                    2 => Vis::Below,
                    _ => Vis::On,
                },
                bbox,
                color: col,
                screen: None,
                children: Vec::new(),
                depth: 0,
                end: 0,
                ind: 0,
            });
        }
        let palette = v
            .get("layout")
            .map(format_layout_palette)
            .unwrap_or_default();
        if !palette.is_empty() {
            has_colors = true;
        }
        let vw = v.get("w").and_then(Value::as_i64).unwrap_or(0) as i32;
        let vh = v.get("h").and_then(Value::as_i64).unwrap_or(0) as i32;
        let sy = v.get("sy").and_then(Value::as_i64).unwrap_or(0);
        let sh = v.get("sh").and_then(Value::as_i64).unwrap_or(0);
        let room = (sh - vh as i64).max(1);
        let mut snap = Snapshot {
            app: app.to_string(),
            requested_app: requested_app.to_string(),
            title: v.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
            url: v.get("url").and_then(Value::as_str).unwrap_or("").to_string(),
            doc: v.get("doc").and_then(Value::as_str).unwrap_or("").to_string(),
            native: false,
            with_text,
            with_colors: has_colors,
            show_colors: false,
            show_coords: false,
            palette,
            size: [vw, vh],
            scroll_pct: ((sy * 100) / room).clamp(0, 100) as i32,
            truncated: v.get("trunc").and_then(Value::as_bool).unwrap_or(false),
            nodes,
            modal: None,
            openers,
            acts_below: Vec::new(),
            on_sub: Vec::new(),
            act_pref: Vec::new(),
            by_ref: HashMap::new(),
        };
        snap.finish();
        snap.modal = v
            .get("modal")
            .and_then(Value::as_u64)
            .and_then(|r| snap.by_ref.get(&(r as u32)).copied());
        Ok(snap)
    }

    /// Shift browser CSS-pixel bounding boxes into desktop screen pixels.
    pub fn shift_to_screen(&mut self, dpr: f64, origin: [f64; 2]) {
        for n in &mut self.nodes {
            if let Some([x, y, w, h]) = n.bbox {
                n.bbox = Some([
                    (origin[0] + x as f64 * dpr).round() as i32,
                    (origin[1] + y as f64 * dpr).round() as i32,
                    (w as f64 * dpr).round() as i32,
                    (h as f64 * dpr).round() as i32,
                ]);
            }
        }
    }

    /// Snapshot from native desktop / AT-SPI / shell items (already in screen pixels).
    #[cfg(test)]
    pub fn from_items(
        items: &[Value],
        app: &str,
        requested_app: &str,
        title: &str,
        size: [i32; 2],
    ) -> Self {
        Self::from_items_with_layout(items, app, requested_app, title, size, None)
    }

    /// Native snapshot with optional compositor layout colors.
    pub fn from_items_with_layout(
        items: &[Value],
        app: &str,
        requested_app: &str,
        title: &str,
        size: [i32; 2],
        layout: Option<&Value>,
    ) -> Self {
        let mut nodes = Vec::new();
        // Stack of (atspi_depth, node_idx) for structural containers so native menus/toolbars group cleanly.
        let mut stack: Vec<(u64, usize)> = Vec::new();
        let mut has_colors = layout.is_some();
        // Name of the last kept actionable item; a plain label right after it with the same
        // name is the widget's own caption (GTK buttons) and is dropped as duplicate noise.
        let mut last_named: Option<String> = None;

        for (idx, it) in items.iter().enumerate() {
            let raw_role = it.get("role").and_then(Value::as_str).unwrap_or("");
            let name = it.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let plain = PLAIN_NATIVE_ROLES.contains(&raw_role.to_lowercase().as_str());
            if name.is_empty() && plain {
                continue;
            }
            if plain {
                if last_named.as_deref() == Some(name.as_str()) {
                    continue;
                }
                last_named = None;
            } else {
                last_named = Some(name.clone());
            }
            let role = normalize_native_role(raw_role);
            let item_depth = it.get("depth").and_then(Value::as_u64);
            let parent = if let Some(d) = item_depth {
                while let Some(&(top_d, _)) = stack.last() {
                    if top_d >= d {
                        stack.pop();
                    } else {
                        break;
                    }
                }
                stack.last().map(|&(_, p)| p)
            } else {
                None
            };

            let bbox = it
                .get("bbox")
                .and_then(Value::as_array)
                .filter(|b| b.len() == 4)
                .map(|b| [0, 1, 2, 3].map(|k| b[k].as_i64().unwrap_or(0) as i32));
            let screen = it
                .get("center")
                .and_then(Value::as_array)
                .filter(|c| c.len() == 2)
                .map(|c| [c[0].as_i64().unwrap_or(0) as i32, c[1].as_i64().unwrap_or(0) as i32]);
            let color = it.get("colors").map(format_item_color).unwrap_or_default();
            if !color.is_empty() {
                has_colors = true;
            }
            let mut flags = Vec::new();
            let mut editable_or_focused = false;
            if let Some(states) = it.get("states").and_then(Value::as_array) {
                editable_or_focused = states
                    .iter()
                    .any(|x| matches!(x.as_str(), Some("FOCUSED" | "EDITABLE")));
                for (st, label) in [
                    ("FOCUSED", "focused"),
                    ("CHECKED", "checked"),
                    ("SELECTED", "selected"),
                    ("EXPANDED", "expanded"),
                ] {
                    if states.iter().any(|x| x.as_str() == Some(st)) {
                        flags.push(label);
                    }
                }
            }
            let node_idx = nodes.len();
            nodes.push(Node {
                r: it.get("id").and_then(Value::as_i64).unwrap_or(idx as i64) as u32,
                parent,
                act: (!plain || editable_or_focused) && !NATIVE_CONTAINER_ROLES.contains(&role.as_str()),
                role: role.clone(),
                name,
                value: it.get("value").and_then(Value::as_str).unwrap_or("").to_string(),
                level: 0,
                flags: flags.join(" "),
                vis: if it.get("in_viewport").and_then(Value::as_bool) == Some(false) {
                    Vis::Below
                } else {
                    Vis::On
                },
                bbox,
                color,
                screen,
                children: Vec::new(),
                depth: 0,
                end: 0,
                ind: 0,
            });
            if let Some(d) = item_depth
                && NATIVE_CONTAINER_ROLES.contains(&role.as_str()) {
                    stack.push((d, node_idx));
                }
        }
        let mut snap = Snapshot {
            app: app.to_string(),
            requested_app: requested_app.to_string(),
            title: title.to_string(),
            url: String::new(),
            doc: "native".to_string(),
            native: true,
            with_text: false,
            with_colors: has_colors,
            show_colors: false,
            show_coords: false,
            palette: layout.map(format_layout_palette).unwrap_or_default(),
            size,
            scroll_pct: 0,
            truncated: false,
            nodes,
            modal: None,
            openers: Vec::new(),
            acts_below: Vec::new(),
            on_sub: Vec::new(),
            act_pref: Vec::new(),
            by_ref: HashMap::new(),
        };
        snap.finish();
        snap
    }

    fn finish(&mut self) {
        let n = self.nodes.len();
        self.by_ref.clear();
        for i in 0..n {
            let p = self.nodes[i].parent;
            self.nodes[i].depth = p.map(|p| self.nodes[p].depth + 1).unwrap_or(0);
            if let Some(p) = p {
                self.nodes[p].children.push(i);
            }
            self.by_ref.entry(self.nodes[i].r).or_insert(i);
        }
        // Rows are in document order, so a subtree is a contiguous index range.
        let mut stack: Vec<usize> = Vec::new();
        for i in 0..n {
            while let Some(&top) = stack.last() {
                if self.nodes[top].depth >= self.nodes[i].depth {
                    self.nodes[top].end = i;
                    stack.pop();
                } else {
                    break;
                }
            }
            stack.push(i);
        }
        for top in stack {
            self.nodes[top].end = n;
        }
        for i in 0..n {
            let ind = match self.nodes[i].parent {
                Some(p) => self.nodes[p].ind + usize::from(self.shown(p)),
                None => 0,
            };
            self.nodes[i].ind = ind;
        }
        self.acts_below = vec![0; n];
        self.on_sub = vec![false; n];
        for i in (0..n).rev() {
            if self.nodes[i].vis == Vis::On {
                self.on_sub[i] = true;
            }
            if let Some(p) = self.nodes[i].parent {
                self.acts_below[p] += self.acts_below[i] + usize::from(self.nodes[i].act);
                if self.on_sub[i] {
                    self.on_sub[p] = true;
                }
            }
        }
        self.act_pref = vec![0; n + 1];
        for i in 0..n {
            self.act_pref[i + 1] = self.act_pref[i] + usize::from(self.nodes[i].act);
        }
    }

    /// Unnamed lists with <2 items or directly inside nav/menu boilerplate add no structure.
    fn shown(&self, i: usize) -> bool {
        let n = &self.nodes[i];
        if n.role == "list" && n.name.is_empty() {
            if n.children.len() < 2 {
                return false;
            }
            if let Some(p) = n.parent
                && matches!(self.nodes[p].role.as_str(), "navigation" | "menu" | "menubar") {
                    return false;
                }
        }
        true
    }

    pub fn find_ref(&self, r: u32) -> Option<&Node> {
        self.by_ref.get(&r).map(|&i| &self.nodes[i])
    }

    pub fn action_count(&self) -> usize {
        self.act_pref.last().copied().unwrap_or(0)
    }

    fn is_ancestor(&self, anc: Option<usize>, node: usize) -> bool {
        let Some(target) = anc else {
            return true;
        };
        let mut cur = self.nodes[node].parent;
        while let Some(p) = cur {
            if p == target {
                return true;
            }
            cur = self.nodes[p].parent;
        }
        false
    }

    // ---- line building -------------------------------------------------------------

    fn label(&self, i: usize) -> String {
        let n = &self.nodes[i];
        if n.role == "prose" {
            return format!("text \"{}\"", clip(&n.name, PREVIEW_CAP));
        }
        let mut s = if n.role == "heading" && n.level > 0 {
            format!("h{}", n.level)
        } else {
            n.role.clone()
        };
        let name = clip(&n.name, 60);
        if !name.is_empty() {
            let _ = write!(s, " \"{name}\"");
        }
        s
    }

    fn tail(&self, i: usize) -> String {
        let n = &self.nodes[i];
        let mut s = String::new();
        let t = if n.role == "prose" { n.name.split_whitespace().collect::<Vec<_>>().join(" ").chars().count() } else { 0 };
        if n.role != "prose" || t > PREVIEW_CAP {
            let _ = write!(s, " e{}", n.r);
        }
        if t > PREVIEW_CAP {
            let _ = write!(s, " [+{}]", t - (PREVIEW_CAP - 1));
        }
        match n.vis {
            Vis::Above => s.push_str(" ↑"),
            Vis::Below => s.push_str(" ↓"),
            Vis::On => {}
        }
        if !n.value.is_empty() {
            let _ = write!(s, " =\"{}\"", clip(&n.value, 40));
        }
        if !n.flags.is_empty() {
            let _ = write!(s, " [{}]", n.flags.split_whitespace().collect::<Vec<_>>().join(","));
        }
        if self.show_coords {
            if let Some([x, y, w, h]) = n.bbox {
                let _ = write!(s, " @({},{}) {}×{}", x + w / 2, y + h / 2, w, h);
            } else if let Some([cx, cy]) = n.screen {
                let _ = write!(s, " @({cx},{cy})");
            }
        }
        if self.show_colors && !n.color.is_empty() {
            let _ = write!(s, " {}", n.color);
        }
        s
    }

    fn line(&self, i: usize, rel: usize) -> String {
        let mut s = "  ".repeat(rel);
        s.push_str(&self.label(i));
        s.push_str(&self.tail(i));
        let n = &self.nodes[i];
        if !n.act && !n.children.is_empty() && self.acts_below[i] > 0 {
            let _ = write!(s, " ({})", self.acts_below[i]);
        }
        s
    }

    fn lines(&self, start: usize, end: usize, max_rel: usize, only_on: bool) -> Vec<String> {
        if start >= self.nodes.len() {
            return Vec::new();
        }
        let base = self.nodes[start].ind;
        let end = end.min(self.nodes.len());
        let mut out: Vec<String> = Vec::new();
        // Collapse strictly consecutive identical leaf siblings (e.g. duplicate links in a row).
        let mut prev_sig: Option<(usize, &str, &str, &str, &str)> = None;
        let mut prev_dup = 1usize;

        for j in start..end {
            if only_on && !self.on_sub[j] {
                continue;
            }
            if j != start && !self.shown(j) {
                continue;
            }
            let rel = self.nodes[j].ind.saturating_sub(base);
            if rel > max_rel {
                continue;
            }
            let n = &self.nodes[j];
            let is_leaf_link = n.children.is_empty() && n.role == "link" && !n.name.is_empty();
            let sig = (rel, n.role.as_str(), n.name.as_str(), n.value.as_str(), n.flags.as_str());
            if is_leaf_link && prev_sig == Some(sig) {
                prev_dup += 1;
                if let Some(last) = out.last_mut() {
                    if let Some(pos) = last.rfind(" ×") {
                        last.truncate(pos);
                    }
                    let _ = write!(last, " ×{prev_dup}");
                }
                continue;
            }
            prev_sig = if is_leaf_link { Some(sig) } else { None };
            prev_dup = 1;
            out.push(self.line(j, rel));
        }
        out
    }

    fn header(&self) -> String {
        let t = clip(&self.title, 56);
        let mut s = self.app.clone();
        if !t.is_empty() {
            let _ = write!(s, " \"{t}\"");
        }
        if self.native {
            if self.size[0] > 0 && self.size[1] > 0 {
                let _ = write!(s, " · {}x{}", self.size[0], self.size[1]);
            }
            let _ = write!(s, " · native · {} elements", self.nodes.len());
        } else {
            let u = short_url(&self.url);
            if !u.is_empty() {
                let _ = write!(s, " · {u}");
            }
            let _ = write!(
                s,
                " · {}x{} · scroll {}% · {} nodes · {} actions",
                self.size[0],
                self.size[1],
                self.scroll_pct,
                self.nodes.len(),
                self.action_count()
            );
        }
        if self.truncated {
            s.push_str(" · TRUNCATED");
        }
        if self.show_colors && !self.palette.is_empty() {
            let _ = write!(s, "\npalette: {}", self.palette);
        }
        s
    }

    fn page(lines: Vec<String>, skip: usize, limit: usize) -> String {
        let total = lines.len();
        if total > 0 && skip >= total {
            return format!("(nothing past skip={skip} · {total} lines in total)");
        }
        let start = skip.min(total);
        let end = (start + limit.max(1)).min(total);
        let mut out = lines[start..end].join("\n");
        if end < total {
            let _ = write!(out, "\n… {} more · skip={}", total - end, end);
        }
        out
    }

    // ---- page map & outline --------------------------------------------------------

    fn is_top_landmark(&self, start: usize, j: usize) -> bool {
        let node = &self.nodes[j];
        let top = node.parent.is_none() || (self.modal == Some(start) && j == start);
        top && is_map_role(&node.role) && node.role != "region" && node.role != "group"
    }

    fn section_end(&self, i: usize) -> usize {
        let lvl = self.nodes[i].level.max(1);
        let mut j = i + 1;
        while j < self.nodes.len() {
            let n = &self.nodes[j];
            if n.role == "heading" && n.level.max(1) <= lvl {
                break;
            }
            j += 1;
        }
        j
    }

    /// Top-level landmarks and headings nested inside their true containing landmark in document order.
    fn map_lines(&self, start: usize, end: usize) -> Vec<String> {
        let end = end.min(self.nodes.len());
        let mut out = Vec::new();
        let mut lm_end: Option<usize> = None;
        let mut lm_min_lvl: u8 = 1;
        let mut page_min_lvl: u8 = 6;
        for j in start..end {
            if self.nodes[j].role == "heading" {
                page_min_lvl = page_min_lvl.min(self.nodes[j].level.max(1));
            }
        }

        for j in start..end {
            if lm_end.is_some_and(|e| j >= e) {
                lm_end = None;
            }
            let node = &self.nodes[j];
            if self.is_top_landmark(start, j) {
                out.push(self.line(j, 0));
                let lend = self.nodes[j].end.min(end);
                lm_end = Some(lend);
                lm_min_lvl = (j + 1..lend)
                    .filter(|&k| self.nodes[k].role == "heading")
                    .map(|k| self.nodes[k].level.max(1))
                    .min()
                    .unwrap_or(1);
            } else if node.role == "heading" {
                let sec_end = self.section_end(j).min(end);
                let k = self.act_pref[sec_end] - self.act_pref[j + 1];
                let base_ind = usize::from(lm_end.is_some());
                let min_lvl = if lm_end.is_some() { lm_min_lvl } else { page_min_lvl };
                let rel_lvl = usize::from(node.level.max(1)).saturating_sub(usize::from(min_lvl));
                let mut s = "  ".repeat(base_ind + rel_lvl);
                s.push_str(&self.label(j));
                s.push_str(&self.tail(j));
                if k > 0 {
                    let _ = write!(s, " ({k})");
                }
                out.push(s);
            }
        }
        out
    }

    /// Collapsed whole-page map: each landmark/heading section shows up to `per_section` unique
    /// sample actions and summarizes the rest as `… N more · in="eN"`.
    pub fn render_map(&self, per_section: usize, limit: usize, skip: usize) -> String {
        let mut out = self.header();
        if self.nodes.is_empty() {
            out.push_str("\n(no interactive elements found)");
            return out;
        }
        let (start, end) = match self.modal {
            Some(m) => (m, self.nodes[m].end),
            None => (0, self.nodes.len()),
        };
        let mut lines: Vec<String> = Vec::new();
        let mut lm_end: Option<usize> = None;
        let mut lm_min_lvl: u8 = 1;
        let mut page_min_lvl: u8 = 6;
        for j in start..end {
            if self.nodes[j].role == "heading" {
                page_min_lvl = page_min_lvl.min(self.nodes[j].level.max(1));
            }
        }

        let mut j = start;
        while j < end {
            if lm_end.is_some_and(|e| j >= e) {
                lm_end = None;
            }
            if self.is_top_landmark(start, j) {
                lines.push(self.line(j, 0));
                let lend = self.nodes[j].end.min(end);
                let has_headings = (j + 1..lend).any(|k| self.nodes[k].role == "heading");
                if has_headings {
                    lm_end = Some(lend);
                    lm_min_lvl = (j + 1..lend)
                        .filter(|&k| self.nodes[k].role == "heading")
                        .map(|k| self.nodes[k].level.max(1))
                        .min()
                        .unwrap_or(1);
                    let first_h = (j + 1..lend)
                        .find(|&k| self.nodes[k].role == "heading")
                        .unwrap_or(lend);
                    self.push_sample(j + 1, first_h, 1, per_section, self.nodes[j].r, &mut lines);
                    j = first_h;
                    continue;
                } else {
                    self.push_sample(j + 1, lend, 1, per_section, self.nodes[j].r, &mut lines);
                    j = lend;
                    continue;
                }
            }
            if self.nodes[j].role == "heading" {
                let sec_end = self.section_end(j).min(end);
                let next_h = (j + 1..sec_end)
                    .find(|&k| self.nodes[k].role == "heading")
                    .unwrap_or(sec_end);
                let base_ind = usize::from(lm_end.is_some());
                let min_lvl = if lm_end.is_some() { lm_min_lvl } else { page_min_lvl };
                let rel_lvl = usize::from(self.nodes[j].level.max(1)).saturating_sub(usize::from(min_lvl));
                let ind = base_ind + rel_lvl;
                let k = self.act_pref[sec_end] - self.act_pref[j + 1];
                let mut hline = "  ".repeat(ind);
                hline.push_str(&self.label(j));
                hline.push_str(&self.tail(j));
                if k > 0 {
                    let _ = write!(hline, " ({k})");
                }
                lines.push(hline);
                self.push_sample(j + 1, next_h, ind + 1, per_section, self.nodes[j].r, &mut lines);
                j = next_h;
                continue;
            }
            j += 1;
        }

        if lines.is_empty() {
            lines = self.lines(start, end, 6, false);
        }
        out.push('\n');
        out.push_str(&Self::page(lines, skip, limit));
        out
    }

    fn push_sample(
        &self,
        from: usize,
        to: usize,
        indent: usize,
        per_section: usize,
        scope_ref: u32,
        out: &mut Vec<String>,
    ) {
        let mut seen: HashSet<(&str, &str)> = HashSet::new();
        let mut shown = 0usize;
        let mut omitted = 0usize;
        for k in from..to {
            let n = &self.nodes[k];
            if !n.act && !is_info_role(&n.role) {
                continue;
            }
            if !n.name.is_empty() && !seen.insert((n.role.as_str(), n.name.as_str())) {
                continue;
            }
            if shown < per_section {
                out.push(self.line(k, indent));
                shown += 1;
            } else {
                omitted += 1;
            }
        }
        if omitted > 0 {
            out.push(format!("{}… {omitted} more · in=\"e{scope_ref}\"", "  ".repeat(indent)));
        }
    }

    // ---- public renderers ------------------------------------------------------------

    /// First look: what is on screen now, plus a compact map of the rest of the page.
    pub fn render_default(&self, limit: usize, skip: usize) -> String {
        let mut out = self.header();
        if self.nodes.is_empty() {
            out.push_str("\n(no interactive elements found)");
            return out;
        }
        let (start, end) = match self.modal {
            Some(m) => (m, self.nodes[m].end),
            None => (0, self.nodes.len()),
        };
        if self.modal.is_some() {
            let hidden = self.nodes.len() - (end - start);
            let _ = write!(
                out,
                "\nmodal open · page behind is inert ({hidden} nodes hidden) · close it or act inside it"
            );
        }
        let on = self.lines(start, end, 12, true);
        out.push_str("\non screen\n");
        if on.is_empty() {
            out.push_str("(nothing visible here; scroll or display_elements(in=\"outline\"))");
        } else {
            out.push_str(&Self::page(on, skip, limit));
        }
        if skip == 0 && self.modal.is_none() {
            let map = self.map_lines(0, self.nodes.len());
            if !map.is_empty() {
                let total = map.len();
                let shown: Vec<String> = map.into_iter().take(24).collect();
                out.push_str("\npage map\n");
                out.push_str(&shown.join("\n"));
                if total > 24 {
                    let _ = write!(out, "\n… {} more · display_elements(in=\"outline\")", total - 24);
                }
            }
        }
        out
    }

    pub fn render_outline(&self, limit: usize, skip: usize) -> String {
        let mut out = self.header();
        let map = self.map_lines(0, self.nodes.len());
        if map.is_empty() {
            out.push_str("\n(no landmarks or headings; use display_elements(in=\"screen\") or find=)");
        } else {
            out.push('\n');
            out.push_str(&Self::page(map, skip, limit));
        }
        out
    }

    /// Resolve `e34`, a landmark/heading name, or any element name to a node.
    fn resolve(&self, s: &str) -> Option<(usize, Vec<usize>)> {
        // `e34` is a ref. A bare number such as "2024" is a section name first (years, "404"...).
        if s.trim().starts_with(['e', 'E'])
            && let Some(&i) = parse_ref(s).and_then(|r| self.by_ref.get(&r)) {
                return Some((i, Vec::new()));
            }
        let q = s.trim().to_lowercase();
        if q.is_empty() {
            return None;
        }
        let tier = |i: usize| -> Option<u8> {
            let n = &self.nodes[i];
            let name = n.name.to_lowercase();
            let structural = n.role == "heading" || is_map_role(&n.role) || n.role == "list";
            let base = if structural { 0 } else { 3 };
            if name == q {
                Some(base)
            } else if name.contains(&q) {
                Some(base + 1)
            } else {
                None
            }
        };
        let mut hits: Vec<(u8, usize)> = (0..self.nodes.len())
            .filter_map(|i| tier(i).map(|t| (t, i)))
            .collect();
        hits.sort_by_key(|&(t, i)| (t, i));
        let Some(first) = hits.first().map(|&(_, i)| i) else {
            return parse_ref(s).and_then(|r| self.by_ref.get(&r)).map(|&i| (i, Vec::new()));
        };
        let alts = hits.iter().skip(1).map(|&(_, i)| i).collect();
        Some((first, alts))
    }

    /// One part of the page: `screen`, `outline`, `map`, `all`, a ref, or a landmark/heading name.
    pub fn render_scope(&self, scope: &str, depth: usize, limit: usize, skip: usize) -> String {
        match scope.trim().to_lowercase().as_str() {
            "screen" | "visible" | "viewport" => {
                let mut out = self.header();
                let lim = if limit == 0 { 60 } else { limit };
                let dep = if depth == 0 { 12 } else { depth };
                let lines = self.lines(0, self.nodes.len(), dep, true);
                out.push('\n');
                out.push_str(&if lines.is_empty() {
                    "(nothing visible)".to_string()
                } else {
                    Self::page(lines, skip, lim)
                });
                return out;
            }
            "outline" => {
                let lim = if limit == 0 { 80 } else { limit };
                return self.render_outline(lim, skip);
            }
            "map" => {
                let lim = if limit == 0 { 120 } else { limit };
                return self.render_map(8, lim, skip);
            }
            "all" | "page" => {
                let mut out = self.header();
                if self.nodes.is_empty() {
                    out.push_str("\n(no interactive elements found)");
                    return out;
                }
                let lim = if limit == 0 { 120 } else { limit };
                let dep = if depth == 0 { 12 } else { depth };
                let lines = self.lines(0, self.nodes.len(), dep, false);
                out.push('\n');
                out.push_str(&Self::page(lines, skip, lim));
                return out;
            }
            _ => {}
        }
        let Some((i, alts)) = self.resolve(scope) else {
            return format!(
                "error: nothing matches \"{}\" · try display_elements(find=\"…\") or in=\"outline\"",
                clip(scope, 40)
            );
        };
        let end = if self.nodes[i].role == "heading" {
            self.section_end(i)
        } else {
            self.nodes[i].end
        };
        let lim = if limit == 0 { 40 } else { limit };
        let dep = if depth == 0 { 6 } else { depth };
        let lines = self.lines(i, end, dep, false);
        let mut out = Self::page(lines, skip, lim);
        let outside_alts: Vec<usize> = alts
            .into_iter()
            .filter(|&a| a < i || a >= end)
            .take(3)
            .collect();
        if !outside_alts.is_empty() {
            let also: Vec<String> = outside_alts
                .iter()
                .map(|&a| format!("{} e{}", self.label(a), self.nodes[a].r))
                .collect();
            let _ = write!(out, "\n(also matches: {})", also.join(" · "));
        }
        out
    }

    fn path(&self, i: usize) -> (String, Option<String>) {
        let mut hops: Vec<(String, String)> = Vec::new();
        let mut cur = self.nodes[i].parent;
        while let Some(p) = cur {
            let n = &self.nodes[p];
            if is_map_role(&n.role) || (n.role == "list" && !n.name.is_empty()) {
                let name = clip(&n.name, 30);
                let label = if name.is_empty() {
                    n.role.clone()
                } else {
                    format!("{} \"{}\"", n.role, name)
                };
                hops.push((label, n.name.clone()));
            }
            cur = n.parent;
        }
        hops.reverse();
        let last_name = hops.last().map(|(_, nm)| nm.clone());
        if hops.len() > 3 {
            let cut = hops.len() - 3;
            hops.drain(..cut);
            hops[0].0 = format!("… {}", hops[0].0);
        }
        let path_str = if hops.is_empty() {
            "page".to_string()
        } else {
            hops.into_iter().map(|(l, _)| l).collect::<Vec<_>>().join(" > ")
        };
        (path_str, last_name)
    }

    fn position(&self, i: usize) -> Option<String> {
        let p = self.nodes[i].parent?;
        let sibs: Vec<usize> = self.nodes[p]
            .children
            .iter()
            .copied()
            .filter(|&c| self.shown(c))
            .collect();
        if sibs.len() < 2 {
            return None;
        }
        let at = sibs.iter().position(|&c| c == i)? + 1;
        Some(format!("#{}/{}", at, sibs.len()))
    }

    fn section_of(&self, i: usize) -> Option<usize> {
        let n = &self.nodes[i];
        if n.role == "heading" {
            return None;
        }
        if is_map_role(&n.role) && n.children.iter().any(|&c| self.nodes[c].role == "heading") {
            return None;
        }
        (0..i).rev().find(|&j| {
            self.nodes[j].role == "heading"
                && i < self.section_end(j)
                && self.is_ancestor(self.nodes[j].parent, i)
        })
    }

    fn context_suffix(&self, i: usize) -> String {
        let (p_str, last_hop_name) = self.path(i);
        let mut s = format!(" — {p_str}");
        if let Some(pos) = self.position(i) {
            let _ = write!(s, " {pos}");
        }
        if let Some(h) = self.section_of(i) {
            let h_name = &self.nodes[h].name;
            let same_as_region = last_hop_name.as_deref() == Some(h_name.as_str());
            if !same_as_region {
                let _ = write!(s, " § {}", clip(h_name, 30));
            }
        }
        s
    }

    fn prev_sibling_hint(&self, i: usize) -> Option<String> {
        let p = self.nodes[i].parent?;
        let sibs = &self.nodes[p].children;
        let at = sibs.iter().position(|&c| c == i)?;
        for &prev in sibs[..at].iter().rev() {
            let pn = &self.nodes[prev];
            if !pn.name.is_empty() && pn.name != self.nodes[i].name {
                return Some(clip(&pn.name, 24));
            }
        }
        None
    }

    /// Search the whole page by visible name; every match says where it lives.
    pub fn render_find(&self, text: &str, role: &str, limit: usize, skip: usize) -> String {
        let q = text.trim().to_lowercase();
        let q_words: Vec<&str> = q.split_whitespace().collect();
        let role_q = role.trim().to_lowercase();
        let mut scored: Vec<(u8, bool, usize)> = Vec::new();
        for (i, n) in self.nodes.iter().enumerate() {
            if n.role == "prose" && q.is_empty() && role_q != "text" {
                continue;
            }
            if !role_q.is_empty() {
                let shown_role = if n.role == "heading" && n.level > 0 {
                    format!("h{}", n.level)
                } else if n.role == "prose" {
                    "text".to_string()
                } else {
                    n.role.clone()
                };
                if !n.role.contains(&role_q) && shown_role != role_q {
                    continue;
                }
            }
            let name = n.name.to_lowercase();
            let val = n.value.to_lowercase();
            let rank = if q.is_empty() {
                2
            } else if name == q {
                0
            } else if name.starts_with(&q) {
                1
            } else if name.contains(&q) {
                2
            } else if q_words.len() > 1 && q_words.iter().all(|w| name.contains(w)) {
                3
            } else if val.contains(&q) {
                4
            } else {
                continue;
            };
            let structural = n.act || n.role == "heading" || is_map_role(&n.role) || is_info_role(&n.role);
            scored.push((rank + if structural { 0 } else { 10 }, n.vis != Vis::On, i));
        }
        scored.sort();

        // Count occurrences sharing (role, name, parent). Keep <= 3 individually so sibling buttons
        // (e.g. Delete on row 1/2/3) stay individually clickable; collapse >= 4 (e.g. 182x Jump up).
        let mut counts: HashMap<(&str, &str, Option<usize>), usize> = HashMap::new();
        for &(_, _, i) in &scored {
            let n = &self.nodes[i];
            *counts.entry((n.role.as_str(), n.name.as_str(), n.parent)).or_insert(0) += 1;
        }
        let mut emitted_group: HashMap<(&str, &str, Option<usize>), Vec<usize>> = HashMap::new();
        let mut entries: Vec<(usize, usize, Vec<u32>, bool)> = Vec::new();
        for &(_, _, i) in &scored {
            let n = &self.nodes[i];
            let key = (n.role.as_str(), n.name.as_str(), n.parent);
            let total_in_grp = counts.get(&key).copied().unwrap_or(1);
            if total_in_grp >= 4 {
                let slot = emitted_group.entry(key).or_default();
                if slot.is_empty() {
                    entries.push((i, total_in_grp, Vec::new(), false));
                } else if slot.len() < 3 && n.role != "link" {
                    // Store extra non-link refs on the collapsed entry
                    if let Some(last) = entries.iter_mut().find(|e| e.0 == slot[0]) {
                        last.2.push(n.r);
                    }
                }
                slot.push(i);
            } else {
                entries.push((i, 1, Vec::new(), total_in_grp > 1));
            }
        }

        let what = if q.is_empty() { role_q.clone() } else { clip(text, 40) };
        if entries.is_empty() {
            return format!("find \"{what}\" · 0 matches · try a shorter text, role=…, text=true, or in=\"outline\"");
        }
        let total = entries.len();
        if skip >= total {
            return format!("find \"{what}\" · {total} matches · nothing past skip={skip}");
        }
        let start = skip.min(total);
        let end = (start + limit.max(1)).min(total);
        let mut out = format!("find \"{what}\" · {total} match{}", if total == 1 { "" } else { "es" });
        for &(i, dup, ref also_refs, sibling_dup) in &entries[start..end] {
            out.push('\n');
            out.push_str(&self.label(i));
            out.push_str(&self.tail(i));
            if dup > 1 {
                let _ = write!(out, " ×{dup}");
                if !also_refs.is_empty() {
                    let rs: Vec<String> = also_refs.iter().map(|r| format!("e{r}")).collect();
                    let _ = write!(out, " (also {})", rs.join(","));
                }
            } else if sibling_dup
                && let Some(hint) = self.prev_sibling_hint(i) {
                    let _ = write!(out, " (after \"{hint}\")");
                }
            out.push_str(&self.context_suffix(i));
        }
        if end < total {
            let _ = write!(out, "\n… {} more · skip={}", total - end, end);
        }
        out
    }

    /// One element with its surroundings: where it is, its neighbours, what it holds.
    pub fn render_locate(&self, r: u32) -> String {
        let Some(&i) = self.by_ref.get(&r) else {
            return format!("error: e{r} not found (page changed?) · call display_elements() to refresh refs");
        };
        let n = &self.nodes[i];
        let mut out = if n.role == "prose" { format!("text \"{}\" e{}", clip(&n.name, EXPAND_CAP), n.r) } else { format!("{}{}", self.label(i), self.tail(i)) };
        let (p_str, last_hop) = self.path(i);
        let _ = write!(out, "\n  in: {p_str}");
        if let Some(pos) = self.position(i) {
            let _ = write!(out, " {pos}");
        }
        if let Some(h) = self.section_of(i) {
            let h_name = &self.nodes[h].name;
            if last_hop.as_deref() != Some(h_name.as_str()) {
                let _ = write!(out, " · § {}", clip(h_name, 30));
            }
        }
        let sibs: Vec<usize> = match n.parent {
            Some(p) => self.nodes[p]
                .children
                .iter()
                .copied()
                .filter(|&c| self.shown(c))
                .collect(),
            None => (0..self.nodes.len())
                .filter(|&j| self.nodes[j].parent.is_none())
                .collect(),
        };
        if let Some(at) = sibs.iter().position(|&c| c == i) {
            if at > 0 {
                let p = sibs[at - 1];
                let _ = write!(out, "\n  prev: {}{}", self.label(p), self.tail(p));
            }
            if at + 1 < sibs.len() {
                let nx = sibs[at + 1];
                let _ = write!(out, "\n  next: {}{}", self.label(nx), self.tail(nx));
            }
        }
        if !n.children.is_empty() {
            let kids = &n.children;
            for &c in kids.iter().take(6) {
                let _ = write!(out, "\n  holds: {}{}", self.label(c), self.tail(c));
            }
            if kids.len() > 6 {
                let _ = write!(out, "\n  … {} more · display_elements(in=\"e{}\")", kids.len() - 6, n.r);
            }
        }
        out
    }
}

/// Flags without `focused`: focus follows every click, so it is noise in a diff.
fn calm_flags(f: &str) -> String {
    f.split_whitespace().filter(|x| *x != "focused").collect::<Vec<_>>().join(" ")
}

fn flags_text(f: &str) -> String {
    if f.trim().is_empty() {
        "none".to_string()
    } else {
        format!("[{}]", f.split_whitespace().collect::<Vec<_>>().join(","))
    }
}

fn diff_key<'a>(
    s: &'a Snapshot,
    i: usize,
    occ: &mut HashMap<(&'a str, &'a str), usize>,
) -> String {
    let n = &s.nodes[i];
    if s.native {
        let cnt = occ.entry((n.role.as_str(), n.name.as_str())).or_insert(0);
        *cnt += 1;
        format!("{}|{}|{}", n.role, n.name, *cnt)
    } else {
        format!("e{}", n.r)
    }
}

/// True when two snapshots belong to different apps, documents, or SPA routes.
pub fn screen_changed_target(prev: &Snapshot, new: &Snapshot) -> bool {
    prev.native != new.native
        || prev.app != new.app
        || (!new.native && (prev.doc != new.doc || base_url(&prev.url) != base_url(&new.url)))
}

/// What changed between two snapshots of the same page (added, removed, changed, scrolled, modal).
pub fn render_diff(prev: &Snapshot, new: &Snapshot) -> String {
    if prev.native != new.native || prev.app != new.app {
        return format!(
            "switched → {} \"{}\" · display_elements() to inspect",
            new.app,
            clip(&new.title, 60)
        );
    }
    if !new.native && (prev.doc != new.doc || base_url(&prev.url) != base_url(&new.url)) {
        return format!(
            "navigated → \"{}\" · display_elements() for the new page",
            clip(&new.title, 60)
        );
    }
    let interesting = |s: &Snapshot, i: usize| -> bool {
        let n = &s.nodes[i];
        n.act || n.role == "heading" || is_map_role(&n.role) || is_info_role(&n.role)
    };

    let mut old_occ: HashMap<(&str, &str), usize> = HashMap::new();
    let mut old: HashMap<String, usize> = HashMap::new();
    for i in 0..prev.nodes.len() {
        if interesting(prev, i) {
            old.insert(diff_key(prev, i, &mut old_occ), i);
        }
    }
    let mut cur_occ: HashMap<(&str, &str), usize> = HashMap::new();
    let mut cur: HashMap<String, usize> = HashMap::new();
    let mut new_keys: Vec<(usize, String)> = Vec::new();
    for i in 0..new.nodes.len() {
        if interesting(new, i) {
            let k = diff_key(new, i, &mut cur_occ);
            cur.insert(k.clone(), i);
            new_keys.push((i, k));
        }
    }

    let (mut added, mut removed, mut changed) = (0usize, 0usize, 0usize);
    let mut lines: Vec<String> = Vec::new();
    if prev.modal != new.modal {
        match new.modal {
            Some(m) => lines.push(format!("modal opened: {}{}", new.label(m), new.tail(m))),
            None => lines.push("modal closed".to_string()),
        }
    }
    for (i, k) in new_keys {
        match old.get(&k) {
            None => {
                added += 1;
                let mut l = format!("+ {}{}", new.label(i), new.tail(i));
                if let Some(p) = new.nodes[i].parent {
                    let _ = write!(l, " in e{}", new.nodes[p].r);
                }
                lines.push(l);
            }
            Some(&pi) => {
                let (p, n) = (&prev.nodes[pi], &new.nodes[i]);
                let (pf, nf) = (calm_flags(&p.flags), calm_flags(&n.flags));
                if pf != nf || p.value != n.value || p.name != n.name {
                    changed += 1;
                    let mut l = format!("~ {} e{}", new.label(i), n.r);
                    if pf != nf {
                        let _ = write!(l, " {} → {}", flags_text(&pf), flags_text(&nf));
                    }
                    if p.value != n.value {
                        let _ = write!(l, " =\"{}\"", clip(&n.value, 40));
                    }
                    if p.name != n.name {
                        let _ = write!(l, " (was \"{}\")", clip(&p.name, 30));
                    }
                    lines.push(l);
                }
            }
        }
    }
    let mut rem_occ: HashMap<(&str, &str), usize> = HashMap::new();
    for i in 0..prev.nodes.len() {
        if interesting(prev, i) {
            let k = diff_key(prev, i, &mut rem_occ);
            if !cur.contains_key(&k) {
                removed += 1;
                lines.push(format!("- {} e{}", prev.label(i), prev.nodes[i].r));
            }
        }
    }

    let scrolled = !new.native && prev.scroll_pct != new.scroll_pct;
    if added + removed + changed == 0 && lines.is_empty() {
        if scrolled {
            return format!(
                "scrolled {}% → {}% · display_elements() to see what's on screen",
                prev.scroll_pct, new.scroll_pct
            );
        }
        return "no changes".to_string();
    }
    let total = lines.len();
    let mut out = format!("changes +{added} −{removed} ~{changed}");
    if scrolled {
        let _ = write!(out, " · scroll {}% → {}%", prev.scroll_pct, new.scroll_pct);
    }
    for l in lines.iter().take(12) {
        out.push('\n');
        out.push_str(l);
    }
    if total > 12 {
        let _ = write!(out, "\n… {} more · display_elements()", total - 12);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // [ref, parent, role, name, flags, level, x, y, w, h, vis, value]
    fn page() -> Value {
        json!({
            "doc": "d1", "url": "https://en.wikipedia.org/wiki/Wayland_(protocol)",
            "title": "Wayland - Wiki", "w": 1280, "h": 630, "sy": 0, "sh": 6300,
            "n": [
                [1, -1, "banner", "", "", 0, 0, 0, 1280, 80, 0, ""],
                [2, 0, "button", "Main menu", "collapsed", 0, 0, 0, 40, 40, 0, ""],
                [3, 0, "link", "Donate", "", 0, 900, 0, 60, 20, 0, ""],
                [4, 0, "search", "", "", 0, 300, 0, 400, 30, 0, ""],
                [5, 3, "textbox", "Search Wikipedia", "focused", 0, 300, 0, 300, 30, 0, "wayl"],
                [6, -1, "navigation", "Contents", "", 0, 0, 100, 200, 400, 0, ""],
                [7, 5, "list", "", "", 0, 0, 100, 200, 300, 0, ""],
                [8, 6, "link", "Overview", "", 0, 0, 100, 100, 20, 0, ""],
                [9, 6, "link", "Software architecture", "", 0, 0, 130, 100, 20, 0, ""],
                [10, 6, "button", "Toggle subsection", "collapsed", 0, 0, 130, 20, 20, 0, ""],
                [11, -1, "main", "", "", 0, 300, 100, 900, 5000, 0, ""],
                [12, 10, "heading", "Wayland (protocol)", "", 1, 300, 100, 500, 40, 0, ""],
                [13, 10, "heading", "Software architecture", "", 2, 300, 900, 500, 30, 2, ""],
                [14, 10, "link", "Weston", "", 0, 300, 960, 50, 20, 2, ""],
                [15, 10, "heading", "References", "", 2, 300, 4000, 500, 30, 2, ""],
                [16, 10, "link", "Donate", "", 0, 300, 4100, 50, 20, 2, ""],
                [17, -1, "contentinfo", "", "", 0, 0, 6000, 1280, 200, 2, ""]
            ]
        })
    }

    /// Parents are row indexes: banner(0) holds rows 1-3, search(3) holds textbox(4), etc.
    fn fix_parents(v: &mut Value) {
        let parents = [-1, 0, 0, 0, 3, -1, 5, 6, 6, 6, -1, 10, 10, 10, 10, 10, -1];
        for (row, p) in v["n"].as_array_mut().unwrap().iter_mut().zip(parents) {
            row[1] = json!(p);
        }
    }

    fn snap() -> Snapshot {
        let mut v = page();
        fix_parents(&mut v);
        Snapshot::from_page(&v, "chromium", "", false).unwrap()
    }

    #[test]
    fn parses_refs() {
        assert_eq!(parse_ref("e34"), Some(34));
        assert_eq!(parse_ref(" 7 "), Some(7));
        assert_eq!(parse_ref("Contents"), None);
        assert_eq!(parse_ref("e"), None);
    }

    #[test]
    fn default_view_shows_screen_then_nested_map() {
        let s = snap();
        let out = s.render_default(40, 0);
        assert!(out.contains("chromium \"Wayland - Wiki\" · en.wikipedia.org/wiki/Wayland_(protocol) · 1280x630 · scroll 0%"), "{out}");
        assert!(out.contains("on screen"));
        assert!(out.contains("banner e1 (3)"), "{out}");
        assert!(out.contains("  button \"Main menu\" e2 [collapsed]"), "{out}");
        assert!(out.contains("textbox \"Search Wikipedia\" e5 =\"wayl\" [focused]"), "{out}");
        // list inside navigation is transparent, so links indent directly under navigation
        assert!(out.contains("navigation \"Contents\" e6 (3)\n  link \"Overview\" e8"), "{out}");
        let screen = out.split("page map").next().unwrap();
        assert!(!screen.contains("References"), "{out}");
        let map = out.split("page map").nth(1).unwrap();
        // Headings nest inside main, while contentinfo sits cleanly at top level at the bottom.
        assert!(map.contains("main e11 (2)\n  h1 \"Wayland (protocol)\" e12 (2)\n    h2 \"Software architecture\" e13 ↓ (1)\n    h2 \"References\" e15 ↓ (1)\ncontentinfo e17 ↓"), "{map}");
        // Skip > 0 omits repeating the page map
        let page2 = s.render_default(5, 5);
        assert!(!page2.contains("page map"), "{page2}");
    }

    #[test]
    fn collapsed_map_summarizes_each_section() {
        let mut v = page();
        fix_parents(&mut v);
        // Add 10 links under Software architecture (row 12 is h2, parent main=10)
        let rows = v["n"].as_array_mut().unwrap();
        let ref_pos = 14; // insert before References (row 14)
        for k in 0..10 {
            rows.insert(
                ref_pos + k,
                json!([100 + k, 10, "link", format!("Item {k}"), "", 0, 300, 1000 + k * 20, 50, 20, 2, ""]),
            );
        }
        // Fix parent index for References, Donate, contentinfo shifted by +10
        for row in rows.iter_mut().skip(ref_pos + 10) {
            let p = row[1].as_i64().unwrap();
            if p >= 0 {
                row[1] = json!(p);
            }
        }
        let s = Snapshot::from_page(&v, "chromium", "", false).unwrap();
        let map = s.render_map(8, 120, 0);
        assert!(map.contains("h2 \"Software architecture\" e13 ↓ (11)"), "{map}");
        assert!(map.contains("… 3 more · in=\"e13\""), "{map}");
    }

    #[test]
    fn find_reports_where_each_match_lives() {
        let s = snap();
        let out = s.render_find("donate", "", 10, 0);
        assert!(out.starts_with("find \"donate\" · 2 matches"), "{out}");
        assert!(out.contains("link \"Donate\" e3 — banner #2/3"), "{out}");
        assert!(out.contains("link \"Donate\" e16 ↓ — main #5/5 § References"), "{out}");
        let arch = s.render_find("software architecture", "", 10, 0);
        assert!(arch.contains("link \"Software architecture\" e9 — navigation \"Contents\" #2/3"), "{arch}");
        assert!(arch.contains("h2 \"Software architecture\" e13 ↓ — main"), "{arch}");
        // Multi-word out-of-order search
        let mw = s.render_find("wikipedia search", "", 10, 0);
        assert!(mw.contains("Search Wikipedia"), "{mw}");
    }

    #[test]
    fn find_keeps_few_sibling_buttons_distinct_and_collapses_many() {
        let v = json!({
            "doc": "d1", "url": "https://app.test", "title": "Todos", "w": 800, "h": 600, "sy": 0, "sh": 600,
            "n": [
                [1, -1, "main", "", "", 0, 0, 0, 800, 600, 0, ""],
                [2, 0, "link", "Task A", "", 0, 0, 10, 50, 20, 0, ""],
                [3, 0, "button", "Delete", "", 0, 100, 10, 50, 20, 0, ""],
                [4, 0, "link", "Task B", "", 0, 0, 40, 50, 20, 0, ""],
                [5, 0, "button", "Delete", "", 0, 100, 40, 50, 20, 0, ""],
                [6, 0, "link", "Jump", "", 0, 0, 70, 50, 20, 0, ""],
                [7, 0, "link", "Jump", "", 0, 0, 90, 50, 20, 0, ""],
                [8, 0, "link", "Jump", "", 0, 0, 110, 50, 20, 0, ""],
                [9, 0, "link", "Jump", "", 0, 0, 130, 50, 20, 0, ""]
            ]
        });
        let s = Snapshot::from_page(&v, "chromium", "", false).unwrap();
        let del = s.render_find("Delete", "", 10, 0);
        assert!(del.contains("e3") && del.contains("e5"), "{del}");
        assert!(del.contains("(after \"Task A\")") && del.contains("(after \"Task B\")"), "{del}");
        let jmp = s.render_find("Jump", "", 10, 0);
        assert!(jmp.contains("link \"Jump\" e6 ×4"), "{jmp}");
    }

    #[test]
    fn find_filters_by_role_and_pages() {
        let s = snap();
        let out = s.render_find("", "h2", 1, 0);
        assert!(out.contains("2 matches") && out.contains("… 1 more · skip=1"), "{out}");
        let page2 = s.render_find("", "h2", 1, 1);
        assert!(page2.contains("References"), "{page2}");
    }

    #[test]
    fn locate_shows_neighbours_and_children() {
        let s = snap();
        let out = s.render_locate(9);
        assert!(out.contains("in: navigation \"Contents\" #2/3"), "{out}");
        assert!(out.contains("prev: link \"Overview\" e8"), "{out}");
        assert!(out.contains("next: button \"Toggle subsection\" e10 [collapsed]"), "{out}");
        assert!(s.render_locate(999).starts_with("error: e999"));
    }

    #[test]
    fn scope_by_name_ref_and_heading_section() {
        let s = snap();
        let nav = s.render_scope("Contents", 3, 40, 0);
        assert!(nav.starts_with("navigation \"Contents\" e6"), "{nav}");
        assert!(nav.contains("  link \"Overview\" e8"), "{nav}");
        let sec = s.render_scope("e13", 3, 40, 0);
        assert!(sec.contains("h2 \"Software architecture\" e13"), "{sec}");
        assert!(sec.contains("link \"Weston\" e14"), "{sec}");
        assert!(!sec.contains("References"), "{sec}");
        assert!(s.render_scope("zzz", 3, 40, 0).starts_with("error:"));
    }

    #[test]
    fn closed_region_does_not_leak_previous_section_heading() {
        let v = json!({
            "doc": "d1", "url": "https://a.test", "title": "Wiki", "w": 800, "h": 600, "sy": 0, "sh": 2000,
            "n": [
                [1, -1, "main", "", "", 0, 0, 0, 800, 2000, 0, ""],
                [2, 0, "region", "Overview", "", 0, 0, 100, 800, 300, 0, ""],
                [3, 1, "heading", "Overview", "", 2, 0, 100, 800, 30, 0, ""],
                [4, 0, "region", "Architecture", "", 0, 0, 500, 800, 300, 2, ""],
                [5, 3, "heading", "Architecture", "", 2, 0, 500, 800, 30, 2, ""],
                [6, 3, "link", "Mir", "", 0, 0, 540, 50, 20, 2, ""]
            ]
        });
        let s = Snapshot::from_page(&v, "chromium", "", false).unwrap();
        let f_reg = s.render_find("Architecture", "", 10, 0);
        assert!(!f_reg.contains("§ Overview"), "{f_reg}");
        let f_link = s.render_find("Mir", "", 10, 0);
        // path already says region "Architecture", so don't repeat § Architecture
        assert!(!f_link.contains("§ Architecture"), "{f_link}");
        // Scope for "Overview" shouldn't say also matches h2 "Overview" since it's inside Overview
        let sc = s.render_scope("Overview", 4, 40, 0);
        assert!(!sc.contains("also matches"), "{sc}");
    }

    #[test]
    fn outline_paging_hint() {
        let s = snap();
        let out = s.render_outline(2, 0);
        assert!(out.contains("… ") && out.contains("skip=2"), "{out}");
    }

    #[test]
    fn diff_reports_added_removed_changed_and_scroll() {
        let a = snap();
        let mut v = page();
        fix_parents(&mut v);
        let rows = v["n"].as_array_mut().unwrap();
        rows[1][4] = json!("expanded"); // menu opened
        rows.remove(14); // ref 15 heading gone
        rows.push(json!([99, 9, "link", "Wayland compositor", "", 0, 0, 160, 100, 20, 0, ""]));
        let b = Snapshot::from_page(&v, "chromium", "", false).unwrap();
        let out = render_diff(&a, &b);
        assert!(out.starts_with("changes +1 −1 ~1"), "{out}");
        assert!(out.contains("~ button \"Main menu\" e2 [collapsed] → [expanded]"), "{out}");
        assert!(out.contains("+ link \"Wayland compositor\" e99"), "{out}");
        assert!(out.contains("- h2 \"References\" e15"), "{out}");
        assert_eq!(render_diff(&a, &a), "no changes");

        // Scroll-only change
        let mut vs = page();
        fix_parents(&mut vs);
        vs["sy"] = json!(1000);
        let c = Snapshot::from_page(&vs, "chromium", "", false).unwrap();
        let sc = render_diff(&a, &c);
        assert!(sc.starts_with("scrolled 0% →"), "{sc}");
    }

    #[test]
    fn diff_detects_navigation_and_spa_route_change() {
        let a = snap();
        let mut v = page();
        v["doc"] = json!("d2");
        fix_parents(&mut v);
        let b = Snapshot::from_page(&v, "chromium", "", false).unwrap();
        assert!(render_diff(&a, &b).starts_with("navigated →"));

        // Same doc (SPA pushState) with changed URL path
        let mut v2 = page();
        v2["url"] = json!("https://en.wikipedia.org/wiki/Weston");
        fix_parents(&mut v2);
        let c = Snapshot::from_page(&v2, "chromium", "", false).unwrap();
        assert!(render_diff(&a, &c).starts_with("navigated →"));
    }

    #[test]
    fn modal_hides_the_page_behind() {
        let mut v = page();
        v["modal"] = json!(6);
        fix_parents(&mut v);
        let s = Snapshot::from_page(&v, "chromium", "", false).unwrap();
        let out = s.render_default(40, 0);
        assert!(out.contains("modal open"), "{out}");
        assert!(out.contains("navigation \"Contents\""), "{out}");
        assert!(!out.contains("Main menu"), "{out}");
    }

    #[test]
    fn native_fallback_normalizes_roles_and_groups() {
        let items = vec![
            json!({"id": 0, "role": "tool bar", "name": "Main", "depth": 1, "center": [100, 10], "in_viewport": true}),
            json!({"id": 1, "role": "push button", "name": "Save", "depth": 2, "center": [10, 20], "in_viewport": true,
                   "states": ["FOCUSED", "VISIBLE"]}),
            json!({"id": 2, "role": "text", "name": "", "depth": 2, "center": [0, 0]}),
            json!({"id": 3, "role": "menu item", "name": "Open", "depth": 0, "center": [30, 40], "in_viewport": false}),
        ];
        let s = Snapshot::from_items(&items, "gedit", "", "Untitled", [800, 600]);
        assert_eq!(s.nodes.len(), 3);
        let out = s.render_default(40, 0);
        assert!(out.contains("gedit \"Untitled\" · 800x600 · native · 3 elements"), "{out}");
        assert!(out.contains("toolbar \"Main\" e0 (1)\n  button \"Save\" e1 [focused]"), "{out}");
        assert_eq!(s.find_ref(3).unwrap().screen, Some([30, 40]));
    }

    #[test]
    fn prose_blocks_omit_refs_while_native_text_keeps_ref() {
        let v = json!({
            "doc": "d1", "url": "https://a.test/#", "title": "Doc", "w": 800, "h": 600, "sy": 0, "sh": 600,
            "n": [
                [1, -1, "main", "", "", 0, 0, 0, 800, 600, 0, ""],
                [2, 0, "prose", "Hello world", "", 0, 0, 10, 400, 20, 0, ""],
                [3, 1, "link", "world", "", 0, 50, 10, 40, 20, 0, ""]
            ]
        });
        let s = Snapshot::from_page(&v, "chromium", "", true).unwrap();
        let out = s.render_default(40, 0);
        assert!(out.contains("a.test · 800x600"), "{out}");
        assert!(out.contains("  text \"Hello world\" (1)\n    link \"world\" e3"), "{out}");
        assert!(!out.contains("e2"), "{out}");

        // Shell/native focused text box retains its ref e0
        let items = vec![json!({"id": 0, "role": "text", "name": "Search", "center": [50, 20], "states": ["FOCUSED"]})];
        let ns = Snapshot::from_items(&items, "shell", "", "", [1280, 720]);
        assert!(ns.render_default(40, 0).contains("text \"Search\" e0 [focused]"));
    }

    #[test]
    fn cut_prose_shows_ref_and_hidden_size() {
        let long = "word ".repeat(100); // 499 chars flattened
        let v = json!({"doc":"d1","url":"https://a.test/#","title":"Doc","w":800,"h":600,"sy":0,"sh":600,"n":[[1,-1,"main","","",0,0,0,800,600,0,""],[2,0,"prose",long,"",0,0,10,400,20,0,""]]});
        let s = Snapshot::from_page(&v, "chromium", "", true).unwrap();
        assert!(s.render_default(40, 0).contains(&format!("e2 [+{}]", 499 - (PREVIEW_CAP - 1))));
        let full = s.render_locate(2);
        assert!(full.contains("word word") && !full.contains("[+"), "{full}");
    }

    #[test]
    fn native_label_duplicating_button_name_is_dropped() {
        let items = vec![
            json!({"id": 0, "role": "push button", "name": "7", "center": [10, 10]}),
            json!({"id": 1, "role": "label", "name": "7", "center": [10, 10]}),
            json!({"id": 2, "role": "label", "name": "Result", "center": [30, 10]}),
            json!({"id": 3, "role": "label", "name": "Result", "center": [30, 10]}),
        ];
        let s = Snapshot::from_items(&items, "calc", "", "Calc", [400, 300]);
        let out = s.render_default(40, 0);
        assert_eq!(out.matches("\"7\"").count(), 1, "{out}");
        assert_eq!(out.matches("\"Result\"").count(), 2, "{out}");
    }

    #[test]
    fn colors_and_coords_render_inline() {
        let v = json!({
            "doc": "d1", "url": "https://a.test", "title": "App", "w": 800, "h": 600, "sy": 0, "sh": 600,
            "layout": {"theme": "light", "background": "#ffffff", "foreground": "#111111"},
            "n": [
                [1, -1, "button", "Submit", "", 0, 100, 200, 80, 40, 0, "", "#3366cc/#ffffff"]
            ]
        });
        let mut s = Snapshot::from_page(&v, "chromium", "", false).unwrap();
        s.shift_to_screen(1.0, [10.0, 20.0]);
        s.show_coords = true;
        s.show_colors = true;
        let out = s.render_default(40, 0);
        assert!(out.contains("palette: light · bg #ffffff · fg #111111"), "{out}");
        assert!(out.contains("button \"Submit\" e1 @(150,240) 80×40 #3366cc/#ffffff"), "{out}");
    }

    #[test]
    fn clip_flattens_and_truncates() {
        assert_eq!(clip("a \"b\"\n c", 20), "a 'b' c");
        assert_eq!(clip("abcdefghij", 5), "abcd…");
    }

    #[test]
    fn numeric_section_names_are_names_not_refs() {
        let mut v = page();
        fix_parents(&mut v);
        v["n"][14][3] = json!("2024"); // heading ref 15 is now a year
        let s = Snapshot::from_page(&v, "chromium", "", false).unwrap();
        assert!(s.render_scope("2024", 3, 40, 0).starts_with("h2 \"2024\" e15"), "name wins");
        assert!(s.render_scope("e15", 3, 40, 0).starts_with("h2 \"2024\" e15"), "eN is a ref");
        assert!(s.render_scope("15", 3, 40, 0).starts_with("h2 \"2024\" e15"), "bare number falls back to a ref");
    }

    #[test]
    fn paging_past_the_end_says_so() {
        let s = snap();
        assert!(s.render_find("", "h2", 1, 99).contains("nothing past skip=99"));
        assert!(s.render_scope("outline", 3, 5, 9999).contains("nothing past skip=9999"));
    }

    #[test]
    fn focus_only_changes_are_not_reported() {
        let a = snap();
        let mut v = page();
        fix_parents(&mut v);
        v["n"][2][4] = json!("focused"); // focus moved to the Donate link
        let b = Snapshot::from_page(&v, "chromium", "", false).unwrap();
        assert_eq!(render_diff(&a, &b), "no changes");
    }

    #[test]
    fn an_emptied_flag_set_reads_as_none() {
        let a = snap();
        let mut v = page();
        fix_parents(&mut v);
        v["n"][1][4] = json!(""); // menu no longer collapsed
        let b = Snapshot::from_page(&v, "chromium", "", false).unwrap();
        let out = render_diff(&a, &b);
        assert!(out.contains("[collapsed] → none"), "{out}");
    }

    #[test]
    fn openers_are_parsed_and_chained() {
        let mut v = page();
        fix_parents(&mut v);
        v["op"] = json!([[9, 4], [4, 2], [2, 9]]); // 9 <- 4 <- 2, then a cycle back to 9
        let s = Snapshot::from_page(&v, "chromium", "", false).unwrap();
        assert_eq!(s.openers, vec![(9, 4), (4, 2), (2, 9)]);
        let map: HashMap<u32, u32> = s.openers.iter().copied().collect();
        assert_eq!(opener_chain(&map, 9), vec![4, 2]);
        assert!(opener_chain(&map, 77).is_empty());
    }
}
