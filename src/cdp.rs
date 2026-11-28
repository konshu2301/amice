use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::display::status as display_status;

pub const EXTRACT_ELEMENTS_JS: &str = r##"
(() => {
    function getAccName(el) {
        if (!el) return '';
        const labelledby = el.getAttribute('aria-labelledby');
        if (labelledby) {
            const parts = labelledby.split(/\s+/).map(id => {
                const target = document.getElementById(id);
                return target ? (target.innerText || target.textContent || '').trim() : '';
            }).filter(Boolean);
            if (parts.length > 0) return parts.join(' ');
        }
        const ariaLabel = el.getAttribute('aria-label');
        if (ariaLabel && ariaLabel.trim()) return ariaLabel.trim();

        const tag = el.tagName.toLowerCase();
        if (tag === 'input' || tag === 'textarea') {
            const type = (el.getAttribute('type') || '').toLowerCase();
            if (['button', 'submit', 'reset'].includes(type) && el.value && el.value.trim()) {
                return el.value.trim();
            }
            const placeholder = el.getAttribute('placeholder');
            if (placeholder && placeholder.trim()) return placeholder.trim();
            if (el.value && el.value.trim()) return el.value.trim();
            if (el.labels && el.labels.length > 0) {
                const lbl = (el.labels[0].innerText || el.labels[0].textContent || '').trim();
                if (lbl) return lbl;
            }
        }
        if (tag === 'img') {
            const alt = el.getAttribute('alt');
            if (alt && alt.trim()) return alt.trim();
        }
        const title = el.getAttribute('title');
        if (title && title.trim()) return title.trim();

        const inner = (el.innerText || '').trim();
        if (inner) return inner;

        const childWithAria = el.querySelector('[aria-label]');
        if (childWithAria) {
            const val = (childWithAria.getAttribute('aria-label') || '').trim();
            if (val) return val;
        }
        const childImg = el.querySelector('img[alt]');
        if (childImg) {
            const val = (childImg.getAttribute('alt') || '').trim();
            if (val) return val;
        }
        const svgTitle = el.querySelector('svg title');
        if (svgTitle) {
            const val = (svgTitle.textContent || '').trim();
            if (val) return val;
        }

        const textContent = (el.textContent || '').trim();
        if (textContent) return textContent;

        const parentSummary = el.closest('summary');
        if (parentSummary && parentSummary !== el) {
            const st = (parentSummary.getAttribute('title') || parentSummary.innerText || parentSummary.textContent || '').trim();
            if (st) return st;
        }
        const parentLabel = el.closest('label');
        if (parentLabel && parentLabel !== el) {
            const lt = (parentLabel.innerText || parentLabel.textContent || '').trim();
            if (lt) return lt;
        }

        if (tag === 'a') {
            const card = el.closest('.snippet, [data-type], .video-card, article, section, .infobox');
            if (card) {
                const heading = card.querySelector('h1, h2, h3, h4, .title');
                if (heading && heading.innerText.trim()) {
                    return heading.innerText.trim() + ' (Thumbnail)';
                }
            }
            if (el.href) {
                try {
                    const u = new URL(el.href);
                    if (u.pathname === '/' || (el.className && el.className.includes('logo'))) {
                        return 'Logo';
                    }
                } catch(e) {}
            }
        }
        return '';
    }

    const textTags = new Set(['p', 'h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'blockquote', 'pre', 'code', 'figcaption', 'li', 'td', 'th', 'dt', 'dd', 'cite', 'caption', 'label']);
    const blockTags = new Set(['div', 'p', 'section', 'article', 'main', 'header', 'footer', 'ul', 'ol', 'form', 'table', 'details']);

    const results = [];
    const elements = document.querySelectorAll('*');
    let id = 0;
    const vh = window.innerHeight || document.documentElement.clientHeight;
    const vw = window.innerWidth || document.documentElement.clientWidth;

    for (const el of elements) {
        const tag = el.tagName.toLowerCase();
        if (['script', 'style', 'noscript', 'svg', 'path', 'g', 'polygon', 'polyline', 'circle', 'rect', 'line', 'use'].includes(tag)) continue;
        if (tag === 'svg' && (el.closest('button') || el.closest('a') || el.closest('summary'))) continue;

        const rect = el.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) continue;

        const style = window.getComputedStyle(el);
        if (style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0') continue;

        const text = getAccName(el);

        const interactiveAncestor = el.closest('button, a, summary');
        if (interactiveAncestor && interactiveAncestor !== el) {
            if (!el.getAttribute('role') && !text) continue;
        }

        const isInteractive = (
            ['a', 'button', 'input', 'textarea', 'select', 'summary'].includes(tag) ||
            Boolean(el.getAttribute('role')) ||
            Boolean(el.getAttribute('onclick')) ||
            el.tabIndex >= 0 ||
            style.cursor === 'pointer'
        );

        const isTextTag = textTags.has(tag);
        const hasBlockChildren = Array.from(el.children).some(c => blockTags.has(c.tagName.toLowerCase()));
        const isContentBlock = isTextTag || (!hasBlockChildren && (tag === 'div' || tag === 'span' || tag === 'strong' || tag === 'em'));

        if (isInteractive || (isContentBlock && text.length > 0)) {
            const x = Math.round(rect.left);
            const y = Math.round(rect.top);
            const w = Math.round(rect.width);
            const h = Math.round(rect.height);
            const inViewport = (rect.bottom > 0 && rect.right > 0 && rect.top < vh && rect.left < vw);

            let role = el.getAttribute('role') || tag;
            if (!isInteractive && isContentBlock) {
                if (tag === 'p') role = 'paragraph';
                else if (tag.startsWith('h') && tag.length === 2) role = 'heading';
                else if (tag === 'li') role = 'listitem';
                else if (!el.getAttribute('role')) role = 'text';
            }

            try {
                el.setAttribute('data-amice-id', String(id));
            } catch(e) {}

            const item = {
                id: id++,
                tag: tag,
                role: role,
                name: text.slice(0, 300),
                bbox: [x, y, w, h],
                center: [Math.round(x + w / 2), Math.round(y + h / 2)],
                in_viewport: inViewport
            };
            if (/*__INCLUDE_COLORS__*/false) {
                item.colors = _extractCssColors(el, style);
            }
            results.push(item);
        }
    }
    if (/*__WITH_LAYOUT__*/false) {
        return { elements: results, layout: _extractLayoutColors() };
    }
    return results;

    function _extractLayoutColors() {
        const htmlSt = window.getComputedStyle(document.documentElement);
        const body = document.body || document.documentElement;
        const bodySt = window.getComputedStyle(body);
        let bg = [255, 255, 255];
        const hBg = _parseRgba(htmlSt.backgroundColor);
        if (hBg) bg = _blendOver(hBg, bg);
        if (body !== document.documentElement) {
            const bBg = _parseRgba(bodySt.backgroundColor);
            if (bBg) bg = _blendOver(bBg, bg);
        }
        const fg = _parseRgba(bodySt.color);
        const lum = 0.2126 * bg[0] + 0.7152 * bg[1] + 0.0722 * bg[2];
        const out = {
            background: _toHex(bg[0], bg[1], bg[2]),
            theme: lum < 128 ? 'dark' : 'light',
            source: 'cdp'
        };
        if (fg) {
            const fgRgb = _blendOver(fg, bg);
            out.foreground = _toHex(fgRgb[0], fgRgb[1], fgRgb[2]);
        }
        return out;
    }

    function _parseRgba(css) {
        if (!css || css === 'transparent' || css === 'none') return null;
        const m = css.match(/rgba?\(\s*([\d.]+)[\s,]+([\d.]+)[\s,]+([\d.]+)(?:\s*[,/]\s*([\d.]+%?))?\s*\)/i);
        if (!m) return null;
        let a = 1.0;
        if (m[4] !== undefined) {
            a = m[4].endsWith('%') ? parseFloat(m[4]) / 100.0 : parseFloat(m[4]);
        }
        if (isNaN(a) || a <= 0.01) return null;
        return [Math.round(parseFloat(m[1])), Math.round(parseFloat(m[2])), Math.round(parseFloat(m[3])), a];
    }

    function _toHex(r, g, b) {
        return '#' + [r, g, b].map(v => Math.max(0, Math.min(255, Math.round(v))).toString(16).padStart(2, '0')).join('');
    }

    function _blendOver(fg, bg) {
        const a = fg[3];
        if (a >= 0.99) return [fg[0], fg[1], fg[2]];
        return [
            Math.round(fg[0] * a + bg[0] * (1 - a)),
            Math.round(fg[1] * a + bg[1] * (1 - a)),
            Math.round(fg[2] * a + bg[2] * (1 - a))
        ];
    }

    function _extractCssColors(node, elStyle) {
        const layers = [];
        let cur = node;
        for (let depth = 0; depth < 32 && cur; depth++) {
            const st = (cur === node) ? elStyle : window.getComputedStyle(cur);
            const rgba = _parseRgba(st.backgroundColor);
            if (rgba) {
                layers.push(rgba);
                if (rgba[3] >= 0.99) break;
            }
            cur = cur.parentElement;
        }

        let bgRgb = [255, 255, 255];
        if (layers.length > 0) {
            let startIdx = layers.length - 1;
            if (layers[startIdx][3] >= 0.99) {
                bgRgb = [layers[startIdx][0], layers[startIdx][1], layers[startIdx][2]];
                startIdx--;
            }
            for (let k = startIdx; k >= 0; k--) {
                bgRgb = _blendOver(layers[k], bgRgb);
            }
        }

        const bgImg = elStyle.backgroundImage;
        const hasGradient = Boolean(bgImg && bgImg !== 'none' && bgImg.indexOf('gradient(') !== -1);
        const gradientStops = [];
        let firstGradientRgb = null;
        if (hasGradient) {
            const re = /rgba?\([^)]+\)/gi;
            let gm;
            while ((gm = re.exec(bgImg)) !== null && gradientStops.length < 4) {
                const gr = _parseRgba(gm[0]);
                if (gr) {
                    if (!firstGradientRgb) firstGradientRgb = _blendOver(gr, bgRgb);
                    const hex = _toHex(gr[0], gr[1], gr[2]);
                    if (gradientStops.indexOf(hex) === -1) gradientStops.push(hex);
                }
            }
        }

        const selfBg = _parseRgba(elStyle.backgroundColor);
        if (!selfBg && firstGradientRgb) {
            bgRgb = firstGradientRgb;
        }

        const out = {
            background: _toHex(bgRgb[0], bgRgb[1], bgRgb[2]),
            theme: (0.2126 * bgRgb[0] + 0.7152 * bgRgb[1] + 0.0722 * bgRgb[2]) < 128 ? 'dark' : 'light',
            source: 'cdp'
        };

        const fgRgba = _parseRgba(elStyle.color);
        if (fgRgba) {
            const fgRgb = _blendOver(fgRgba, bgRgb);
            out.foreground = _toHex(fgRgb[0], fgRgb[1], fgRgb[2]);
        }

        const bw = parseFloat(elStyle.borderTopWidth || '0');
        if (bw > 0 && elStyle.borderTopStyle !== 'none') {
            const brRgba = _parseRgba(elStyle.borderTopColor);
            if (brRgba) {
                const brRgb = _blendOver(brRgba, bgRgb);
                out.border = _toHex(brRgb[0], brRgb[1], brRgb[2]);
            }
        }

        if (gradientStops.length > 0) {
            out.gradient = gradientStops;
            out.has_gradient = true;
        } else if (bgImg && bgImg !== 'none') {
            out.has_gradient = true;
        }
        return out;
    }
})()
"##;

#[derive(Clone, Debug)]
pub struct CdpClient {
    pub port: u16,
    pub active_target_id: Option<String>,
}

fn url_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

async fn http_request_local(port: u16, method: &str, path: &str) -> Result<String, String> {
    let addr = format!("127.0.0.1:{port}");
    let mut stream = tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(&addr))
        .await
        .map_err(|_| format!("CDP HTTP connect timeout on port {port}"))?
        .map_err(|e| format!("CDP HTTP connect failed on port {port}: {e}"))?;

    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUser-Agent: amice-cdp\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| format!("CDP HTTP write failed: {e}"))?;

    let mut raw = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut header_end: Option<usize> = None;
    let mut content_length: Option<usize> = None;

    loop {
        let n = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
            .await
            .map_err(|_| "CDP HTTP read timeout".to_string())?
            .map_err(|e| format!("CDP HTTP read failed: {e}"))?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);

        if header_end.is_none() {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let headers_str = String::from_utf8_lossy(&raw[..pos]);
                for line in headers_str.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            if let Ok(len) = v.trim().parse::<usize>() {
                                content_length = Some(len);
                            }
                        }
                    }
                }
            }
        }

        if let (Some(hend), Some(clen)) = (header_end, content_length) {
            if raw.len() >= hend + clen {
                raw.truncate(hend + clen);
                break;
            }
        }
    }

    let split_pos = header_end.ok_or_else(|| "Malformed CDP HTTP response".to_string())?;
    let body = &raw[split_pos..];
    Ok(String::from_utf8_lossy(body).to_string())
}

