//! Pure-Rust UI rendering (`tiny-skia` + `ttf-parser`):
//! - Wallpaper (GPU texture) + GPU solid dark scrim when App Grid is open
//! - Search bar, category pills, scrollable system app grid
//! - Floating bottom Dock (favorites/pins + active/minimized window icons + 9-dots toggle)
//! - Server-Side Window Decorations (titlebars + borders + min/max/close buttons)
//! - Native amice SVG pointer cursor and optional keystroke HUD card

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Instant, SystemTime};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::backend::renderer::element::solid::SolidColorBuffer;
use smithay::backend::renderer::element::texture::TextureBuffer;
use smithay::backend::renderer::gles::GlesTexture;
use smithay::backend::renderer::Color32F;
use smithay::utils::{Logical, Point, Rectangle, Size, Transform};
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, PixmapPaint, Rect, Stroke, Transform as SkiaTransform};
use ttf_parser::{Face, OutlineBuilder};

use crate::desk::apps::{
    decode_raster_rgba, liquid_glass_frame_path, load_pointer_svg, render_svg_at_size,
    resize_rgba_triangle, rounded_rect_path, search_apps, CATEGORIES, DesktopEntry,
    HostSync, IconCache,
};

pub const SSD_TITLEBAR_HEIGHT: i32 = 28;
pub const SSD_BORDER: i32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiHit {
    SearchBar,
    Category(usize),
    AppTile(usize),
    GridBackground,
    DockPinned(usize),
    DockWindow(u64),
    DockGridToggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitlebarHit {
    Close,
    Maximize,
    Minimize,
    Drag,
}

#[derive(Debug, Clone)]
pub struct DockWindowInfo {
    pub id: u64,
    pub app_id: String,
    pub title: String,
    pub activated: bool,
    pub minimized: bool,
}

#[derive(Debug, Clone)]
enum DockEntry {
    Pinned {
        idx: usize,
        app_id: String,
        name: String,
        icon: String,
        args: Vec<String>,
    },
    Window {
        info: DockWindowInfo,
        icon: String,
    },
    GridToggle,
}

#[derive(Debug, Clone)]
struct HitRect {
    rect: Rectangle<i32, Logical>,
    hit: UiHit,
    tooltip: Option<String>,
}

#[derive(Debug, Clone)]
struct GridTileMeta {
    app_idx: usize,
    rect: Rectangle<i32, Logical>,
    in_viewport: bool,
}

/// Structured UI node exported by `ShellUi` into `desk-<socket>.json` for agents.
#[derive(serde::Serialize)]
pub struct ShellUiElement {
    pub kind: &'static str,
    pub role: &'static str,
    pub name: String,
    #[serde(skip)]
    pub rect: Rectangle<i32, Logical>,
    pub selected: bool,
    pub focused: bool,
    pub in_viewport: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimized: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub categories: Option<String>,
    #[serde(skip)]
    pub bg: &'static str,
    #[serde(skip)]
    pub fg: &'static str,
    #[serde(skip)]
    pub border: &'static str,
}

impl ShellUiElement {
    /// A plain, on-screen dock-coloured button; callers override what differs.
    fn button(kind: &'static str, name: String, rect: Rectangle<i32, Logical>) -> Self {
        Self {
            kind,
            role: "button",
            name,
            rect,
            selected: false,
            focused: false,
            in_viewport: true,
            value: None,
            app_id: None,
            window_id: None,
            activated: None,
            minimized: None,
            categories: None,
            bg: "#06281e",
            fg: "#f4f9f1",
            border: "#9cc677",
        }
    }
}

struct CachedGlyph {
    xmin: i32,
    ymin: i32,
    w: usize,
    h: usize,
    cov: Vec<u8>,
}

struct SkiaOutline<'a> {
    pb: &'a mut PathBuilder,
    sx: f32,
    sy: f32,
    ox: f32,
    oy: f32,
}

impl OutlineBuilder for SkiaOutline<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.pb.move_to(self.ox + x * self.sx, self.oy - y * self.sy);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.pb.line_to(self.ox + x * self.sx, self.oy - y * self.sy);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.pb.quad_to(
            self.ox + x1 * self.sx,
            self.oy - y1 * self.sy,
            self.ox + x * self.sx,
            self.oy - y * self.sy,
        );
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.pb.cubic_to(
            self.ox + x1 * self.sx,
            self.oy - y1 * self.sy,
            self.ox + x2 * self.sx,
            self.oy - y2 * self.sy,
            self.ox + x * self.sx,
            self.oy - y * self.sy,
        );
    }
    fn close(&mut self) {
        self.pb.close();
    }
}

pub struct FontSet {
    regular: Face<'static>,
    bold: Face<'static>,
    advances: RefCell<HashMap<(bool, char, u16), f32>>,
    glyphs: RefCell<HashMap<(bool, char, u16), CachedGlyph>>,
}

/// Never panic on an oversized or zero-sized surface: fall back to a 1x1 blank.
pub(crate) fn pixmap_or_blank(w: u32, h: u32) -> Pixmap {
    Pixmap::new(w.max(1), h.max(1)).unwrap_or_else(|| Pixmap::new(1, 1).expect("1x1 pixmap"))
}

fn fatal_font(msg: &str) -> ! {
    eprintln!("amice: font error: {msg}");
    std::process::exit(1)
}

impl FontSet {
    pub fn load() -> Self {
        let regular_candidates = [
            "/usr/share/fonts/truetype/lato/Lato-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
        ];
        let bold_candidates = [
            "/usr/share/fonts/truetype/lato/Lato-Bold.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
            "/usr/share/fonts/truetype/ubuntu/Ubuntu-B.ttf",
        ];
        let reg_bytes: &'static [u8] = Box::leak(
            regular_candidates
                .iter()
                .find_map(|p| fs::read(p).ok())
                .unwrap_or_else(|| fatal_font("no sans-serif TrueType font found under /usr/share/fonts; install fonts-noto-core or fonts-dejavu-core"))
                .into_boxed_slice(),
        );
        let bold_bytes: &'static [u8] = bold_candidates
            .iter()
            .find_map(|p| fs::read(p).ok())
            .map(|v| -> &'static [u8] { Box::leak(v.into_boxed_slice()) })
            .unwrap_or(reg_bytes);

        Self {
            regular: Face::parse(reg_bytes, 0).unwrap_or_else(|_| fatal_font("invalid regular font")),
            bold: Face::parse(bold_bytes, 0).unwrap_or_else(|_| fatal_font("invalid bold font")),
            advances: RefCell::new(HashMap::new()),
            glyphs: RefCell::new(HashMap::new()),
        }
    }

    fn advance(&self, ch: char, size: f32, bold: bool) -> f32 {
        let sz_key = (size * 10.0).round() as u16;
        if let Some(&a) = self.advances.borrow().get(&(bold, ch, sz_key)) {
            return a;
        }
        let face = if bold { &self.bold } else { &self.regular };
        let scale = size / face.units_per_em().max(1) as f32;
        let adv = face
            .glyph_index(ch)
            .and_then(|gid| face.glyph_hor_advance(gid))
            .map(|a| a as f32 * scale)
            .unwrap_or(size * 0.5);
        self.advances.borrow_mut().insert((bold, ch, sz_key), adv);
        adv
    }

    pub fn measure_width(&self, text: &str, size: f32, bold: bool) -> f32 {
        text.chars().map(|ch| self.advance(ch, size, bold)).sum()
    }

