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

    /*__COLOR_HELPERS__*/
})()
"##;

const CSS_COLOR_HELPERS_JS: &str = r##"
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
"##;

const HIT_HELPERS_JS: &str = r##"
    function _hitAt(root, x, y) {
        let t = root.elementFromPoint(x, y);
        while (t) {
            if (t.shadowRoot) {
                const s = t.shadowRoot.elementFromPoint(x, y);
                if (s && s !== t) { t = s; continue; }
            }
            if (t.tagName === 'IFRAME') {
                try {
                    const idoc = t.contentDocument;
                    if (idoc) {
                        const r = t.getBoundingClientRect();
                        const st = (t.ownerDocument.defaultView || window).getComputedStyle(t);
                        x -= r.left + (parseFloat(st.borderLeftWidth) || 0) + (parseFloat(st.paddingLeft) || 0);
                        y -= r.top + (parseFloat(st.borderTopWidth) || 0) + (parseFloat(st.paddingTop) || 0);
                        const inner = idoc.elementFromPoint(x, y);
                        if (inner) { t = inner; continue; }
                    }
                } catch (e) {}
            }
            break;
        }
        return t;
    }
    function _coveredBy(el, t) {
        if (!t) return false;
        for (let n = t; n; n = n.parentNode || n.host) {
            if (n === el || n.control === el || (el.labels && Array.from(el.labels).includes(n))) return false;
        }
        return true;
    }
"##;