impl CdpClient {
    pub fn discover_port() -> u16 {
        let st = display_status();
        if st.get("running").and_then(Value::as_bool) == Some(true) {
            if let Some(metas) = st.get("meta").and_then(Value::as_array) {
                for m in metas.iter().rev() {
                    if let Some(p) = m.get("debug_port").and_then(Value::as_u64) {
                        return p as u16;
                    }
                }
            }
        }
        9222
    }

    pub fn new(port: Option<u16>) -> Self {
        Self {
            port: port.unwrap_or_else(Self::discover_port),
            active_target_id: None,
        }
    }

    pub async fn get_targets(&self) -> Result<Vec<Value>, String> {
        let body = http_request_local(self.port, "GET", "/json").await?;
        let arr: Vec<Value> =
            serde_json::from_str(&body).map_err(|e| format!("Invalid CDP /json payload: {e}"))?;
        Ok(arr)
    }

    pub async fn list_tabs(&self) -> Result<Vec<Value>, String> {
        let targets = self.get_targets().await?;
        let pages: Vec<&Value> = targets
            .iter()
            .filter(|t| t.get("type").and_then(Value::as_str) == Some("page"))
            .collect();
        let mut out = Vec::new();
        for (idx, p) in pages.into_iter().enumerate() {
            let pid = p.get("id").and_then(Value::as_str).unwrap_or("");
            let active = match &self.active_target_id {
                Some(aid) => pid == aid,
                None => idx == 0,
            };
            out.push(json!({
                "id": pid,
                "title": p.get("title").and_then(Value::as_str).unwrap_or(""),
                "url": p.get("url").and_then(Value::as_str).unwrap_or(""),
                "active": active,
            }));
        }
        Ok(out)
    }