    fn rasterize_glyph(&self, ch: char, size: f32, bold: bool) {
        let sz_key = (size * 10.0).round() as u16;
        if self.glyphs.borrow().contains_key(&(bold, ch, sz_key)) {
            return;
        }
        let face = if bold { &self.bold } else { &self.regular };
        let scale = size / face.units_per_em().max(1) as f32;
        let entry = (|| -> Option<CachedGlyph> {
            let gid = face.glyph_index(ch)?;
            let bb = face.glyph_bounding_box(gid)?;
            let x0 = (bb.x_min as f32 * scale).floor() as i32 - 1;
            let y0 = (-bb.y_max as f32 * scale).floor() as i32 - 1;
            let x1 = (bb.x_max as f32 * scale).ceil() as i32 + 1;
            let y1 = (-bb.y_min as f32 * scale).ceil() as i32 + 1;
            let w = (x1 - x0).max(1) as u32;
            let h = (y1 - y0).max(1) as u32;
            let mut pb = PathBuilder::new();
            let mut builder = SkiaOutline {
                pb: &mut pb,
                sx: scale,
                sy: scale,
                ox: -x0 as f32,
                oy: -y0 as f32,
            };
            let _ = face.outline_glyph(gid, &mut builder);
            let path = pb.finish()?;
            let mut pix = Pixmap::new(w, h)?;
            let mut paint = Paint::default();
            paint.set_color_rgba8(255, 255, 255, 255);
            paint.anti_alias = true;
            pix.fill_path(&path, &paint, FillRule::Winding, SkiaTransform::identity(), None);
            let cov = pix.data().as_chunks::<4>().0.iter().map(|p| p[3]).collect();
            Some(CachedGlyph {
                xmin: x0,
                ymin: y0,
                w: w as usize,
                h: h as usize,
                cov,
            })
        })()
        .unwrap_or(CachedGlyph {
            xmin: 0,
            ymin: 0,
            w: 0,
            h: 0,
            cov: Vec::new(),
        });
        self.glyphs.borrow_mut().insert((bold, ch, sz_key), entry);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &self,
        pixmap: &mut Pixmap,
        text: &str,
        x: f32,
        baseline_y: f32,
        size: f32,
        rgba: [u8; 4],
        bold: bool,
        max_width: Option<f32>,
    ) -> f32 {
        let rendered = if let Some(limit) = max_width {
            self.ellipsize_to_width(text, size, bold, limit)
        } else {
            text.to_string()
        };

        let pw = pixmap.width() as i32;
        let ph = pixmap.height() as i32;
        let data = pixmap.data_mut();
        let mut cursor_x = x;
        let sz_key = (size * 10.0).round() as u16;

        for ch in rendered.chars() {
            self.rasterize_glyph(ch, size, bold);
            let glyphs = self.glyphs.borrow();
            if let Some(g) = glyphs.get(&(bold, ch, sz_key))
                && !g.cov.is_empty()
            {
                let gx0 = cursor_x.round() as i32 + g.xmin;
                let gy0 = baseline_y.round() as i32 + g.ymin;
                for py in 0..g.h {
                    let dy = gy0 + py as i32;
                    if dy < 0 || dy >= ph {
                        continue;
                    }
                    for px in 0..g.w {
                        let dx = gx0 + px as i32;
                        if dx < 0 || dx >= pw {
                            continue;
                        }
                        let cov = g.cov[py * g.w + px] as u32;
                        if cov == 0 {
                            continue;
                        }
                        let src_a = (cov * rgba[3] as u32) / 255;
                        if src_a == 0 {
                            continue;
                        }
                        let inv_a = 255 - src_a;
                        let off = ((dy * pw + dx) * 4) as usize;
                        let sr = (rgba[0] as u32 * src_a) / 255;
                        let sg = (rgba[1] as u32 * src_a) / 255;
                        let sb = (rgba[2] as u32 * src_a) / 255;
                        data[off] = (sr + (data[off] as u32 * inv_a) / 255).min(255) as u8;
                        data[off + 1] = (sg + (data[off + 1] as u32 * inv_a) / 255).min(255) as u8;
                        data[off + 2] = (sb + (data[off + 2] as u32 * inv_a) / 255).min(255) as u8;
                        data[off + 3] = (src_a + (data[off + 3] as u32 * inv_a) / 255).min(255) as u8;
                    }
                }
            }
            drop(glyphs);
            cursor_x += self.advance(ch, size, bold);
        }
        cursor_x - x
    }

    fn ellipsize_to_width(&self, text: &str, size: f32, bold: bool, max_w: f32) -> String {
        if self.measure_width(text, size, bold) <= max_w {
            return text.to_string();
        }
        let face = if bold { &self.bold } else { &self.regular };
        let ell = if face.glyph_index('…').is_some() { "…" } else { "..." };
        let ell_w = self.measure_width(ell, size, bold);
        let target = (max_w - ell_w).max(0.0);
        let mut out = String::new();
        let mut cur = 0.0;
        for ch in text.chars() {
            let aw = self.advance(ch, size, bold);
            if cur + aw > target {
                break;
            }
            cur += aw;
            out.push(ch);
        }
        out.push_str(ell);
        out
    }
}

pub fn pixmap_into_memory_buffer(buf: &mut MemoryRenderBuffer, pixmap: &Pixmap) {
    let w = pixmap.width() as i32;
    let h = pixmap.height() as i32;
    let mut ctx = buf.render();
    ctx.resize((w, h));
    let _ = ctx.draw(|dst| {
        let src = pixmap.data();
        let n = src.len().min(dst.len());
        dst[..n].copy_from_slice(&src[..n]);
        Ok::<_, std::convert::Infallible>(vec![Rectangle::from_size((w, h).into())])
    });
}

fn fill_round_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, rgba: [u8; 4]) {
    let mut pb = PathBuilder::new();
    rounded_rect_path(&mut pb, x, y, w, h, r);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
        paint.anti_alias = true;
        pixmap.fill_path(&path, &paint, FillRule::Winding, SkiaTransform::identity(), None);
    }
}

fn stroke_round_rect(
    pixmap: &mut Pixmap,
    rect: [f32; 4],
    r: f32,
    width: f32,
    rgba: [u8; 4],
    dashed: bool,
) {
    let [x, y, w, h] = rect;
    let mut pb = PathBuilder::new();
    rounded_rect_path(&mut pb, x, y, w, h, r);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
        paint.anti_alias = true;
        let mut stroke = Stroke {
            width,
            ..Stroke::default()
        };
        if dashed {
            stroke.dash = tiny_skia::StrokeDash::new(vec![4.0, 3.0], 0.0);
        }
        pixmap.stroke_path(&path, &paint, &stroke, SkiaTransform::identity(), None);
    }
}

fn blit_pixmap(dst: &mut Pixmap, src: &Pixmap, x: i32, y: i32, opacity: f32) {
    let paint = PixmapPaint {
        opacity,
        ..PixmapPaint::default()
    };
    dst.draw_pixmap(
        x,
        y,
        src.as_ref(),
        &paint,
        SkiaTransform::identity(),
        None,
    );
}

/// Wallpaper aspect-fill & liquid-glass frame overlay renderer backed by GPU textures.
pub struct WallpaperRenderer {
    src_path: Option<PathBuf>,
    src_mtime: Option<SystemTime>,
    last_size: (i32, i32),
    pub pending_upload: Option<(i32, i32, Vec<u8>)>,
    pub texture: Option<TextureBuffer<GlesTexture>>,
    pub fallback_buf: SolidColorBuffer,
    frame_path: Option<PathBuf>,
    frame_mtime: Option<SystemTime>,
    frame_last_size: (i32, i32),
    pub frame_pending: Option<(i32, i32, Vec<u8>)>,
    pub frame_texture: Option<TextureBuffer<GlesTexture>>,
}

impl WallpaperRenderer {
    pub fn new() -> Self {
        Self {
            src_path: None,
            src_mtime: None,
            last_size: (0, 0),
            pending_upload: None,
            texture: None,
            fallback_buf: SolidColorBuffer::new(
                (1280, 720),
                Color32F::new(6.0 / 255.0, 52.0 / 255.0, 40.0 / 255.0, 1.0),
            ),
            frame_path: None,
            frame_mtime: None,
            frame_last_size: (0, 0),
            frame_pending: None,
            frame_texture: None,
        }
    }

    pub fn ensure(&mut self, path: Option<&PathBuf>, size: Size<i32, Logical>, _scrim: bool, load_frame: bool) {
        self.fallback_buf.resize(size);
        let w = size.w.max(1) as u32;
        let h = size.h.max(1) as u32;

        let mtime = path.and_then(|p| fs::metadata(p).and_then(|m| m.modified()).ok());
        let p_owned = path.cloned();
        if p_owned != self.src_path || mtime != self.src_mtime || (size.w, size.h) != self.last_size {
            self.src_path = p_owned.clone();
            self.src_mtime = mtime;
            self.last_size = (size.w, size.h);
            if let Some((sw, sh, src_rgba)) = p_owned.as_deref().and_then(decode_raster_rgba) {
                let mut rgba = resize_rgba_triangle(&src_rgba, sw, sh, w, h, true);
                for px in rgba.as_chunks_mut::<4>().0 {
                    px[3] = 255;
                }
                self.pending_upload = Some((w as i32, h as i32, rgba));
            } else {
                self.pending_upload = None;
                self.texture = None;
            }
        }

        if load_frame || self.frame_texture.is_some() {
            let fp = liquid_glass_frame_path();
            let fm = fp.as_deref().and_then(|p| fs::metadata(p).and_then(|m| m.modified()).ok());
            if fp != self.frame_path || fm != self.frame_mtime || (size.w, size.h) != self.frame_last_size {
                self.frame_path = fp.clone();
                self.frame_mtime = fm;
                self.frame_last_size = (size.w, size.h);
                if let Some(pix) = fp.as_deref().and_then(|p| render_svg_at_size(p, w, h)) {
                    self.frame_pending = Some((w as i32, h as i32, pix.take()));
                } else {
                    self.frame_pending = None;
                    self.frame_texture = None;
                }
            }
        }
    }
}

/// Interactive App Grid, Search Bar, Category Pills, and Floating Dock renderer.
pub struct ShellUi {
    pub fonts: FontSet,
    pub grid_visible: bool,
    pub search_text: String,
    pub search_focused: bool,
    /// ctrl+a pressed in the search box: the next character or BackSpace replaces the whole text.
    pub search_all_selected: bool,
    pub selected_category: usize,
    pub scroll_y: f32,
    max_scroll_y: f32,
    pub hovered: Option<UiHit>,
    tooltip: Option<(String, i32, i32)>,

    grid_dirty: bool,
    dock_dirty: bool,
    last_size: Size<i32, Logical>,

    grid_hits: Vec<HitRect>,
    grid_tiles: Vec<GridTileMeta>,
    dock_hits: Vec<HitRect>,
    dock_entries: Vec<DockEntry>,
    last_window_snap: Vec<(u64, String, String, bool, bool)>,

    pub grid_pending: Option<(i32, i32, Vec<u8>)>,
    pub grid_texture: Option<TextureBuffer<GlesTexture>>,
    pub grid_height: i32,
    pub scrim_buf: SolidColorBuffer,
    pub dock_pending: Option<(i32, i32, Vec<u8>)>,
    pub dock_texture: Option<TextureBuffer<GlesTexture>>,
    pub dock_origin: Point<i32, Logical>,
    pub dock_size: Size<i32, Logical>,
}

