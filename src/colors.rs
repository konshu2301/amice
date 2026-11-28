use std::collections::HashMap;

use serde_json::{Value, json};

pub type Rgb = [u8; 3];

#[derive(Clone, Debug)]
pub struct RgbFrame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

pub fn rgb_to_hex(rgb: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

fn is_dark_rgb(rgb: Rgb) -> bool {
    (0.2126 * rgb[0] as f64 + 0.7152 * rgb[1] as f64 + 0.0722 * rgb[2] as f64) < 128.0
}

fn color_dist_sq(a: Rgb, b: Rgb) -> i64 {
    let dr = a[0] as i64 - b[0] as i64;
    let dg = a[1] as i64 - b[1] as i64;
    let db = a[2] as i64 - b[2] as i64;
    dr * dr + dg * dg + db * db
}

fn hsv_saturation(rgb: Rgb) -> f64 {
    let hi = *rgb.iter().max().unwrap_or(&0);
    if hi == 0 {
        return 0.0;
    }
    let lo = *rgb.iter().min().unwrap_or(&0);
    (hi - lo) as f64 / hi as f64
}

type ColorBucket = (u64, u64, u64, usize);

fn cluster_pixels(pixels: &[Rgb], step: u8, merge_dist: i64, max_colors: usize) -> Vec<(Rgb, usize)> {
    if pixels.is_empty() {
        return Vec::new();
    }
    let s = step.max(1);
    let mut buckets: HashMap<(u8, u8, u8), ColorBucket> = HashMap::new();
    for &[r, g, b] in pixels {
        let key = (r / s, g / s, b / s);
        let entry = buckets.entry(key).or_insert((0, 0, 0, 0));
        entry.0 += r as u64;
        entry.1 += g as u64;
        entry.2 += b as u64;
        entry.3 += 1;
    }

    let mut raw: Vec<(Rgb, usize)> = buckets
        .into_values()
        .map(|(sr, sg, sb, c)| {
            (
                [
                    ((sr + (c as u64 / 2)) / c as u64).min(255) as u8,
                    ((sg + (c as u64 / 2)) / c as u64).min(255) as u8,
                    ((sb + (c as u64 / 2)) / c as u64).min(255) as u8,
                ],
                c,
            )
        })
        .collect();
    raw.sort_by_key(|&(_, count)| std::cmp::Reverse(count));

    let threshold_sq = merge_dist * merge_dist;
    let mut merged: Vec<(Rgb, usize)> = Vec::new();
    for (rgb, count) in raw {
        if let Some(pos) = merged
            .iter()
            .position(|(m_rgb, _)| color_dist_sq(rgb, *m_rgb) <= threshold_sq)
        {
            merged[pos].1 += count;
        } else {
            merged.push((rgb, count));
        }
    }
    merged.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
    merged.truncate(max_colors);
    merged
}

fn clamp_bbox(bbox: &[i32], width: i32, height: i32) -> Option<(usize, usize, usize, usize)> {
    if bbox.len() != 4 {
        return None;
    }
    let (bx, by, bw, bh) = (bbox[0], bbox[1], bbox[2], bbox[3]);
    if bw <= 0 || bh <= 0 {
        return None;
    }
    let x0 = bx.max(0) as usize;
    let y0 = by.max(0) as usize;
    let x1 = (bx + bw).min(width).max(0) as usize;
    let y1 = (by + bh).min(height).max(0) as usize;
    if x1.saturating_sub(x0) < 4 || y1.saturating_sub(y0) < 4 {
        return None;
    }
    Some((x0, y0, x1, y1))
}

#[inline]
fn get_rgb(frame: &RgbFrame, x: usize, y: usize) -> Rgb {
    let idx = (y * frame.width as usize + x) * 3;
    [frame.data[idx], frame.data[idx + 1], frame.data[idx + 2]]
}

pub fn extract_layout_colors(frame: &RgbFrame, bbox: Option<&[i32]>, max_palette: usize) -> Value {
    let (x0, y0, x1, y1) = bbox
        .and_then(|b| clamp_bbox(b, frame.width as i32, frame.height as i32))
        .unwrap_or((0, 0, frame.width as usize, frame.height as usize));

    let cw = x1 - x0;
    let ch = y1 - y0;
    if cw == 0 || ch == 0 {
        return json!({});
    }
    let step_x = (cw / 160).max(1);
    let step_y = (ch / 160).max(1);
    let mut samples = Vec::with_capacity((cw / step_x) * (ch / step_y));
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            samples.push(get_rgb(frame, x, y));
            x += step_x;
        }
        y += step_y;
    }

    let total = samples.len();
    if total == 0 {
        return json!({});
    }
    let clusters = cluster_pixels(&samples, 8, 26, max_palette.max(12));
    let Some(&(bg_rgb, _)) = clusters.first() else {
        return json!({});
    };

    let theme = if is_dark_rgb(bg_rgb) { "dark" } else { "light" };

    let mut surface_hex: Option<String> = None;
    for &(rgb, count) in clusters.iter().skip(1) {
        if (count as f64 / total as f64) < 0.01 {
            continue;
        }
        if color_dist_sq(rgb, bg_rgb) >= 20 * 20 && hsv_saturation(rgb) < 0.40 {
            surface_hex = Some(rgb_to_hex(rgb));
            break;
        }
    }
    if surface_hex.is_none() && clusters.len() > 1 && (clusters[1].1 as f64 / total as f64) >= 0.03 {
        surface_hex = Some(rgb_to_hex(clusters[1].0));
    }

    let mut accent_hex: Option<String> = None;
    let mut best_accent_score = 0.0_f64;
    let min_accent_count = ((total as f64) * 0.002).floor() as usize;
    let min_accent_count = min_accent_count.max(3);
    for &(rgb, count) in &clusters {
        if count < min_accent_count {
            continue;
        }
        let hi = *rgb.iter().max().unwrap_or(&0);
        let lo = *rgb.iter().min().unwrap_or(&0);
        let chroma = hi - lo;
        let sat = hsv_saturation(rgb);
        if chroma >= 35 && sat >= 0.25 {
            let score = (count as f64 / total as f64) * (0.4 + sat);
            if score > best_accent_score {
                best_accent_score = score;
                accent_hex = Some(rgb_to_hex(rgb));
            }
        }
    }

    let palette: Vec<Value> = clusters
        .iter()
        .take(max_palette)
        .map(|&(rgb, count)| {
            let ratio = ((count as f64 / total as f64) * 1000.0).round() / 1000.0;
            json!({
                "hex": rgb_to_hex(rgb),
                "ratio": ratio,
            })
        })
        .collect();

    let mut obj = serde_json::Map::new();
    obj.insert("theme".to_string(), json!(theme));
    obj.insert("background".to_string(), json!(rgb_to_hex(bg_rgb)));
    obj.insert("palette".to_string(), json!(palette));
    obj.insert("source".to_string(), json!("pixel"));
    if let Some(s) = surface_hex {
        obj.insert("surface".to_string(), json!(s));
    }
    if let Some(a) = accent_hex {
        obj.insert("accent".to_string(), json!(a));
    }
    Value::Object(obj)
}