/// Walks the page once and returns its accessible tree as compact rows, in document order:
/// `[ref, parentRow, role, name, flags, level, x, y, w, h, vis, value]`.
/// Only actions, headings, landmarks, alerts and lists are kept (plus prose blocks when `text=true`);
/// wrappers collapse into their parents. Refs are stable for the life of the document.
pub const SNAPSHOT_JS: &str = r##"
(() => {
    const W = window, D = document;
    const INCLUDE_TEXT = /*__INCLUDE_TEXT__*/false;
    const INCLUDE_COLORS = /*__INCLUDE_COLORS__*/false;
    const REF_BASE = /*__REF_BASE__*/1;
    if (!W.__amice) W.__amice = { doc: Math.random().toString(36).slice(2, 8), next: REF_BASE };
    else if (W.__amice.next < REF_BASE) W.__amice.next = REF_BASE;
    const A = W.__amice;
    const vh = W.innerHeight || D.documentElement.clientHeight;
    const vw = W.innerWidth || D.documentElement.clientWidth;
    const MAXN = 20000;
    const rows = [];
    const openers = [];
    let trunc = false;

    const SKIP = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'HEAD', 'META', 'LINK', 'SVG']);
    const INTER = new Set(['link', 'button', 'textbox', 'searchbox', 'checkbox', 'radio', 'combobox',
        'menuitem', 'menuitemcheckbox', 'menuitemradio', 'tab', 'switch', 'slider', 'spinbutton',
        'option', 'treeitem', 'clickable']);
    const FIELD = new Set(['textbox', 'searchbox', 'combobox', 'slider', 'spinbutton']);
    const KEEP_ARIA = new Set([...INTER, 'banner', 'navigation', 'main', 'contentinfo',
        'complementary', 'search', 'form', 'region', 'dialog', 'alertdialog', 'tablist',
        'toolbar', 'menu', 'menubar', 'listbox', 'radiogroup', 'tree', 'group',
        'heading', 'list', 'alert', 'status', 'log', 'article']);
    const INTER_SEL = 'a[href],button,input,select,textarea,summary,[role="button"],[role="link"],[role="textbox"],[role="searchbox"],[role="checkbox"],[role="radio"],[role="tab"],[role="menuitem"]';

    const clip = (s, n) => {
        s = (s || '').replace(/\s+/g, ' ').trim();
        return s.length > n ? s.slice(0, n - 1) + '\u2026' : s;
    };

    const hasLabel = el => Boolean((el.getAttribute('aria-label') || '').trim() || (el.getAttribute('aria-labelledby') || '').trim());

    function roleOf(el, inText) {
        const tag = el.tagName;
        const rawRole = (el.getAttribute('role') || '').trim().toLowerCase();
        if (rawRole) {
            const toks = rawRole.split(/\s+/).filter(r => r && r !== 'presentation' && r !== 'none' && r !== 'generic' && r !== 'text');
            const interHit = toks.find(r => INTER.has(r));
            if (interHit) return interHit;
            if (toks.length) {
                const ar = toks[0];
                if (tag === 'A' && el.hasAttribute('href') && !KEEP_ARIA.has(ar)) return 'link';
                if ((ar === 'region' || ar === 'form' || ar === 'group') && !hasLabel(el)) return '';
                if (KEEP_ARIA.has(ar)) return ar;
                if (INCLUDE_TEXT && ar === 'note' && !inText) return 'prose';
            }
        }
        switch (tag) {
            case 'A': return el.hasAttribute('href') ? 'link' : '';
            case 'BUTTON': case 'SUMMARY': return 'button';
            case 'SELECT': return 'combobox';
            case 'TEXTAREA': return 'textbox';
            case 'INPUT': {
                const t = (el.getAttribute('type') || 'text').toLowerCase();
                if (t === 'hidden') return '';
                if (['button', 'submit', 'reset', 'image', 'file', 'color'].includes(t)) return 'button';
                if (t === 'checkbox') return 'checkbox';
                if (t === 'radio') return 'radio';
                if (t === 'range') return 'slider';
                if (t === 'search') return 'searchbox';
                return 'textbox';
            }
            case 'H1': case 'H2': case 'H3': case 'H4': case 'H5': case 'H6': return 'heading';
            case 'NAV': return 'navigation';
            case 'MAIN': return 'main';
            case 'ASIDE': return 'complementary';
            case 'SEARCH': return 'search';
            case 'HEADER': return el.closest('article,section,main,aside,nav') ? '' : 'banner';
            case 'FOOTER': return el.closest('article,section,main,aside,nav') ? '' : 'contentinfo';
            case 'FORM': return (hasLabel(el) || el.getAttribute('name')) ? 'form' : '';
            case 'SECTION': return hasLabel(el) ? 'region' : '';
            case 'ARTICLE': return hasLabel(el) ? 'article' : '';
            case 'FIELDSET': {
                const lg = el.querySelector(':scope > legend');
                return (hasLabel(el) || (lg && (lg.innerText || '').trim())) ? 'group' : '';
            }
            case 'DIALOG': return 'dialog';
            case 'UL': case 'OL': return 'list';
            default: break;
        }
        if (el.isContentEditable && !(el.parentElement && el.parentElement.isContentEditable)) {
            return 'textbox';
        }
        if (INCLUDE_TEXT && !inText) {
            if (tag === 'P' || tag === 'BLOCKQUOTE' || tag === 'PRE' || tag === 'FIGCAPTION' || tag === 'DT' || tag === 'DD' || tag === 'CAPTION') {
                return 'prose';
            }
            if (tag === 'TR' && !el.querySelector('table,ul,ol')) {
                return 'prose';
            }
            if ((tag === 'LI' || tag === 'DIV' || tag === 'SPAN') && !el.closest('nav,h1,h2,h3,h4,h5,h6,[role=heading],[role=alert],[role=status],[role=log]') && !el.querySelector(tag === 'LI' ? 'ul,ol,p,table' : 'ul,ol,p,table,div,li,pre,section,h1,h2,h3,h4,h5,h6')) {
                const full = (el.innerText || '').trim();
                const linkTxt = Array.from(el.querySelectorAll('a,button')).map(x => (x.innerText || '').trim()).join('');
                if (full && full.length > linkTxt.length + (tag === 'LI' ? 2 : /[\d:]/.test(full) ? 6 : 24)) return 'prose';
            }
        }
        return '';
    }

    function ariaName(el) {
        const doc = el.ownerDocument || D;
        const root = el.getRootNode ? el.getRootNode() : doc;
        const lb = el.getAttribute('aria-labelledby');
        if (lb) {
            const t = lb.split(/\s+/).map(id => {
                const x = (root.getElementById && root.getElementById(id)) || doc.getElementById(id);
                return x ? (x.innerText || x.textContent || '') : '';
            }).join(' ');
            if (t.trim()) return clip(t, 100);
        }
        const al = el.getAttribute('aria-label');
        return al && al.trim() ? clip(al, 100) : '';
    }

    function hrefFallback(el) {
        const fig = el.closest('figure');
        const cap = fig && fig.querySelector('figcaption');
        if (cap) {
            const ct = (cap.innerText || cap.textContent || '').trim();
            if (ct) return clip(ct, 80);
        }
        try {
            const u = new URL(el.href, location.href);
            const segs = u.pathname.split('/').filter(Boolean);
            const last = segs.length ? decodeURIComponent(segs[segs.length - 1]).replace(/_/g, ' ') : '';
            if (last && last !== 'Main Page') return clip(last, 60);
            if (u.hostname) return clip(u.hostname.replace(/^www\./, ''), 60);
        } catch (e) {}
        return '';
    }

    function nameOf(el, role, useText) {
        const a = ariaName(el);
        if (a) return a;
        const tag = el.tagName;
        if (tag === 'FIELDSET') {
            const lg = el.querySelector(':scope > legend');
            if (lg && (lg.innerText || lg.textContent || '').trim()) return clip(lg.innerText || lg.textContent, 100);
        }
        if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || el.isContentEditable) {
            const type = (el.getAttribute('type') || '').toLowerCase();
            if (tag === 'INPUT' && ['button', 'submit', 'reset'].includes(type) && el.value) return clip(el.value, 100);
            if (el.labels && el.labels.length) {
                const l = clip(el.labels[0].innerText || el.labels[0].textContent, 100);
                if (l) return l;
            }
            const ph = el.getAttribute('placeholder') || el.getAttribute('data-placeholder');
            if (ph && ph.trim()) return clip(ph, 100);
            const t = el.getAttribute('title');
            if (t && t.trim()) return clip(t, 100);
            return el.getAttribute('name') || (el.id ? '#' + el.id : '');
        }
        if (!useText) return '';
        if (role === 'prose') {
            if (tag === 'TR' && el.cells) {
                const rowTxt = Array.from(el.cells).map(c => clip(c.innerText || c.textContent, Infinity)).filter(Boolean).join(' · ');
                return clip(rowTxt, Infinity);
            }
            return clip(el.innerText || el.textContent, Infinity);
        }
        const inner = clip(el.innerText || el.textContent, 100);
        if (inner) return inner;
        for (const im of el.querySelectorAll('img[alt]')) {
            const alt = (im.getAttribute('alt') || '').trim();
            if (alt) return clip(alt, 100);
        }
        for (const ca of el.querySelectorAll('[aria-label]')) {
            const v = (ca.getAttribute('aria-label') || '').trim();
            if (v) return clip(v, 100);
        }
        for (const st of el.querySelectorAll('svg title')) {
            const v = (st.textContent || '').trim();
            if (v) return clip(v, 100);
        }
        const title = el.getAttribute('title');
        if (title && title.trim()) return clip(title, 100);
        if (tag === 'A' && el.hasAttribute('href')) {
            const fb = hrefFallback(el);
            if (fb) return fb;
        }
        return el.id ? '#' + el.id : '';
    }

    function visible(el, st) {
        if (el.checkVisibility) {
            try { return el.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true }); } catch (e) {}
        }
        return st.display !== 'none' && st.visibility !== 'hidden' && st.opacity !== '0';
    }

    function effectiveRect(el, st, role) {
        let rect = el.getBoundingClientRect();
        if (rect.width > 0 && rect.height > 0 && visible(el, st)) return rect;
        if (st.opacity === '0' && (el.tagName === 'INPUT' || role === 'button' || role === 'checkbox' || role === 'radio' || role === 'switch')) {
            const cssVis = el.checkVisibility ? el.checkVisibility({ checkOpacity: false, checkVisibilityCSS: true }) : (st.display !== 'none' && st.visibility !== 'hidden');
            if (cssVis && el.labels && el.labels.length) {
                for (const lbl of el.labels) {
                    const lr = lbl.getBoundingClientRect();
                    if (lr.width > 0 && lr.height > 0 && visible(lbl, W.getComputedStyle(lbl))) {
                        return (rect.width > 4 && rect.height > 4) ? rect : lr;
                    }
                }
            }
        }
        return null;
    }

    // Which control reveals this element? details>summary, aria-controls, or a menu labelled by a button.
    const CTL_BY_ROOT = new WeakMap();
    function ctlFor(root) {
        let m = CTL_BY_ROOT.get(root);
        if (!m) {
            m = new Map();
            if (root.querySelectorAll) {
                for (const c of root.querySelectorAll('[aria-controls]')) {
                    for (const id of (c.getAttribute('aria-controls') || '').split(/\s+/)) {
                        if (id && !m.has(id)) m.set(id, c);
                    }
                }
            }
            CTL_BY_ROOT.set(root, m);
        }
        return m;
    }
    function openerElOf(el) {
        const doc = el.ownerDocument || D;
        const root = el.getRootNode ? el.getRootNode() : doc;
        const ctl = ctlFor(root);
        for (let n = el, i = 0; n && i < 12; n = n.parentElement, i++) {
            if (n.tagName === 'DETAILS' && !(el.tagName === 'SUMMARY' && el.parentElement === n)) {
                const sm = n.querySelector(':scope > summary');
                if (sm && sm !== el) return sm;
            }
            if (n.id && ctl.has(n.id)) {
                const c = ctl.get(n.id);
                if (c !== el) return c;
            }
            const lb = n !== el && n.getAttribute ? n.getAttribute('aria-labelledby') : null;
            if (lb && /^(menu|listbox|tree|dialog)$/.test(n.getAttribute('role') || '')) {
                const id = lb.split(/\s+/)[0];
                const c = (root.getElementById && root.getElementById(id)) || doc.getElementById(id);
                if (c && c !== el && (c.hasAttribute('aria-haspopup') || c.hasAttribute('aria-expanded'))) return c;
            }
        }
        return null;
    }

    function walk(el, parentIdx, inInter, inText, parentPtr, depth, ox, oy, cx0, cy0, cx1, cy1) {
        if (rows.length >= MAXN) { trunc = true; return; }
        if (depth > 400 || el.nodeType !== 1 || SKIP.has(el.tagName.toUpperCase())) return;
        if (el.getAttribute('aria-hidden') === 'true') return;
        const doc = el.ownerDocument || D;
        const st = (doc.defaultView || W).getComputedStyle(el);
        if (st.display === 'none') return;
        const tag = el.tagName;
        const ptr = st.cursor === 'pointer';
        let myIdx = parentIdx, nowInter = inInter, nowText = inText;

        if (!inInter) {
            let role = roleOf(el, inText);
            if (!role && tag !== 'BODY' && tag !== 'HTML' && tag !== 'IFRAME' &&
                !(tag === 'LABEL' && el.control) &&
                (el.hasAttribute('onclick') || el.tabIndex >= 0 || (ptr && !parentPtr)) &&
                !el.querySelector(INTER_SEL)) {
                role = 'clickable';
            }
            if (role) {
                const rect = effectiveRect(el, st, role);
                if (rect) {
                    const isInter = INTER.has(role);
                    const useText = isInter || role === 'heading' || role === 'alert' || role === 'status' || role === 'log' || role === 'prose';
                    const name = nameOf(el, role, useText);
                    const keep = !(role === 'clickable' && (!name || name.length > 80)) &&
                                 !((role === 'heading' || role === 'prose') && !name) &&
                                 !((role === 'alert' || role === 'status' || role === 'log') && !name && !el.querySelector(INTER_SEL));
                    if (keep) {
                        let ref = el.__amiceRef;
                        if (!ref) {
                            ref = A.next++;
                            try { el.__amiceRef = ref; el.setAttribute('data-amice-ref', String(ref)); } catch (e) {}
                        }
                        const flags = [];
                        if (el.disabled === true || el.getAttribute('aria-disabled') === 'true') flags.push('disabled');
                        if (el.readOnly === true || el.getAttribute('aria-readonly') === 'true') flags.push('readonly');
                        const ac = el.getAttribute('aria-checked');
                        if (ac === 'mixed') flags.push('mixed');
                        else if ((el.checked === true && !(tag === 'INPUT' && el.type === 'checkbox' && role === 'button')) || ac === 'true') flags.push('checked');
                        const ex = el.getAttribute('aria-expanded');
                        if (ex === 'true') flags.push('expanded');
                        else if (ex === 'false') flags.push('collapsed');
                        else if (tag === 'SUMMARY' && el.parentElement && el.parentElement.tagName === 'DETAILS') {
                            flags.push(el.parentElement.open ? 'expanded' : 'collapsed');
                        } else if (tag === 'INPUT' && el.type === 'checkbox' && role === 'button') {
                            flags.push(el.checked ? 'expanded' : 'collapsed');
                        }
                        if (el.getAttribute('aria-selected') === 'true' || (tag === 'OPTION' && el.selected)) flags.push('selected');
                        if (el.getAttribute('aria-pressed') === 'true') flags.push('pressed');
                        const cur = el.getAttribute('aria-current');
                        if (cur && cur !== 'false' && role === 'link') flags.push('current');
                        if (el.required === true || el.getAttribute('aria-required') === 'true') flags.push('required');
                        if (el.getAttribute('aria-invalid') === 'true') flags.push('invalid');
                        const root = el.getRootNode ? el.getRootNode() : doc;
                        if ((root.activeElement || doc.activeElement) === el) flags.push('focused');
                        const ax = rect.left + ox, ay = rect.top + oy, ar = rect.right + ox, ab = rect.bottom + oy;
                        if (INTER.has(role) && rect.width > 4 && rect.height > 4 &&
                            ab > cy0 && ay < cy1 && ar > cx0 && ax < cx1) {
                            const px = Math.min(Math.max(ax + rect.width / 2, cx0), cx1 - 1);
                            const py = Math.min(Math.max(ay + rect.height / 2, cy0), cy1 - 1);
                            if (_coveredBy(el, _hitAt(D, px, py))) flags.push('covered');
                        }
                        let value = '';
                        if (FIELD.has(role)) {
                            if (tag === 'SELECT') value = clip(el.selectedIndex >= 0 && el.options[el.selectedIndex] ? el.options[el.selectedIndex].text : '', 40);
                            else if (el.type === 'password') value = el.value ? '\u2022\u2022\u2022\u2022' : '';
                            else if (el.isContentEditable) value = clip(el.innerText || el.textContent, 40);
                            else value = clip(el.value != null ? String(el.value) : (el.getAttribute('aria-valuenow') || ''), 40);
                        }
                        const level = role === 'heading'
                            ? (tag.length === 2 && tag[0] === 'H' ? Number(tag[1]) : (Number(el.getAttribute('aria-level')) || 2))
                            : 0;
                        const vis = ab <= cy0 ? 1
                            : (ay >= cy1 || ar <= cx0 || ax >= cx1) ? 2 : 0;
                        let col = '';
                        if (INCLUDE_COLORS && role !== 'prose') {
                            const c = _extractCssColors(el, st);
                            col = c.background + (c.foreground ? '/' + c.foreground : '') + (c.border ? ' b:' + c.border : '');
                        }
                        rows.push(INCLUDE_COLORS
                            ? [ref, parentIdx, role, name, flags.join(' '), level,
                                Math.round(ax), Math.round(ay), Math.round(rect.width), Math.round(rect.height),
                                vis, value, col]
                            : [ref, parentIdx, role, name, flags.join(' '), level,
                                Math.round(ax), Math.round(ay), Math.round(rect.width), Math.round(rect.height),
                                vis, value]);
                        { const opEl = openerElOf(el); if (opEl) openers.push([ref, opEl]); }
                        myIdx = rows.length - 1;
                        nowInter = isInter;
                        if (role === 'prose') nowText = true;
                    }
                }
            }
        }
        if (nowInter && myIdx !== parentIdx) return;   // do not descend into an emitted action
        if (el.shadowRoot) {
            for (const c of el.shadowRoot.children) walk(c, myIdx, nowInter, nowText, ptr, depth + 1, ox, oy, cx0, cy0, cx1, cy1);
        }
        for (const c of el.children) walk(c, myIdx, nowInter, nowText, ptr, depth + 1, ox, oy, cx0, cy0, cx1, cy1);
        if (tag === 'IFRAME') {
            try {
                const idoc = el.contentDocument;
                const iroot = idoc && (idoc.body || idoc.documentElement);
                if (iroot) {
                    const ir = el.getBoundingClientRect();
                    const ix = ox + ir.left + (parseFloat(st.borderLeftWidth) || 0) + (parseFloat(st.paddingLeft) || 0);
                    const iy = oy + ir.top + (parseFloat(st.borderTopWidth) || 0) + (parseFloat(st.paddingTop) || 0);
                    const iw = idoc.defaultView ? idoc.defaultView.innerWidth : el.clientWidth;
                    const ih = idoc.defaultView ? idoc.defaultView.innerHeight : el.clientHeight;
                    walk(iroot, myIdx, nowInter, nowText, ptr, depth + 1, ix, iy,
                         Math.max(cx0, ix), Math.max(cy0, iy), Math.min(cx1, ix + iw), Math.min(cy1, iy + ih));
                } else if (el.src && el.clientWidth > 50) trunc = true;
            } catch (e) { trunc = true; }
        }
    }

    walk(D.body || D.documentElement, -1, false, false, false, 0, 0, 0, 0, 0, vw, vh);

    let modal = null;
    const m = D.querySelector('dialog[open], [aria-modal="true"]');
    if (m && m.__amiceRef) modal = m.__amiceRef;

    const out = {
        doc: A.doc, url: location.href, title: D.title || '', w: vw, h: vh,
        sy: Math.round(W.scrollY || 0), sh: Math.round(D.documentElement.scrollHeight || 0),
        modal: modal, trunc: trunc, op: openers.map(([r, o]) => [r, o.__amiceRef || 0]).filter(([, o]) => o), n: rows
    };
    if (INCLUDE_COLORS) out.layout = _extractLayoutColors();
    return out;
    /*__HIT_HELPERS__*/
    /*__COLOR_HELPERS__*/
})()
"##;