impl ShellUi {
    pub fn new() -> Self {
        Self {
            fonts: FontSet::load(),
            grid_visible: true,
            search_text: String::new(),
            search_focused: true,
            search_all_selected: false,
            selected_category: 0,
            scroll_y: 0.0,
            max_scroll_y: 0.0,
            hovered: None,
            tooltip: None,
            grid_dirty: true,
            dock_dirty: true,
            last_size: Size::from((0, 0)),
            grid_hits: Vec::new(),
            grid_tiles: Vec::new(),
            dock_hits: Vec::new(),
            dock_entries: Vec::new(),
            last_window_snap: Vec::new(),
            grid_pending: None,
            grid_texture: None,
            grid_height: 620,
            scrim_buf: SolidColorBuffer::new(
                (1280, 720),
                Color32F::new(6.0 / 255.0 * 0.36, 36.0 / 255.0 * 0.36, 26.0 / 255.0 * 0.36, 0.36),
            ),
            dock_pending: None,
            dock_texture: None,
            dock_origin: Point::from((440, 620)),
            dock_size: Size::from((400, 100)),
        }
    }

    pub fn mark_grid_dirty(&mut self) {
        self.grid_dirty = true;
    }

    pub fn mark_dock_dirty(&mut self) {
        self.dock_dirty = true;
    }

    pub fn toggle_grid(&mut self) {
        self.grid_visible = !self.grid_visible;
        if self.grid_visible {
            self.search_focused = true;
            self.grid_dirty = true;
        } else {
            self.grid_pending = None;
            self.grid_texture = None;
        }
    }

    pub fn scroll(&mut self, dy: f32) {
        if !self.grid_visible {
            return;
        }
        let next = (self.scroll_y + dy).clamp(0.0, self.max_scroll_y);
        if (next - self.scroll_y).abs() > 0.01 {
            self.scroll_y = next;
            self.grid_dirty = true;
        }
    }

    pub fn on_text_input(&mut self, ch: char) -> bool {
        if !self.grid_visible || !self.search_focused {
            return false;
        }
        if !ch.is_control() {
            if std::mem::take(&mut self.search_all_selected) {
                self.search_text.clear();
            }
            self.search_text.push(ch);
            self.scroll_y = 0.0;
            self.grid_dirty = true;
            return true;
        }
        false
    }

    pub fn on_backspace(&mut self) -> bool {
        if !self.grid_visible || !self.search_focused {
            return false;
        }
        let changed = if std::mem::take(&mut self.search_all_selected) {
            let had = !self.search_text.is_empty();
            self.search_text.clear();
            had
        } else {
            self.search_text.pop().is_some()
        };
        if changed {
            self.scroll_y = 0.0;
            self.grid_dirty = true;
        }
        true
    }

    pub fn select_all_search(&mut self) {
        if self.grid_visible && self.search_focused {
            self.search_all_selected = !self.search_text.is_empty();
        }
    }

    pub fn set_hover(&mut self, pos: Point<f64, Logical>) {
        let hit = self.hit_test(pos);
        let tip = self.tooltip_for_pos(pos);
        let hit_changed = hit != self.hovered;
        let tip_changed = tip != self.tooltip;
        if hit_changed {
            match (&self.hovered, &hit) {
                (Some(UiHit::DockPinned(_)) | Some(UiHit::DockWindow(_)) | Some(UiHit::DockGridToggle), _)
                | (_, Some(UiHit::DockPinned(_)) | Some(UiHit::DockWindow(_)) | Some(UiHit::DockGridToggle)) => {
                    self.dock_dirty = true;
                }
                _ => {}
            }
            if matches!(
                self.hovered,
                Some(UiHit::Category(_)) | Some(UiHit::AppTile(_)) | Some(UiHit::SearchBar)
            ) || matches!(
                hit,
                Some(UiHit::Category(_)) | Some(UiHit::AppTile(_)) | Some(UiHit::SearchBar)
            ) {
                self.grid_dirty = true;
            }
            self.hovered = hit;
        }
        if tip_changed {
            self.tooltip = tip;
            self.dock_dirty = true;
        }
    }

    pub fn clear_hover(&mut self) {
        if self.hovered.is_some() || self.tooltip.is_some() {
            self.hovered = None;
            self.tooltip = None;
            self.grid_dirty = true;
            self.dock_dirty = true;
        }
    }

    pub fn hit_test(&self, pos: Point<f64, Logical>) -> Option<UiHit> {
        let ix = pos.x.round() as i32;
        let iy = pos.y.round() as i32;
        for h in &self.dock_hits {
            if h.rect.contains((ix, iy)) {
                return Some(h.hit.clone());
            }
        }
        if self.grid_visible {
            for h in &self.grid_hits {
                if h.rect.contains((ix, iy)) {
                    return Some(h.hit.clone());
                }
            }
            if iy < self.grid_height {
                return Some(UiHit::GridBackground);
            }
        }
        None
    }

    fn tooltip_for_pos(&self, pos: Point<f64, Logical>) -> Option<(String, i32, i32)> {
        let ix = pos.x.round() as i32;
        let iy = pos.y.round() as i32;
        for h in &self.dock_hits {
            if h.rect.contains((ix, iy))
                && let Some(ref t) = h.tooltip {
                    let cx = h.rect.loc.x + h.rect.size.w / 2;
                    return Some((t.clone(), cx, self.dock_origin.y));
                }
        }
        None
    }

    /// Structured metadata for all shell controls, categories, tiles, and dock entries.
    pub fn detailed_elements(&self, apps: &[DesktopEntry]) -> Vec<ShellUiElement> {
        let mut out = Vec::new();

        if self.grid_visible {
            for h in &self.grid_hits {
                match &h.hit {
                    UiHit::SearchBar => out.push(ShellUiElement {
                        role: "text",
                        focused: self.search_focused,
                        value: Some(self.search_text.clone()),
                        bg: "#06241c",
                        border: if self.search_focused { "#9cc677" } else { "#5e8f64" },
                        ..ShellUiElement::button("search_bar", "Search".to_string(), h.rect)
                    }),
                    UiHit::Category(i) => {
                        if let Some((label, _)) = CATEGORIES.get(*i) {
                            let active = *i == self.selected_category;
                            out.push(ShellUiElement {
                                selected: active,
                                bg: if active { "#9cc677" } else { "#06241c" },
                                fg: if active { "#06241a" } else { "#c6e0ce" },
                                border: if active { "#f4d772" } else { "#9cc677" },
                                ..ShellUiElement::button("category", (*label).to_string(), h.rect)
                            });
                        }
                    }
                    _ => {}
                }
            }
            for tile in &self.grid_tiles {
                if let Some(app) = apps.get(tile.app_idx) {
                    out.push(ShellUiElement {
                        in_viewport: tile.in_viewport,
                        app_id: Some(app.id.clone()),
                        categories: (!app.categories.is_empty()).then(|| app.categories.join(",")),
                        bg: "#06261c",
                        border: "#0e5744",
                        ..ShellUiElement::button("app_tile", app.name.clone(), tile.rect)
                    });
                }
            }
        }

        for h in &self.dock_hits {
            let tip = h.tooltip.clone().unwrap_or_default();
            match &h.hit {
                UiHit::DockPinned(pin_idx) => {
                    let app_id = self.dock_entries.iter().find_map(|e| match e {
                        DockEntry::Pinned { idx, app_id, .. } if *idx == *pin_idx => Some(app_id.clone()),
                        _ => None,
                    });
                    out.push(ShellUiElement {
                        app_id,
                        ..ShellUiElement::button("dock_pin", format!("Dock: {tip}"), h.rect)
                    });
                }
                UiHit::DockWindow(wid) => {
                    let win_info = self.dock_entries.iter().find_map(|e| match e {
                        DockEntry::Window { info, .. } if info.id == *wid => Some(info),
                        _ => None,
                    });
                    let (app_id, title, act, min) = win_info
                        .map(|w| (w.app_id.clone(), w.title.clone(), w.activated, w.minimized))
                        .unwrap_or_else(|| (String::new(), tip.clone(), false, false));
                    let label = if !title.is_empty() { title } else if !app_id.is_empty() { app_id.clone() } else { tip };
                    out.push(ShellUiElement {
                        selected: act && !min,
                        app_id: (!app_id.is_empty()).then_some(app_id),
                        window_id: Some(*wid),
                        activated: Some(act),
                        minimized: Some(min),
                        bg: if act && !min { "#0e5744" } else if min { "#051b14" } else { "#06261c" },
                        border: if act && !min { "#9cc677" } else { "#5e8f64" },
                        ..ShellUiElement::button("dock_window", format!("Window: {label}"), h.rect)
                    });
                }
                UiHit::DockGridToggle => out.push(ShellUiElement {
                    selected: self.grid_visible,
                    bg: if self.grid_visible { "#4e9a07" } else { "#06281e" },
                    ..ShellUiElement::button("dock_toggle", "Show Applications".to_string(), h.rect)
                }),
                _ => {}
            }
        }

        out
    }

    pub fn grid_snapshot(&self) -> (bool, &str, bool, &'static str, f32, f32, usize) {
        let cat = CATEGORIES.get(self.selected_category).map(|c| c.0).unwrap_or("All");
        (
            self.grid_visible,
            &self.search_text,
            self.search_focused && self.grid_visible,
            cat,
            self.scroll_y,
            self.max_scroll_y,
            self.grid_tiles.len(),
        )
    }