    pub async fn get_primary_target(&self) -> Result<Option<Value>, String> {
        let targets = self.get_targets().await?;
        let pages: Vec<&Value> = targets
            .iter()
            .filter(|t| t.get("type").and_then(Value::as_str) == Some("page"))
            .collect();
        if pages.is_empty() {
            return Ok(targets.into_iter().next());
        }
        if let Some(aid) = &self.active_target_id {
            if let Some(found) = pages
                .iter()
                .find(|p| p.get("id").and_then(Value::as_str) == Some(aid.as_str()))
            {
                return Ok(Some((*found).clone()));
            }
        }
        Ok(Some(pages[0].clone()))
    }

    pub async fn switch_tab(&mut self, target_id: &str) -> bool {
        if http_request_local(self.port, "GET", &format!("/json/activate/{target_id}"))
            .await
            .is_ok()
        {
            self.active_target_id = Some(target_id.to_string());
            true
        } else {
            false
        }
    }

    pub async fn new_tab(&mut self, url: &str) -> Result<Value, String> {
        let encoded = url_encode_query(url);
        let body = http_request_local(self.port, "PUT", &format!("/json/new?{encoded}")).await?;
        let tab: Value = serde_json::from_str(&body)
            .map_err(|e| format!("Invalid new tab JSON: {e}"))?;
        if let Some(tid) = tab.get("id").and_then(Value::as_str) {
            self.active_target_id = Some(tid.to_string());
        }
        Ok(tab)
    }