pub fn sample_element_color(frame: &RgbFrame, bbox: &[i32]) -> Option<Value> {
    let (x0, y0, x1, y1) = clamp_bbox(bbox, frame.width as i32, frame.height as i32)?;
    let full_w = x1 - x0;
    let full_h = y1 - y0;

    let step_x = (full_w / 120).max(1);
    let step_y = (full_h / 120).max(1);
    let cw = full_w.div_ceil(step_x);
    let ch = full_h.div_ceil(step_y);

    let mut sampled: Vec<Rgb> = Vec::with_capacity(cw * ch);
    for dy in 0..ch {
        let sy = (y0 + dy * step_y).min(y1 - 1);
        for dx in 0..cw {
            let sx = (x0 + dx * step_x).min(x1 - 1);
            sampled.push(get_rgb(frame, sx, sy));
        }
    }
    if sampled.is_empty() {
        return None;
    }

    let mx = if cw >= 8 { (cw / 8).clamp(1, 3) } else { 0 };
    let my = if ch >= 8 { (ch / 8).clamp(1, 3) } else { 0 };
    let corner = if cw >= 16 && ch >= 16 {
        (cw / 6).min(ch / 6).min(6)
    } else {
        0
    };

    let mut interior = Vec::with_capacity(sampled.len());
    for dy in my..ch.saturating_sub(my) {
        let row_off = dy * cw;
        for dx in mx..cw.saturating_sub(mx) {
            if corner > 0 {
                let near_x = dx < corner || dx >= cw - corner;
                let near_y = dy < corner || dy >= ch - corner;
                if near_x && near_y {
                    continue;
                }
            }
            interior.push(sampled[row_off + dx]);
        }
    }
    if interior.is_empty() {
        interior = sampled.clone();
    }

    let bg_clusters = cluster_pixels(&interior, 8, 24, 6);
    let &(bg_rgb, _) = bg_clusters.first()?;

    let mut out = serde_json::Map::new();
    out.insert("background".to_string(), json!(rgb_to_hex(bg_rgb)));
    out.insert(
        "theme".to_string(),
        json!(if is_dark_rgb(bg_rgb) { "dark" } else { "light" }),
    );
    out.insert("source".to_string(), json!("pixel"));

    let fx0 = if cw >= 16 { mx.max(cw / 5) } else { mx };
    let fx1 = if cw >= 16 { cw.saturating_sub(mx).min(cw - cw / 5) } else { cw.saturating_sub(mx) };
    let fy0 = if ch >= 16 { my.max(ch / 5) } else { my };
    let fy1 = if ch >= 16 { ch.saturating_sub(my).min(ch - ch / 5) } else { ch.saturating_sub(my) };

    let mut center_pixels = Vec::new();
    for dy in fy0..fy1 {
        let row_off = dy * cw;
        for dx in fx0..fx1 {
            center_pixels.push(sampled[row_off + dx]);
        }
    }
    if center_pixels.is_empty() {
        center_pixels = interior.clone();
    }

    let contrast_sq = 32 * 32;
    let fg_pixels: Vec<Rgb> = center_pixels
        .iter()
        .copied()
        .filter(|&px| color_dist_sq(px, bg_rgb) >= contrast_sq)
        .collect();
    let min_fg = ((center_pixels.len() as f64) * 0.005).floor() as usize;
    if fg_pixels.len() >= min_fg.max(2) {
        let fg_clusters = cluster_pixels(&fg_pixels, 8, 28, 3);
        if let Some(&(fg_rgb, _)) = fg_clusters.first() {
            out.insert("foreground".to_string(), json!(rgb_to_hex(fg_rgb)));
        }
    }

    let edge_coords = [
        (cw / 2, 0),
        (cw / 2, ch - 1),
        (0, ch / 2),
        (cw - 1, ch / 2),
    ];
    let edge_pixels: Vec<Rgb> = edge_coords
        .into_iter()
        .map(|(ex, ey)| sampled[ey * cw + ex])
        .collect();
    let border_clusters = cluster_pixels(&edge_pixels, 8, 20, 2);
    if let Some(&(br_rgb, _)) = border_clusters.first() {
        if color_dist_sq(br_rgb, bg_rgb) >= 22 * 22 {
            out.insert("border".to_string(), json!(rgb_to_hex(br_rgb)));
        }
    }

    Some(Value::Object(out))
}