    pub fn dock_entry_args(&self, idx: usize) -> Option<Vec<String>> {
        for e in &self.dock_entries {
            if let DockEntry::Pinned {
                idx: e_idx,
                args,
                ..
            } = e
                && *e_idx == idx {
                    return Some(args.clone());
                }
        }
        None
    }

    pub fn top_search_match<'a>(&self, all_apps: &'a [DesktopEntry]) -> Option<&'a DesktopEntry> {
        let cat = CATEGORIES.get(self.selected_category).map(|c| c.1).unwrap_or("");
        search_apps(all_apps, &self.search_text, cat, 1).into_iter().next()
    }

    pub fn sync_windows(&mut self, wins: &[DockWindowInfo]) {
        let snap: Vec<(u64, String, String, bool, bool)> = wins
            .iter()
            .map(|w| {
                (
                    w.id,
                    w.app_id.clone(),
                    w.title.clone(),
                    w.activated,
                    w.minimized,
                )
            })
            .collect();
        if snap != self.last_window_snap {
            self.last_window_snap = snap;
            self.dock_dirty = true;
        }
    }

    pub fn layout_and_render(
        &mut self,
        output_size: Size<i32, Logical>,
        all_apps: &[DesktopEntry],
        host: &HostSync,
        icons: &mut IconCache,
    ) -> bool {
        if output_size != self.last_size {
            self.last_size = output_size;
            self.scrim_buf.resize(output_size);
            self.grid_dirty = true;
            self.dock_dirty = true;
        }
        let w = output_size.w.max(320);
        let h = output_size.h.max(240);

        let changed = self.dock_dirty || (self.grid_visible && self.grid_dirty);
        if self.dock_dirty {
            self.rebuild_dock(w, h, all_apps, host, icons);
            self.dock_dirty = false;
        }
        if self.grid_visible && self.grid_dirty {
            self.rebuild_grid(w, all_apps, icons);
            self.grid_dirty = false;
        }
        changed
    }

    fn rebuild_dock(
        &mut self,
        screen_w: i32,
        screen_h: i32,
        all_apps: &[DesktopEntry],
        host: &HostSync,
        icons: &mut IconCache,
    ) {
        self.dock_entries.clear();
        let by_id: HashMap<&str, &DesktopEntry> = all_apps.iter().map(|a| (a.id.as_str(), a)).collect();

        let pins: Vec<DesktopEntry> = host.pins().to_vec();
        let mut pin_idx = 0usize;
        if !pins.is_empty() {
            for p in pins {
                let matched = if !p.id.is_empty() { by_id.get(p.id.as_str()).copied() } else { None };
                let args = if !p.args.is_empty() {
                    p.args
                } else if !p.exec.is_empty() {
                    p.exec.split_whitespace().map(ToString::to_string).collect()
                } else if let Some(a) = matched {
                    a.args.clone()
                } else {
                    Vec::new()
                };
                if args.is_empty() {
                    continue;
                }
                let name = if !p.name.is_empty() {
                    p.name
                } else {
                    matched.map(|a| a.name.clone()).unwrap_or_else(|| "App".to_string())
                };
                let icon = if !p.icon.is_empty() {
                    p.icon
                } else {
                    matched.map(|a| a.icon.clone()).unwrap_or_default()
                };
                let app_id = if !p.id.is_empty() {
                    p.id.clone()
                } else {
                    matched.map(|a| a.id.clone()).unwrap_or_default()
                };
                self.dock_entries.push(DockEntry::Pinned {
                    idx: pin_idx,
                    app_id,
                    name,
                    icon,
                    args,
                });
                pin_idx += 1;
            }
        } else {
            for fav_id in host.favorite_ids() {
                if let Some(app) = by_id.get(fav_id.as_str()) {
                    self.dock_entries.push(DockEntry::Pinned {
                        idx: pin_idx,
                        app_id: app.id.clone(),
                        name: app.name.clone(),
                        icon: app.icon.clone(),
                        args: app.args.clone(),
                    });
                    pin_idx += 1;
                }
            }
        }

        for (id, app_id, title, activated, minimized) in &self.last_window_snap {
            let icon = icons.icon_name_for_window(app_id, title);
            self.dock_entries.push(DockEntry::Window {
                info: DockWindowInfo {
                    id: *id,
                    app_id: app_id.clone(),
                    title: title.clone(),
                    activated: *activated,
                    minimized: *minimized,
                },
                icon,
            });
        }
        self.dock_entries.push(DockEntry::GridToggle);

        // Compute compact centered dock pill geometry
        let btn_w = 56i32;
        let btn_h = 58i32;
        let spacing = 6i32;
        let has_left = self.dock_entries.len() > 1;
        let sep_w = if has_left { 13 } else { 0 };
        let count = self.dock_entries.len() as i32;
        let inner_w = count * btn_w + (count - 1).max(0) * spacing + sep_w;
        let pill_w = (inner_w + 32).min(screen_w - 24).max(88);
        let pill_h = 74i32;

        // Extra top space inside buffer for tooltip if present
        let tip_h = if self.tooltip.is_some() { 34 } else { 0 };
        let total_w = pill_w.max(360).min(screen_w);
        let total_h = pill_h + tip_h;

        let dock_top = screen_h - 16 - pill_h;
        self.dock_origin = Point::from(((screen_w - total_w) / 2, dock_top - tip_h));
        self.dock_size = Size::from((total_w, total_h));
        self.grid_height = (dock_top - 6).max(160);

        let mut pixmap = pixmap_or_blank(total_w as u32, total_h as u32);
        let pill_x = ((total_w - pill_w) / 2) as f32;
        let pill_y = tip_h as f32;

        fill_round_rect(
            &mut pixmap,
            pill_x,
            pill_y,
            pill_w as f32,
            pill_h as f32,
            28.0,
            [6, 36, 28, (0.70 * 255.0) as u8],
        );
        stroke_round_rect(
            &mut pixmap,
            [pill_x + 0.5, pill_y + 0.5, pill_w as f32 - 1.0, pill_h as f32 - 1.0],
            28.0,
            1.0,
            [156, 198, 119, (0.34 * 255.0) as u8],
            false,
        );

        self.dock_hits.clear();
        let mut cx = pill_x + 16.0;
        let entries_len = self.dock_entries.len();

        for (i, entry) in self.dock_entries.iter().enumerate() {
            if i == entries_len - 1 && has_left {
                let sx = cx + 3.0;
                let mut paint = Paint::default();
                paint.set_color_rgba8(156, 198, 119, 76);
                if let Some(rect) = Rect::from_xywh(sx, pill_y + 14.0, 1.0, pill_h as f32 - 28.0) {
                    pixmap.fill_rect(rect, &paint, SkiaTransform::identity(), None);
                }
                cx += sep_w as f32;
            }

            let bx = cx;
            let by = pill_y + ((pill_h - btn_h) as f32) * 0.5;
            let global_rect = Rectangle::new(
                (self.dock_origin.x + bx.round() as i32, self.dock_origin.y + by.round() as i32).into(),
                (btn_w, btn_h).into(),
            );

            match entry {
                DockEntry::Pinned { idx, name, icon, .. } => {
                    let hit = UiHit::DockPinned(*idx);
                    if self.hovered.as_ref() == Some(&hit) {
                        fill_round_rect(&mut pixmap, bx, by, btn_w as f32, btn_h as f32, 16.0, [78, 154, 7, 64]);
                    }
                    let pix = icons.get_icon(icon, name, 44);
                    blit_pixmap(&mut pixmap, &pix, (bx + 6.0) as i32, (by + 6.0) as i32, 1.0);
                    self.dock_hits.push(HitRect {
                        rect: global_rect,
                        hit,
                        tooltip: Some(name.clone()),
                    });
                }
                DockEntry::Window { info, icon } => {
                    let hit = UiHit::DockWindow(info.id);
                    let is_hover = self.hovered.as_ref() == Some(&hit);
                    if info.activated && !info.minimized {
                        fill_round_rect(&mut pixmap, bx, by, btn_w as f32, btn_h as f32, 16.0, [14, 87, 68, 156]);
                        stroke_round_rect(&mut pixmap, [bx + 0.5, by + 0.5, btn_w as f32 - 1.0, btn_h as f32 - 1.0], 16.0, 1.0, [156, 198, 119, 245], false);
                    } else if info.minimized {
                        fill_round_rect(&mut pixmap, bx, by, btn_w as f32, btn_h as f32, 16.0, [5, 27, 20, 128]);
                        stroke_round_rect(&mut pixmap, [bx + 0.5, by + 0.5, btn_w as f32 - 1.0, btn_h as f32 - 1.0], 16.0, 1.0, [148, 176, 156, 112], true);
                    } else {
                        let bg = if is_hover { [78, 154, 7, 72] } else { [6, 38, 28, 118] };
                        fill_round_rect(&mut pixmap, bx, by, btn_w as f32, btn_h as f32, 16.0, bg);
                        stroke_round_rect(&mut pixmap, [bx + 0.5, by + 0.5, btn_w as f32 - 1.0, btn_h as f32 - 1.0], 16.0, 1.0, [156, 198, 119, 54], false);
                    }
                    let label = if !info.title.is_empty() { &info.title } else { &info.app_id };
                    let pix = icons.get_icon(icon, label, 42);
                    let opacity = if info.minimized { 0.48 } else { 1.0 };
                    blit_pixmap(&mut pixmap, &pix, (bx + 7.0) as i32, (by + 4.0) as i32, opacity);

                    // Indicator pill below window icon
                    let (pw, pill_rgba) = if info.activated && !info.minimized {
                        (16.0, [156, 198, 119, 255])
                    } else if info.minimized {
                        (6.0, [148, 176, 156, 217])
                    } else {
                        (10.0, [244, 215, 114, 235])
                    };
                    let ix = bx + (btn_w as f32 - pw) * 0.5;
                    fill_round_rect(&mut pixmap, ix, by + 50.0, pw, 3.0, 1.5, pill_rgba);

                    let action_hint = if info.activated && !info.minimized { "minimize" } else { "focus" };
                    self.dock_hits.push(HitRect {
                        rect: global_rect,
                        hit,
                        tooltip: Some(format!("{label} — click to {action_hint}")),
                    });
                }
                DockEntry::GridToggle => {
                    let hit = UiHit::DockGridToggle;
                    let bg = if self.hovered.as_ref() == Some(&hit) {
                        [78, 154, 7, 72]
                    } else if self.grid_visible {
                        [78, 154, 7, 56]
                    } else {
                        [0, 0, 0, 0]
                    };
                    if bg[3] > 0 {
                        fill_round_rect(&mut pixmap, bx, by, btn_w as f32, btn_h as f32, 16.0, bg);
                    }
                    let pix = icons.get_app_grid_icon(44);
                    blit_pixmap(&mut pixmap, &pix, (bx + 6.0) as i32, (by + 7.0) as i32, 1.0);
                    self.dock_hits.push(HitRect {
                        rect: global_rect,
                        hit,
                        tooltip: Some("Show Applications".to_string()),
                    });
                }
            }
            cx += btn_w as f32 + spacing as f32;
        }

        // Hover tooltip above dock item
        if let Some((ref text, target_cx, _)) = self.tooltip {
            let tw = self.fonts.measure_width(text, 12.0, false).min(280.0) + 20.0;
            let local_cx = (target_cx - self.dock_origin.x) as f32;
            let tx = (local_cx - tw * 0.5).clamp(4.0, total_w as f32 - tw - 4.0);
            fill_round_rect(&mut pixmap, tx, 2.0, tw, 26.0, 10.0, [6, 36, 28, 236]);
            stroke_round_rect(&mut pixmap, [tx + 0.5, 2.5, tw - 1.0, 25.0], 10.0, 1.0, [156, 198, 119, 110], false);
            self.fonts.draw_text(&mut pixmap, text, tx + 10.0, 19.0, 12.0, [244, 249, 241, 255], false, Some(tw - 20.0));
        }

        self.dock_pending = Some((pixmap.width() as i32, pixmap.height() as i32, pixmap.take()));
    }

    fn rebuild_grid(&mut self, screen_w: i32, all_apps: &[DesktopEntry], icons: &mut IconCache) {
        let grid_h = self.grid_height.max(160);
        let mut pixmap = pixmap_or_blank(screen_w as u32, grid_h as u32);
        self.grid_hits.clear();
        self.grid_tiles.clear();

        // 1. Search Bar
        let sb_w = 460.0f32.min((screen_w - 48) as f32);
        let sb_h = 42.0f32;
        let sb_x = ((screen_w as f32) - sb_w) * 0.5;
        let sb_y = 16.0f32;

        // 2. Category Pills Row
        let pill_pad_x = 12.0f32;
        let pill_gap = 8.0f32;
        let pill_h = 26.0f32;
        let cat_y = sb_y + sb_h + 14.0;

        // 3. Scrollable App Grid
        let area_top = (cat_y + pill_h + 14.0).round() as i32;
        let area_h = (grid_h - area_top).max(60);
        let cat_filter = CATEGORIES.get(self.selected_category).map(|c| c.1).unwrap_or("");
        let matches = if self.search_text.trim().is_empty() && cat_filter.is_empty() {
            all_apps.iter().collect::<Vec<_>>()
        } else {
            search_apps(all_apps, &self.search_text, cat_filter, 200)
        };

        let ptr_base = all_apps.as_ptr() as usize;
        let margin_x = 64i32;
        let avail_w = (screen_w - margin_x * 2).max(240);
        let tile_w = 108i32;
        let tile_h = 104i32;
        let col_gap = 14i32;
        let row_gap = 12i32;
        let cols = ((avail_w + col_gap) / (tile_w + col_gap)).clamp(3, 8);
        let used_w = cols * tile_w + (cols - 1) * col_gap;
        let start_x = (screen_w - used_w) / 2;

        let rows = ((matches.len() as i32) + cols - 1) / cols.max(1);
        let content_h = (rows * tile_h + (rows - 1).max(0) * row_gap + 20) as f32;
        self.max_scroll_y = (content_h - area_h as f32).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll_y);

        // Clip rendering of grid tiles to area_top..grid_h via pixel-boundary checks + clean clip mask
        if matches.is_empty() {
            let msg = "No matching applications";
            let mw = self.fonts.measure_width(msg, 15.0, false);
            self.fonts.draw_text(
                &mut pixmap,
                msg,
                (screen_w as f32 - mw) * 0.5,
                area_top as f32 + 80.0,
                15.0,
                [198, 224, 206, 220],
                false,
                None,
            );
        } else {
            for (idx_in_matches, app) in matches.iter().enumerate() {
                let row = (idx_in_matches as i32) / cols;
                let col = (idx_in_matches as i32) % cols;
                let tx = start_x + col * (tile_w + col_gap);
                let ty = (area_top as f32 + 12.0 + (row * (tile_h + row_gap)) as f32 - self.scroll_y).round() as i32;
                let app_idx = ((*app as *const DesktopEntry as usize) - ptr_base) / std::mem::size_of::<DesktopEntry>();
                let clipped_top = ty.max(area_top);
                let clipped_bottom = (ty + tile_h).min(grid_h);
                let in_viewport = ty + tile_h >= area_top && ty <= grid_h && clipped_bottom > clipped_top;
                let tile_rect = if in_viewport {
                    Rectangle::new((tx, clipped_top).into(), (tile_w, clipped_bottom - clipped_top).into())
                } else {
                    Rectangle::new((tx, ty).into(), (tile_w, tile_h).into())
                };
                self.grid_tiles.push(GridTileMeta {
                    app_idx,
                    rect: tile_rect,
                    in_viewport,
                });
                if !in_viewport {
                    continue;
                }
                let hit = UiHit::AppTile(app_idx);
                let hovered = self.hovered.as_ref() == Some(&hit);
                let bg = if hovered { [14, 87, 68, 178] } else { [6, 38, 28, 146] };

                fill_round_rect(&mut pixmap, tx as f32, ty as f32, tile_w as f32, tile_h as f32, 14.0, bg);
                let icon_pix = icons.get_icon(&app.icon, &app.name, 48);
                blit_pixmap(&mut pixmap, &icon_pix, tx + (tile_w - 48) / 2, ty + 14, 1.0);

                let lw = self.fonts.measure_width(&app.name, 12.0, false).min((tile_w - 14) as f32);
                let lx = tx as f32 + (tile_w as f32 - lw) * 0.5;
                self.fonts.draw_text(
                    &mut pixmap,
                    &app.name,
                    lx,
                    ty as f32 + 86.0,
                    12.0,
                    [244, 249, 241, 255],
                    false,
                    Some((tile_w - 14) as f32),
                );

                self.grid_hits.push(HitRect {
                    rect: tile_rect,
                    hit,
                    tooltip: None,
                });
            }

        }

        // Tiles scrolled past the top edge must never paint over the search bar or
        // category pills: wipe the whole header strip, then draw the header on top.
        {
            let pw = pixmap.width() as usize;
            let clear_rows = (area_top.max(0) as usize).min(grid_h as usize);
            let data = pixmap.data_mut();
            data[..clear_rows * pw * 4].fill(0);
        }

        // Header (search bar + category pills) is drawn last so it always sits above the grid.
        let sb_bg = if self.search_focused {
            [6, 36, 28, (0.80 * 255.0) as u8]
        } else {
            [6, 36, 28, (0.64 * 255.0) as u8]
        };
        let sb_border = if self.search_focused {
            [156, 198, 119, 255]
        } else {
            [156, 198, 119, 86]
        };
        fill_round_rect(&mut pixmap, sb_x, sb_y, sb_w, sb_h, 21.0, sb_bg);
        stroke_round_rect(&mut pixmap, [sb_x + 0.5, sb_y + 0.5, sb_w - 1.0, sb_h - 1.0], 21.0, 1.0, sb_border, false);

        // Search magnifier glyph
        let mut paint = Paint::default();
        paint.set_color_rgba8(198, 224, 206, 220);
        paint.anti_alias = true;
        if let Some(circle) = PathBuilder::from_circle(sb_x + 22.0, sb_y + 20.0, 5.5) {
            let stroke = Stroke { width: 1.8, ..Stroke::default() };
            pixmap.stroke_path(&circle, &paint, &stroke, SkiaTransform::identity(), None);
        }
        let mut handle = PathBuilder::new();
        handle.move_to(sb_x + 26.0, sb_y + 24.0);
        handle.line_to(sb_x + 30.0, sb_y + 28.0);
        if let Some(p) = handle.finish() {
            let stroke = Stroke { width: 1.8, ..Stroke::default() };
            pixmap.stroke_path(&p, &paint, &stroke, SkiaTransform::identity(), None);
        }

        let text_x = sb_x + 40.0;
        let text_limit = sb_w - 60.0;
        if self.search_text.is_empty() {
            self.fonts.draw_text(
                &mut pixmap,
                "Type to search",
                text_x,
                sb_y + 26.5,
                15.0,
                [188, 216, 196, 210],
                false,
                Some(text_limit),
            );
        } else {
            let tw = self.fonts.draw_text(
                &mut pixmap,
                &self.search_text,
                text_x,
                sb_y + 26.5,
                15.0,
                [244, 249, 241, 255],
                false,
                Some(text_limit),
            );
            if self.search_focused {
                let mut caret = Paint::default();
                caret.set_color_rgba8(244, 215, 114, 255);
                if let Some(r) = Rect::from_xywh(text_x + tw + 2.0, sb_y + 11.0, 1.5, 20.0) {
                    pixmap.fill_rect(r, &caret, SkiaTransform::identity(), None);
                }
            }
        }
        if self.search_text.is_empty() && self.search_focused {
            let mut caret = Paint::default();
            caret.set_color_rgba8(244, 215, 114, 230);
            if let Some(r) = Rect::from_xywh(text_x, sb_y + 11.0, 1.5, 20.0) {
                pixmap.fill_rect(r, &caret, SkiaTransform::identity(), None);
            }
        }

        self.grid_hits.push(HitRect {
            rect: Rectangle::new((sb_x.round() as i32, sb_y.round() as i32).into(), (sb_w.round() as i32, sb_h.round() as i32).into()),
            hit: UiHit::SearchBar,
            tooltip: None,
        });

        let cat_widths: Vec<f32> = CATEGORIES
            .iter()
            .enumerate()
            .map(|(idx, (lbl, _))| {
                self.fonts.measure_width(lbl, 12.0, idx == self.selected_category) + pill_pad_x * 2.0
            })
            .collect();
        let total_cat_w: f32 = cat_widths.iter().sum::<f32>() + pill_gap * (CATEGORIES.len().saturating_sub(1) as f32);
        let mut cat_x = ((screen_w as f32) - total_cat_w) * 0.5;
        if cat_x < 16.0 {
            cat_x = 16.0;
        }

        for (idx, ((label, _), pw)) in CATEGORIES.iter().zip(cat_widths.iter()).enumerate() {
            let hit = UiHit::Category(idx);
            let active = idx == self.selected_category;
            let hovered = self.hovered.as_ref() == Some(&hit);
            let (bg, border, fg) = if active {
                ([156, 198, 119, 255], [244, 215, 114, 255], [6, 36, 26, 255])
            } else if hovered {
                ([14, 87, 68, 178], [156, 198, 119, 130], [255, 255, 255, 255])
            } else {
                ([6, 36, 28, 148], [156, 198, 119, 64], [214, 234, 220, 255])
            };
            fill_round_rect(&mut pixmap, cat_x, cat_y, *pw, pill_h, 13.0, bg);
            stroke_round_rect(&mut pixmap, [cat_x + 0.5, cat_y + 0.5, *pw - 1.0, pill_h - 1.0], 13.0, 1.0, border, false);
            self.fonts.draw_text(
                &mut pixmap,
                label,
                cat_x + pill_pad_x,
                cat_y + 17.5,
                12.0,
                fg,
                active,
                Some(*pw - pill_pad_x * 2.0),
            );
            self.grid_hits.push(HitRect {
                rect: Rectangle::new((cat_x.round() as i32, cat_y.round() as i32).into(), (pw.round() as i32, pill_h.round() as i32).into()),
                hit,
                tooltip: None,
            });
            cat_x += *pw + pill_gap;
        }

        // Scrollbar indicator
        if self.max_scroll_y > 1.0 {
            let track_h = (area_h - 12).max(20) as f32;
            let ratio = (area_h as f32 / content_h).clamp(0.12, 1.0);
            let thumb_h = (track_h * ratio).max(28.0);
            let frac = (self.scroll_y / self.max_scroll_y).clamp(0.0, 1.0);
            let thumb_y = area_top as f32 + 6.0 + frac * (track_h - thumb_h);
            fill_round_rect(&mut pixmap, (screen_w - 12) as f32, thumb_y, 6.0, thumb_h, 3.0, [156, 198, 119, 110]);
        }

        self.grid_pending = Some((pixmap.width() as i32, pixmap.height() as i32, pixmap.take()));
    }
}