    pub async fn close_tab(&mut self, target_id: Option<&str>) -> bool {
        let resolved = match target_id.filter(|s| !s.is_empty()) {
            Some(t) => Some(t.to_string()),
            None => match self.active_target_id.clone() {
                Some(t) => Some(t),
                None => self
                    .get_primary_target()
                    .await
                    .ok()
                    .flatten()
                    .and_then(|p| p.get("id").and_then(Value::as_str).map(ToString::to_string)),
            },
        };
        let Some(tid) = resolved else {
            return false;
        };
        if http_request_local(self.port, "GET", &format!("/json/close/{tid}"))
            .await
            .is_ok()
        {
            if self.active_target_id.as_deref() == Some(&tid) {
                self.active_target_id = None;
            }
            true
        } else {
            false
        }
    }

    async fn cdp_command(
        &self,
        method: &str,
        params: Value,
        target_ws_url: Option<&str>,
    ) -> Result<Value, String> {
        let ws_url = match target_ws_url {
            Some(u) => u.to_string(),
            None => {
                let target = self
                    .get_primary_target()
                    .await?
                    .ok_or_else(|| format!("No inspectable page found on CDP port {}", self.port))?;
                target
                    .get("webSocketDebuggerUrl")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("Missing webSocketDebuggerUrl on port {}", self.port))?
                    .to_string()
            }
        };