pub fn annotate_elements_and_layout(
    elements: &mut [Value],
    window_bbox: Option<&[i32]>,
    wayland_socket: Option<&str>,
    cdp_layout: Option<&Value>,
) -> Value {
    let frame = crate::client::capture_screen_rgb(wayland_socket).ok();
    let mut layout = match frame.as_ref() {
        Some(f) => extract_layout_colors(f, window_bbox, 6),
        None => json!({}),
    };

    if let Some(Value::Object(cdp_map)) = cdp_layout {
        let mut merged = layout.as_object().cloned().unwrap_or_default();
        if let Some(css_bg) = cdp_map.get("background").and_then(Value::as_str) {
            if let Some(px_bg) = merged.get("background").and_then(Value::as_str) {
                if px_bg != css_bg {
                    merged.insert("rendered_background".to_string(), json!(px_bg));
                }
            }
            merged.insert("background".to_string(), json!(css_bg));
            merged.insert("css_background".to_string(), json!(css_bg));
        }
        if let Some(css_fg) = cdp_map.get("foreground").and_then(Value::as_str) {
            merged.insert("css_foreground".to_string(), json!(css_fg));
        }
        if let Some(theme) = cdp_map.get("theme").and_then(Value::as_str) {
            merged.insert("theme".to_string(), json!(theme));
        }
        layout = Value::Object(merged);
    }

    let Some(f) = frame.as_ref() else {
        return layout;
    };

    for el in elements.iter_mut() {
        let Some(obj) = el.as_object_mut() else {
            continue;
        };
        let in_vp = obj
            .get("in_viewport")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if !in_vp {
            continue;
        }
        let existing_bg = obj
            .get("colors")
            .and_then(|c| c.get("background"))
            .and_then(Value::as_str)
            .is_some();
        if existing_bg {
            continue;
        }
        let Some(bbox_arr) = obj.get("bbox").and_then(Value::as_array) else {
            continue;
        };
        if bbox_arr.len() != 4 {
            continue;
        }
        let bbox: Vec<i32> = bbox_arr
            .iter()
            .filter_map(|v| v.as_i64().map(|n| n as i32))
            .collect();
        if bbox.len() != 4 {
            continue;
        }
        if let Some(sampled) = sample_element_color(f, &bbox) {
            if let Some(Value::Object(existing_colors)) = obj.get_mut("colors") {
                if let Some(bg) = sampled.get("background") {
                    existing_colors.insert("background".to_string(), bg.clone());
                }
                if !existing_colors.contains_key("theme") {
                    if let Some(th) = sampled.get("theme") {
                        existing_colors.insert("theme".to_string(), th.clone());
                    }
                }
                if !existing_colors.contains_key("foreground") {
                    if let Some(fg) = sampled.get("foreground") {
                        existing_colors.insert("foreground".to_string(), fg.clone());
                    }
                }
            } else {
                obj.insert("colors".to_string(), sampled);
            }
        }
    }

    layout
}