/// Finds the element for a snapshot ref (`__REF__`), scrolls it into view if needed and
/// returns `[x, y, coveredBy]` in CSS px, or null if it is gone.
const RESOLVE_REF_JS: &str = r##"
(() => {
    function frameOffset(f) {
        const r = f.getBoundingClientRect();
        const st = (f.ownerDocument.defaultView || window).getComputedStyle(f);
        return [
            r.left + (parseFloat(st.borderLeftWidth) || 0) + (parseFloat(st.paddingLeft) || 0),
            r.top + (parseFloat(st.borderTopWidth) || 0) + (parseFloat(st.paddingTop) || 0)
        ];
    }
    function findRef(root, sel) {
        const hit = root.querySelector(sel);
        if (hit) return { el: hit, frames: [] };
        for (const n of root.querySelectorAll('*')) {
            if (n.shadowRoot) { const r = findRef(n.shadowRoot, sel); if (r) return r; }
            if (n.tagName === 'IFRAME') {
                try {
                    if (n.contentDocument) {
                        const r = findRef(n.contentDocument, sel);
                        if (r) { r.frames.push(n); return r; }
                    }
                } catch (e) {}
            }
        }
        return null;
    }
    const found = findRef(document, '[data-amice-ref="__REF__"]');
    if (!found) return null;
    let el = found.el;
    const frames = found.frames.reverse();
    let b = el.getBoundingClientRect();
    if ((b.width <= 4 || b.height <= 4) && el.labels && el.labels.length > 0) {
        const lbl = Array.from(el.labels).find(l => {
            const lb = l.getBoundingClientRect();
            return lb.width > 0 && lb.height > 0;
        });
        if (lbl) { el = lbl; b = el.getBoundingClientRect(); }
    }
    if (b.width <= 0 || b.height <= 0) return 'hidden';
    // closed <details>, content-visibility:hidden, visibility:hidden: a box exists but nothing is rendered
    if (el.checkVisibility && !el.checkVisibility({checkVisibilityCSS: true})) return 'hidden';
    for (const f of frames) {
        if (f.checkVisibility && !f.checkVisibility({checkVisibilityCSS: true})) return 'hidden';
        const fr = f.getBoundingClientRect();
        const fw = f.ownerDocument.defaultView || window;
        if (fr.top < 0 || fr.bottom > fw.innerHeight || fr.left < 0 || fr.right > fw.innerWidth) {
            f.scrollIntoView({behavior: 'instant', block: 'center', inline: 'center'});
        }
    }
    const ewin = el.ownerDocument.defaultView || window;
    if (b.top < 0 || b.bottom > ewin.innerHeight || b.left < 0 || b.right > ewin.innerWidth) {
        el.scrollIntoView({behavior: 'instant', block: 'center', inline: 'center'});
        b = el.getBoundingClientRect();
    }
    if (b.width <= 0 || b.height <= 0) return 'hidden';
    let ox = 0, oy = 0;
    for (const f of frames) { const d = frameOffset(f); ox += d[0]; oy += d[1]; }
    const vh = window.innerHeight, vw = window.innerWidth;
    const cx = Math.round(b.left + ox + b.width / 2), cy = Math.round(b.top + oy + b.height / 2);
    let by = '';
    const t = (cx >= 0 && cy >= 0 && cx < vw && cy < vh) ? _hitAt(document, cx, cy) : null;
    if (_coveredBy(el, t)) {
        const nm = String((t.getAttribute && t.getAttribute('aria-label')) || t.innerText || t.className || '')
            .replace(/\s+/g, ' ').trim().slice(0, 40).split('"').join('');
        by = (t.tagName ? t.tagName.toLowerCase() : 'element') + (nm ? ' ' + nm : '');
    }
    let exp = el.getAttribute('aria-expanded');
    if (exp === null && el.tagName === 'SUMMARY' && el.parentElement && el.parentElement.tagName === 'DETAILS') {
        exp = el.parentElement.open ? 'true' : 'false';
    } else if (exp === null && el.tagName === 'INPUT' && el.type === 'checkbox' && el.getAttribute('role') === 'button') {
        exp = el.checked ? 'true' : 'false';
    }
    return [cx, cy, by, exp === 'true' ? '1' : exp === 'false' ? '0' : ''];
    /*__HIT_HELPERS__*/
})()
"##;