        let (mut ws, _) = tokio::time::timeout(Duration::from_secs(5), connect_async(&ws_url))
            .await
            .map_err(|_| "CDP WebSocket connect timeout".to_string())?
            .map_err(|e| format!("CDP WebSocket connect failed: {e}"))?;

        let payload = json!({
            "id": 1,
            "method": method,
            "params": params,
        })
        .to_string();

        ws.send(Message::Text(payload.into()))
            .await
            .map_err(|e| format!("CDP WS send failed: {e}"))?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while let Ok(Some(msg_res)) = tokio::time::timeout_at(deadline, ws.next()).await {
            let msg = msg_res.map_err(|e| format!("CDP WS recv failed: {e}"))?;
            if let Message::Text(txt) = msg {
                let data: Value = serde_json::from_str(&txt)
                    .map_err(|e| format!("Invalid CDP WS JSON: {e}"))?;
                if data.get("id").and_then(Value::as_i64) == Some(1) {
                    let _ = ws.close(None).await;
                    if let Some(err) = data.get("error") {
                        return Err(format!("CDP {method} error: {err}"));
                    }
                    return Ok(data.get("result").cloned().unwrap_or(Value::Null));
                }
            }
        }
        Err(format!("CDP {method} timed out"))
    }

    pub async fn evaluate(&self, script: &str, target_ws_url: Option<&str>) -> Result<Value, String> {
        let res = self
            .cdp_command(
                "Runtime.evaluate",
                json!({
                    "expression": script,
                    "returnByValue": true,
                    "awaitPromise": true,
                }),
                target_ws_url,
            )
            .await?;
        Ok(res
            .get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }

    /// `[devicePixelRatio, innerWidth, innerHeight]` of the active page (CSS px units).
    pub async fn viewport_metrics(&self) -> Option<[f64; 3]> {
        let val = self
            .evaluate("[window.devicePixelRatio, window.innerWidth, window.innerHeight]", None)
            .await
            .ok()?;
        let a = val.as_array()?;
        if a.len() != 3 {
            return None;
        }
        Some([a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?])
    }

    pub async fn scroll_into_view(&self, element_id: i64) -> Option<[i32; 2]> {
        let script = format!(
            "(() => {{
                const el = document.querySelector('[data-amice-id=\"{element_id}\"]');
                if (el) {{
                    el.scrollIntoView({{behavior: 'instant', block: 'center', inline: 'center'}});
                    const r = el.getBoundingClientRect();
                    return [Math.round(r.left + r.width / 2), Math.round(r.top + r.height / 2)];
                }}
                return null;
            }})()"
        );
        let val = self.evaluate(&script, None).await.ok()?;
        let arr = val.as_array()?;
        if arr.len() == 2 {
            Some([arr[0].as_i64()? as i32, arr[1].as_i64()? as i32])
        } else {
            None
        }
    }

    pub async fn navigate(&self, url: &str) -> bool {
        self.cdp_command("Page.navigate", json!({"url": url}), None)
            .await
            .map(|r| r.get("errorText").and_then(Value::as_str).is_none())
            .unwrap_or(false)
    }

    pub async fn dump_ui_tree(&self, include_colors: bool) -> Result<Vec<Value>, String> {
        let script = if include_colors {
            EXTRACT_ELEMENTS_JS.replacen("/*__INCLUDE_COLORS__*/false", "true", 1)
        } else {
            EXTRACT_ELEMENTS_JS.to_string()
        };
        let val = self.evaluate(&script, None).await?;
        Ok(val.as_array().cloned().unwrap_or_default())
    }

    pub async fn dump_ui_with_colors(&self, include_colors: bool) -> Result<(Vec<Value>, Value), String> {
        let mut script = EXTRACT_ELEMENTS_JS.replacen("/*__WITH_LAYOUT__*/false", "true", 1);
        if include_colors {
            script = script.replacen("/*__INCLUDE_COLORS__*/false", "true", 1);
        }
        let val = self.evaluate(&script, None).await?;
        let els = val
            .get("elements")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let layout = val.get("layout").cloned().unwrap_or_else(|| json!({}));
        Ok((els, layout))
    }

    pub fn filter_and_rank(elements: Vec<Value>, query: &str, role: Option<&str>) -> Vec<Value> {
        let q = query.trim().to_lowercase();
        let r_lower = role.map(|r| r.to_lowercase());

        let primary_tags = ["button", "a", "input", "textarea", "select", "summary"];
        let primary_roles = [
            "button", "link", "tab", "menuitem", "checkbox", "radio", "textbox", "searchbox",
        ];
        let container_tags = [
            "header", "section", "nav", "form", "footer", "ul", "ol", "div", "body", "main",
        ];

        let mut scored: Vec<(i32, Value)> = Vec::new();
        for el in elements {
            let name = el
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase();
            let el_role = el
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase();
            let el_tag = el
                .get("tag")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase();

            if let Some(rl) = &r_lower {
                if !el_role.contains(rl.as_str()) && el_tag != *rl {
                    continue;
                }
            }
            if !q.is_empty() && !name.contains(&q) {
                continue;
            }

            let mut score = 0i32;
            if !q.is_empty() {
                if name == q {
                    score += 100;
                } else if name.starts_with(&q) {
                    score += 40;
                }
                let diff = name.len().saturating_sub(q.len()) as i32;
                score -= (diff / 2).min(30);
            }

            if primary_tags.contains(&el_tag.as_str()) || primary_roles.contains(&el_role.as_str()) {
                score += 50;
            } else if matches!(el_tag.as_str(), "div" | "span")
                && (primary_roles.contains(&el_role.as_str()) || !el_role.is_empty())
            {
                score += 30;
            } else if container_tags.contains(&el_tag.as_str()) {
                score -= 30;
            }

            if el.get("in_viewport").and_then(Value::as_bool) == Some(true) {
                score += 20;
            }

            if let Some(bbox) = el.get("bbox").and_then(Value::as_array) {
                if bbox.len() == 4 {
                    let w = bbox[2].as_i64().unwrap_or(0);
                    let h = bbox[3].as_i64().unwrap_or(0);
                    let area = w * h;
                    if area > 0 && area < 40_000 {
                        score += 10;
                    } else if area > 200_000 {
                        score -= 20;
                    }
                }
            }

            scored.push((score, el));
        }

        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        scored.into_iter().map(|(_, el)| el).collect()
    }

    pub async fn find_elements_with_colors(
        &self,
        query: &str,
        role: Option<&str>,
    ) -> Result<(Vec<Value>, Value), String> {
        let (mut elements, layout) = self.dump_ui_with_colors(true).await?;
        if !query.is_empty() || role.is_some() {
            elements = Self::filter_and_rank(elements, query, role);
        }
        Ok((elements, layout))
    }

    pub async fn find_elements(
        &self,
        query: &str,
        role: Option<&str>,
        include_colors: bool,
    ) -> Result<Vec<Value>, String> {
        let elements = self.dump_ui_tree(include_colors).await?;
        Ok(Self::filter_and_rank(elements, query, role))
    }
}