/// Cached Server-Side Decoration (titlebar + thin outline border) per window.
struct CachedSsd {
    key: (i32, i32, String, bool, Option<TitlebarHit>),
    buffer: MemoryRenderBuffer,
}

pub struct SsdRenderer {
    entries: HashMap<u64, CachedSsd>,
}

impl SsdRenderer {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    pub fn remove(&mut self, win_id: u64) {
        self.entries.remove(&win_id);
    }

    pub fn get_or_render(
        &mut self,
        win_id: u64,
        client_size: Size<i32, Logical>,
        title: &str,
        activated: bool,
        hovered_btn: Option<TitlebarHit>,
        fonts: &FontSet,
    ) -> &MemoryRenderBuffer {
        let w = client_size.w.max(120) + SSD_BORDER * 2;
        let h = client_size.h.max(40) + SSD_TITLEBAR_HEIGHT + SSD_BORDER;
        let key = (w, h, title.to_string(), activated, hovered_btn);

        let needs_redraw = self
            .entries
            .get(&win_id)
            .is_none_or(|e| e.key != key);

        if needs_redraw {
            let mut pixmap = pixmap_or_blank(w as u32, h as u32);
            let title_bg = if activated { [12, 34, 26, 255] } else { [16, 28, 23, 255] };
            let border_col = if activated { [156, 198, 119, 255] } else { [42, 68, 54, 255] };
            let text_col = if activated { [240, 248, 242, 255] } else { [168, 196, 178, 255] };

            // Outer frame rounded top, bottom square + 1px border
            fill_round_rect(&mut pixmap, 0.0, 0.0, w as f32, h as f32, 8.0, border_col);
            // Inner titlebar strip
            fill_round_rect(
                &mut pixmap,
                SSD_BORDER as f32,
                SSD_BORDER as f32,
                (w - SSD_BORDER * 2) as f32,
                (SSD_TITLEBAR_HEIGHT - SSD_BORDER) as f32,
                7.0,
                title_bg,
            );
            // Bottom edge of titlebar squared off so it joins window cleanly
            let mut paint = Paint::default();
            paint.set_color_rgba8(title_bg[0], title_bg[1], title_bg[2], 255);
            if let Some(r) = Rect::from_xywh(
                SSD_BORDER as f32,
                (SSD_TITLEBAR_HEIGHT / 2) as f32,
                (w - SSD_BORDER * 2) as f32,
                (SSD_TITLEBAR_HEIGHT - SSD_TITLEBAR_HEIGHT / 2) as f32,
            ) {
                pixmap.fill_rect(r, &paint, SkiaTransform::identity(), None);
            }

            // Clear interior rectangle (client surface renders in front of this!)
            let ix0 = SSD_BORDER as usize;
            let ix1 = (w - SSD_BORDER).max(SSD_BORDER) as usize;
            let iy0 = SSD_TITLEBAR_HEIGHT as usize;
            let iy1 = (h - SSD_BORDER).max(SSD_TITLEBAR_HEIGHT) as usize;
            let pw = w as usize;
            let data = pixmap.data_mut();
            for y in iy0..iy1 {
                let row = y * pw * 4;
                data[row + ix0 * 4..row + ix1 * 4].fill(0);
            }

            // Titlebar buttons on right: [Minimize] [Maximize] [Close]
            let btn_sz = 20.0f32;
            let btn_y = (SSD_TITLEBAR_HEIGHT as f32 - btn_sz) * 0.5;
            let close_x = w as f32 - 28.0;
            let max_x = close_x - 26.0;
            let min_x = max_x - 26.0;

            draw_win_btn(&mut pixmap, min_x, btn_y, btn_sz, TitlebarHit::Minimize, hovered_btn, activated);
            draw_win_btn(&mut pixmap, max_x, btn_y, btn_sz, TitlebarHit::Maximize, hovered_btn, activated);
            draw_win_btn(&mut pixmap, close_x, btn_y, btn_sz, TitlebarHit::Close, hovered_btn, activated);

            let max_title_w = (min_x - 20.0).max(24.0);
            let display_title = if title.is_empty() { "Application" } else { title };
            fonts.draw_text(
                &mut pixmap,
                display_title,
                12.0,
                19.0,
                12.5,
                text_col,
                activated,
                Some(max_title_w),
            );

            let mut buf = self
                .entries
                .remove(&win_id)
                .map(|e| e.buffer)
                .unwrap_or_else(|| MemoryRenderBuffer::new(Fourcc::Abgr8888, (w, h), 1, Transform::Normal, None));
            pixmap_into_memory_buffer(&mut buf, &pixmap);
            self.entries.insert(win_id, CachedSsd { key, buffer: buf });
        }

        &self.entries.get(&win_id).unwrap().buffer
    }