/// Result of looking a snapshot ref up in the live page.
pub enum RefLookup {
    /// No element carries this ref any more.
    Gone,
    /// The element exists but has no box (closed menu, collapsed section).
    Hidden,
    At { point: [i32; 2], by: String, expanded: Option<bool> },
}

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

        if header_end.is_none()
            && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let headers_str = String::from_utf8_lossy(&raw[..pos]);
                for line in headers_str.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                            && let Ok(len) = v.trim().parse::<usize>() {
                                content_length = Some(len);
                            }
                }
            }

        if let (Some(hend), Some(clen)) = (header_end, content_length)
            && raw.len() >= hend + clen {
                raw.truncate(hend + clen);
                break;
            }
    }

    let split_pos = header_end.ok_or_else(|| "Malformed CDP HTTP response".to_string())?;
    let body = &raw[split_pos..];
    Ok(String::from_utf8_lossy(body).to_string())
}

impl CdpClient {
    pub fn discover_port() -> u16 {
        let st = display_status();
        if st.get("running").and_then(Value::as_bool) == Some(true)
            && let Some(metas) = st.get("meta").and_then(Value::as_array) {
                for m in metas.iter().rev() {
                    if let Some(p) = m.get("debug_port").and_then(Value::as_u64) {
                        return p as u16;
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
        if let Some(aid) = &self.active_target_id
            && let Some(found) = pages
                .iter()
                .find(|p| p.get("id").and_then(Value::as_str) == Some(aid.as_str()))
            {
                return Ok(Some((*found).clone()));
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

    /// The whole page as compact rows (see `SNAPSHOT_JS`).
    pub async fn snapshot(
        &self,
        include_text: bool,
        include_colors: bool,
        ref_base: u32,
    ) -> Result<Value, String> {
        let mut script = SNAPSHOT_JS
            .replacen("/*__REF_BASE__*/1", &ref_base.max(1).to_string(), 1)
            .replacen("/*__HIT_HELPERS__*/", HIT_HELPERS_JS, 1);
        if include_text {
            script = script.replacen("/*__INCLUDE_TEXT__*/false", "true", 1);
        }
        if include_colors {
            script = script
                .replacen("/*__INCLUDE_COLORS__*/false", "true", 1)
                .replacen("/*__COLOR_HELPERS__*/", CSS_COLOR_HELPERS_JS, 1);
        }
        let v = self.evaluate(&script, None).await?;
        if v.is_object() {
            Ok(v)
        } else {
            Err("page snapshot returned no data".to_string())
        }
    }

    /// Wait briefly for a navigated document to leave `loading` state.
    pub async fn wait_ready(&self, max_ms: u64) {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(max_ms);
        while tokio::time::Instant::now() < deadline {
            if let Ok(v) = self
                .evaluate("document.readyState !== 'loading' && Boolean(document.body)", None)
                .await
                && v.as_bool() == Some(true) {
                    return;
                }
            tokio::time::sleep(Duration::from_millis(90)).await;
        }
    }

    /// Look up the element for a snapshot ref: where it is (scrolled into view if needed), what
    /// covers it, whether it is expanded, or whether it is hidden / gone.
    pub async fn scroll_ref_into_view(&self, r: u32) -> RefLookup {
        let script = RESOLVE_REF_JS
            .replacen("/*__HIT_HELPERS__*/", HIT_HELPERS_JS, 1)
            .replace("__REF__", &r.to_string());
        let Ok(val) = self.evaluate(&script, None).await else {
            return RefLookup::Gone;
        };
        if val.as_str() == Some("hidden") {
            return RefLookup::Hidden;
        }
        let Some(arr) = val.as_array().filter(|a| a.len() >= 3) else {
            return RefLookup::Gone;
        };
        let (Some(x), Some(y)) = (arr[0].as_i64(), arr[1].as_i64()) else {
            return RefLookup::Gone;
        };
        RefLookup::At {
            point: [x as i32, y as i32],
            by: arr[2].as_str().unwrap_or("").to_string(),
            expanded: match arr.get(3).and_then(Value::as_str) {
                Some("1") => Some(true),
                Some("0") => Some(false),
                _ => None,
            },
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
            EXTRACT_ELEMENTS_JS
                .replacen("/*__INCLUDE_COLORS__*/false", "true", 1)
                .replacen("/*__COLOR_HELPERS__*/", CSS_COLOR_HELPERS_JS, 1)
        } else {
            EXTRACT_ELEMENTS_JS.to_string()
        };
        let val = self.evaluate(&script, None).await?;
        Ok(val.as_array().cloned().unwrap_or_default())
    }

    pub async fn dump_ui_with_colors(&self, include_colors: bool) -> Result<(Vec<Value>, Value), String> {
        let mut script = EXTRACT_ELEMENTS_JS
            .replacen("/*__WITH_LAYOUT__*/false", "true", 1)
            .replacen("/*__COLOR_HELPERS__*/", CSS_COLOR_HELPERS_JS, 1);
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

            if let Some(rl) = &r_lower
                && !el_role.contains(rl.as_str()) && el_tag != *rl {
                    continue;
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

            if let Some(bbox) = el.get("bbox").and_then(Value::as_array)
                && bbox.len() == 4 {
                    let w = bbox[2].as_i64().unwrap_or(0);
                    let h = bbox[3].as_i64().unwrap_or(0);
                    let area = w * h;
                    if area > 0 && area < 40_000 {
                        score += 10;
                    } else if area > 200_000 {
                        score -= 20;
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