    pub fn hit_test_titlebar(win_loc: Point<i32, Logical>, client_size: Size<i32, Logical>, pt: Point<f64, Logical>) -> Option<TitlebarHit> {
        let top_y = win_loc.y - SSD_TITLEBAR_HEIGHT;
        let x = pt.x;
        let y = pt.y;
        if x < (win_loc.x - SSD_BORDER) as f64
            || x > (win_loc.x + client_size.w + SSD_BORDER) as f64
            || y < top_y as f64
            || y >= win_loc.y as f64
        {
            return None;
        }
        let local_x = x - (win_loc.x - SSD_BORDER) as f64;
        let total_w = (client_size.w + SSD_BORDER * 2).max(120) as f64;
        let close_x = total_w - 28.0;
        let max_x = close_x - 26.0;
        let min_x = max_x - 26.0;
        if local_x >= close_x && local_x <= close_x + 22.0 {
            Some(TitlebarHit::Close)
        } else if local_x >= max_x && local_x <= max_x + 22.0 {
            Some(TitlebarHit::Maximize)
        } else if local_x >= min_x && local_x <= min_x + 22.0 {
            Some(TitlebarHit::Minimize)
        } else {
            Some(TitlebarHit::Drag)
        }
    }

    pub fn controls(
        win_loc: Point<i32, Logical>,
        client_size: Size<i32, Logical>,
    ) -> [(&'static str, &'static str, &'static str, Rectangle<i32, Logical>); 4] {
        let left = win_loc.x - SSD_BORDER;
        let top = win_loc.y - SSD_TITLEBAR_HEIGHT;
        let total_w = (client_size.w + SSD_BORDER * 2).max(120);
        let btn_sz = 20;
        let btn_y = top + (SSD_TITLEBAR_HEIGHT - btn_sz) / 2;
        let close_x = left + total_w - 28;
        let max_x = close_x - 26;
        let min_x = max_x - 26;
        let drag_w = (min_x - left - 6).max(20);
        [
            (
                "titlebar",
                "Titlebar",
                "titlebar",
                Rectangle::new((left, top).into(), (drag_w, SSD_TITLEBAR_HEIGHT).into()),
            ),
            (
                "minimize",
                "Minimize",
                "button",
                Rectangle::new((min_x, btn_y).into(), (btn_sz, btn_sz).into()),
            ),
            (
                "maximize",
                "Maximize",
                "button",
                Rectangle::new((max_x, btn_y).into(), (btn_sz, btn_sz).into()),
            ),
            (
                "close",
                "Close",
                "button",
                Rectangle::new((close_x, btn_y).into(), (btn_sz, btn_sz).into()),
            ),
        ]
    }
}

fn draw_win_btn(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    sz: f32,
    kind: TitlebarHit,
    hovered: Option<TitlebarHit>,
    activated: bool,
) {
    let is_hover = hovered == Some(kind);
    let bg = match (kind, is_hover) {
        (TitlebarHit::Close, true) => [224, 92, 92, 230],
        (_, true) => [78, 154, 7, 170],
        _ => [32, 68, 52, 140],
    };
    fill_round_rect(pixmap, x, y, sz, sz, 6.0, bg);

    let fg = if kind == TitlebarHit::Close && is_hover {
        [255, 255, 255, 255]
    } else if activated {
        [240, 248, 242, 255]
    } else {
        [142, 174, 154, 255]
    };

    let mut paint = Paint::default();
    paint.set_color_rgba8(fg[0], fg[1], fg[2], fg[3]);
    paint.anti_alias = true;
    let stroke = Stroke { width: 1.5, ..Stroke::default() };
    let cx = x + sz * 0.5;
    let cy = y + sz * 0.5;
    let mut pb = PathBuilder::new();
    match kind {
        TitlebarHit::Minimize => {
            pb.move_to(cx - 4.0, cy + 1.0);
            pb.line_to(cx + 4.0, cy + 1.0);
        }
        TitlebarHit::Maximize => {
            if let Some(r) = Rect::from_xywh(cx - 4.0, cy - 4.0, 8.0, 8.0) {
                pb.push_rect(r);
            }
        }
        TitlebarHit::Close => {
            pb.move_to(cx - 3.8, cy - 3.8);
            pb.line_to(cx + 3.8, cy + 3.8);
            pb.move_to(cx + 3.8, cy - 3.8);
            pb.line_to(cx - 3.8, cy + 3.8);
        }
        TitlebarHit::Drag => {}
    }
    if let Some(path) = pb.finish() {
        pixmap.stroke_path(&path, &paint, &stroke, SkiaTransform::identity(), None);
    }
}

pub const RIPPLE_SIZE: i32 = 64;
const RIPPLE_DURATION_SECS: f32 = 0.42;
const MAX_CLICK_RIPPLES: usize = 8;

/// Active pointer click ripple animation rendered beneath the cursor.
pub struct ClickRipple {
    pub x: f64,
    pub y: f64,
    pub started: Instant,
    pub button: u32,
    pub buffer: MemoryRenderBuffer,
}

fn ripple_rgb_for_button(button: u32) -> [u8; 3] {
    match button {
        0x111 => [244, 215, 114], // Right-click: warm gold accent
        0x112 => [92, 214, 166],  // Middle-click: mint cyan
        _ => [156, 198, 119],     // Left-click / default: olive accent
    }
}

fn stroke_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, width: f32, rgba: [u8; 4]) {
    if r <= 0.0 || width <= 0.0 || rgba[3] == 0 {
        return;
    }
    if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
        let mut paint = Paint::default();
        paint.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
        paint.anti_alias = true;
        let stroke = Stroke { width, ..Stroke::default() };
        pixmap.stroke_path(&path, &paint, &stroke, SkiaTransform::identity(), None);
    }
}

fn draw_ripple_pixmap(t: f32, button: u32) -> Option<Pixmap> {
    if !t.is_finite() || !(0.0..1.0).contains(&t) {
        return None;
    }
    let mut pixmap = Pixmap::new(RIPPLE_SIZE as u32, RIPPLE_SIZE as u32)?;
    let center = (RIPPLE_SIZE as f32) * 0.5;
    let rgb = ripple_rgb_for_button(button);
    let ease = 1.0 - (1.0 - t).powi(3);
    let fade = (1.0 - t).powf(1.35);

    let r_outer = 4.5 + 23.5 * ease;
    let fill_alpha = (60.0 * fade).round().clamp(0.0, 255.0) as u8;
    if fill_alpha > 0
        && let Some(path) = PathBuilder::from_circle(center, center, r_outer) {
            let mut paint = Paint::default();
            paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], fill_alpha);
            paint.anti_alias = true;
            pixmap.fill_path(&path, &paint, FillRule::Winding, SkiaTransform::identity(), None);
        }

    let ring_alpha = (235.0 * fade).round().clamp(0.0, 255.0) as u8;
    stroke_circle(
        &mut pixmap,
        center,
        center,
        r_outer,
        (2.6 - 1.3 * ease).max(1.0),
        [rgb[0], rgb[1], rgb[2], ring_alpha],
    );

    if t < 0.72 {
        let t2 = (t / 0.72).clamp(0.0, 1.0);
        let ease2 = 1.0 - (1.0 - t2).powi(2);
        let fade2 = (1.0 - t2).powi(2);
        let inner_alpha = (205.0 * fade2).round().clamp(0.0, 255.0) as u8;
        stroke_circle(
            &mut pixmap,
            center,
            center,
            2.0 + 14.5 * ease2,
            (1.8 - 0.9 * t2).max(0.8),
            [244, 249, 241, inner_alpha],
        );
    }

    Some(pixmap)
}

/// Renders the amice SVG pointer cursor, click ripples, and optional keystroke HUD card.
pub struct PointerAndHudRenderer {
    pub cursor_buffer: Option<MemoryRenderBuffer>,
    pub hotspot: Point<i32, Logical>,
    pub cursor_size: Size<i32, Logical>,
    hud_enabled: bool,
    hud_text: String,
    hud_updated: Option<Instant>,
    pub hud_buffer: MemoryRenderBuffer,
    pub hud_size: Size<i32, Logical>,
    hud_dirty: bool,
    ripple_enabled: bool,
    ripples: Vec<ClickRipple>,
    ripple_pool: Vec<MemoryRenderBuffer>,
}

fn hud_key_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" | "ctrl_l" | "ctrl_r" => "Ctrl".to_string(),
        "alt" | "alt_l" | "alt_r" => "Alt".to_string(),
        "shift" | "shift_l" | "shift_r" => "Shift".to_string(),
        "super" | "super_l" | "super_r" | "meta" | "logo" | "win" => "Super".to_string(),
        "return" | "enter" | "kp_enter" => "Enter".to_string(),
        "escape" | "esc" => "Esc".to_string(),
        "backspace" => "Backspace".to_string(),
        "delete" | "del" => "Del".to_string(),
        "tab" => "Tab".to_string(),
        "space" => "Space".to_string(),
        "up" => "Up".to_string(),
        "down" => "Down".to_string(),
        "left" => "Left".to_string(),
        "right" => "Right".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "page_up" | "pageup" | "prior" => "PgUp".to_string(),
        "page_down" | "pagedown" | "next" => "PgDn".to_string(),
        "capslock" => "Caps".to_string(),
        "insert" => "Ins".to_string(),
        s if s.len() == 1 => s.to_uppercase(),
        s if (s.starts_with('f') || s.starts_with('F')) && s[1..].chars().all(|c| c.is_ascii_digit()) => {
            s.to_uppercase()
        }
        other => other.to_string(),
    }
}

impl PointerAndHudRenderer {
    pub fn new() -> Self {
        let disabled = std::env::var("AMICE_CURSOR")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        let (cursor_buffer, hotspot, cursor_size) = if disabled {
            (None, Point::from((0, 0)), Size::from((0, 0)))
        } else if let Some((pix, hx, hy)) = load_pointer_svg(28) {
            let mut buf = MemoryRenderBuffer::new(
                Fourcc::Abgr8888,
                (pix.width() as i32, pix.height() as i32),
                1,
                Transform::Normal,
                None,
            );
            pixmap_into_memory_buffer(&mut buf, &pix);
            (
                Some(buf),
                Point::from((hx, hy)),
                Size::from((pix.width() as i32, pix.height() as i32)),
            )
        } else {
            let pix = draw_fallback_cursor();
            let mut buf = MemoryRenderBuffer::new(Fourcc::Abgr8888, (24, 24), 1, Transform::Normal, None);
            pixmap_into_memory_buffer(&mut buf, &pix);
            (Some(buf), Point::from((2, 2)), Size::from((24, 24)))
        };

        let hud_enabled = !std::env::var("AMICE_KEY_HUD")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        let ripple_enabled = !std::env::var("AMICE_CLICK_RIPPLE")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));

        Self {
            cursor_buffer,
            hotspot,
            cursor_size,
            hud_enabled,
            hud_text: String::new(),
            hud_updated: None,
            hud_buffer: MemoryRenderBuffer::new(Fourcc::Abgr8888, (1, 1), 1, Transform::Normal, None),
            hud_size: Size::from((0, 0)),
            hud_dirty: false,
            ripple_enabled,
            ripples: Vec::new(),
            ripple_pool: Vec::new(),
        }
    }

    pub fn trigger_ripple(&mut self, x: f64, y: f64, button: u32) {
        if !self.ripple_enabled {
            return;
        }
        if self.ripples.len() >= MAX_CLICK_RIPPLES {
            let oldest = self.ripples.remove(0);
            if self.ripple_pool.len() < MAX_CLICK_RIPPLES {
                self.ripple_pool.push(oldest.buffer);
            }
        }
        let mut buf = self.ripple_pool.pop().unwrap_or_else(|| {
            MemoryRenderBuffer::new(
                Fourcc::Abgr8888,
                (RIPPLE_SIZE, RIPPLE_SIZE),
                1,
                Transform::Normal,
                None,
            )
        });
        if let Some(pix) = draw_ripple_pixmap(0.0, button) {
            pixmap_into_memory_buffer(&mut buf, &pix);
        }
        self.ripples.push(ClickRipple {
            x,
            y,
            started: Instant::now(),
            button,
            buffer: buf,
        });
    }

    pub fn update_ripples(&mut self) -> &[ClickRipple] {
        let mut i = 0;
        while i < self.ripples.len() {
            let elapsed = self.ripples[i].started.elapsed().as_secs_f32();
            if elapsed >= RIPPLE_DURATION_SECS {
                let dead = self.ripples.remove(i);
                if self.ripple_pool.len() < MAX_CLICK_RIPPLES {
                    self.ripple_pool.push(dead.buffer);
                }
                continue;
            }
            let t = (elapsed / RIPPLE_DURATION_SECS).clamp(0.0, 1.0);
            if let Some(pix) = draw_ripple_pixmap(t, self.ripples[i].button) {
                pixmap_into_memory_buffer(&mut self.ripples[i].buffer, &pix);
            }
            i += 1;
        }
        &self.ripples
    }

    pub fn is_animating(&self) -> bool {
        !self.ripples.is_empty()
            || self.hud_dirty
            || self
                .hud_updated
                .is_some_and(|u| u.elapsed().as_secs_f32() >= 1.65)
    }

    pub fn show_text(&mut self, text: &str) {
        if !self.hud_enabled {
            return;
        }
        let cleaned = text.replace(['\n', '\t'], " ");
        if cleaned.is_empty() {
            return;
        }
        self.hud_text = cleaned;
        self.hud_updated = Some(Instant::now());
        self.hud_dirty = true;
    }

    pub fn show_combo(&mut self, combo: &str) {
        if !self.hud_enabled {
            return;
        }
        let labels: Vec<String> = combo
            .split('+')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(hud_key_label)
            .collect();
        if labels.is_empty() {
            return;
        }
        self.hud_text = labels.join(" + ");
        self.hud_updated = Some(Instant::now());
        self.hud_dirty = true;
    }

    pub fn poll_hud(&mut self, fonts: &FontSet) -> Option<f32> {
        let updated = self.hud_updated?;
        let elapsed = updated.elapsed().as_secs_f32();
        if elapsed > 2.2 {
            self.hud_updated = None;
            self.hud_text.clear();
            return None;
        }
        if self.hud_dirty && !self.hud_text.is_empty() {
            let tw = fonts.measure_width(&self.hud_text, 12.5, true).min(260.0);
            let bw = (tw + 22.0).round() as i32;
            let bh = 28i32;
            let mut pix = pixmap_or_blank(bw as u32, bh as u32);
            fill_round_rect(&mut pix, 0.0, 0.0, bw as f32, bh as f32, 10.0, [78, 154, 7, 240]);
            stroke_round_rect(&mut pix, [0.5, 0.5, bw as f32 - 1.0, bh as f32 - 1.0], 10.0, 1.0, [156, 198, 119, 255], false);
            fonts.draw_text(&mut pix, &self.hud_text, 11.0, 19.0, 12.5, [255, 255, 255, 255], true, Some(260.0));
            pixmap_into_memory_buffer(&mut self.hud_buffer, &pix);
            self.hud_size = Size::from((bw, bh));
            self.hud_dirty = false;
        }
        let alpha = if elapsed > 1.7 { ((2.2 - elapsed) / 0.5).clamp(0.0, 1.0) } else { 1.0 };
        Some(alpha)
    }
}

fn draw_fallback_cursor() -> Pixmap {
    let mut pix = Pixmap::new(24, 24).unwrap();
    let mut pb = PathBuilder::new();
    pb.move_to(2.0, 2.0);
    pb.line_to(2.0, 19.0);
    pb.line_to(7.0, 14.5);
    pb.line_to(11.0, 21.0);
    pb.line_to(13.5, 19.5);
    pb.line_to(9.5, 13.0);
    pb.line_to(16.0, 13.0);
    pb.close();
    if let Some(path) = pb.finish() {
        let mut fill = Paint::default();
        fill.set_color_rgba8(78, 154, 7, 255);
        fill.anti_alias = true;
        pix.fill_path(&path, &fill, FillRule::Winding, SkiaTransform::identity(), None);
        let mut stroke = Paint::default();
        stroke.set_color_rgba8(255, 255, 255, 255);
        stroke.anti_alias = true;
        pix.stroke_path(&path, &stroke, &Stroke { width: 1.5, ..Stroke::default() }, SkiaTransform::identity(), None);
    }
    pix
}

/// Generate crisp rounded-corner cutout rectangles to clear outside the corner curve.
pub fn corner_cut_rects(size: Size<i32, smithay::utils::Physical>, radius: i32) -> Vec<Rectangle<i32, smithay::utils::Physical>> {
    if radius <= 0 || size.w <= 0 || size.h <= 0 {
        return Vec::new();
    }
    let r = radius.min(64).min(size.w / 2).min(size.h / 2);
    let mut rects = Vec::with_capacity((r as usize) * 4);
    for y in 0..r {
        let dy = r as f64 - (y as f64 + 0.5);
        let cut = ((r as f64) - ((r as f64) * (r as f64) - dy * dy).sqrt()).round() as i32;
        if cut <= 0 {
            continue;
        }
        // Top-left, Top-right, Bottom-left, Bottom-right
        rects.push(Rectangle::new((0, y).into(), (cut, 1).into()));
        rects.push(Rectangle::new((size.w - cut, y).into(), (cut, 1).into()));
        rects.push(Rectangle::new((0, size.h - 1 - y).into(), (cut, 1).into()));
        rects.push(Rectangle::new((size.w - cut, size.h - 1 - y).into(), (cut, 1).into()));
    }
    rects
}

#[cfg(test)]
mod tests {
    use super::{
        draw_ripple_pixmap, hud_key_label, PointerAndHudRenderer, MAX_CLICK_RIPPLES, RIPPLE_SIZE,
    };

    #[test]
    fn hud_labels_modifiers_and_keys() {
        assert_eq!(hud_key_label("ctrl"), "Ctrl");
        assert_eq!(hud_key_label("Control"), "Ctrl");
        assert_eq!(hud_key_label("win"), "Super");
        assert_eq!(hud_key_label("Return"), "Enter");
        assert_eq!(hud_key_label("l"), "L");
        assert_eq!(hud_key_label("f5"), "F5");
        assert_eq!(hud_key_label("F12"), "F12");
    }

    #[test]
    fn click_ripple_draws_and_caps_concurrent_ripples() {
        let early = draw_ripple_pixmap(0.25, 0x110).expect("active ripple pixmap");
        assert_eq!(early.width() as i32, RIPPLE_SIZE);
        assert!(early.pixels().iter().any(|p| p.alpha() > 0));
        assert!(draw_ripple_pixmap(1.0, 0x110).is_none());

        let right = draw_ripple_pixmap(0.25, 0x111).expect("right-click ripple");
        assert_ne!(early.data(), right.data());

        let mut hud = PointerAndHudRenderer::new();
        for i in 0..(MAX_CLICK_RIPPLES + 3) {
            hud.trigger_ripple(100.0 + i as f64, 200.0, 0x110);
        }
        assert!(hud.is_animating());
        assert_eq!(hud.update_ripples().len(), MAX_CLICK_RIPPLES);
    }
}
