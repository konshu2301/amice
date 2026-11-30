//! amice-desk — pure-Rust nested Wayland compositor and desktop environment.
//! Replaces labwc + GTK3/Python shell with an integrated Smithay compositor,
//! native Wayland+EGL host window, tiny-skia/ttf-parser/resvg shell UI,
//! GPU-resident shell textures, SSD decorations, rounded corners, and clipboard.

pub mod apps;
mod ctl;
mod host;
mod state;
mod ui;

use std::collections::HashSet;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use smithay::backend::allocator::Fourcc;
use smithay::backend::egl::{EGLDevice, EGLDisplay};
use smithay::backend::input::{ButtonState, KeyState};
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::{
    render_elements_from_surface_tree, WaylandSurfaceRenderElement,
};
use smithay::backend::renderer::element::texture::{TextureBuffer, TextureRenderElement};
use smithay::backend::renderer::element::{AsRenderElements, Kind};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::utils::draw_render_elements;
use smithay::backend::renderer::{Color32F, ExportMem, Frame, ImportDma, Renderer};
use smithay::wayland::dmabuf::DmabufFeedbackBuilder;
use smithay::desktop::{layer_map_for_output, Window};
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Display, ListeningSocket};
use smithay::render_elements;
use smithay::utils::{Physical, Point, Rectangle, Scale, Size, Transform};
use smithay::wayland::compositor::{
    with_surface_tree_downward, SurfaceAttributes, TraversalAction,
};
use smithay::wayland::shell::wlr_layer::Layer;

use host::{HostBackend, HostEvent};
use state::{ClientState, DeskState};
use ui::{corner_cut_rects, RIPPLE_SIZE, SSD_BORDER, SSD_TITLEBAR_HEIGHT};

render_elements! {
    pub DeskElement<=GlesRenderer>;
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    Memory=MemoryRenderBufferRenderElement<GlesRenderer>,
    Texture=TextureRenderElement<GlesTexture>,
    Solid=SolidColorRenderElement,
}

struct CliArgs {
    socket: Option<String>,
    startup_cmd: Option<String>,
    width: i32,
    height: i32,
    corner_radius: i32,
}

fn parse_size_str(s: &str) -> Option<(i32, i32)> {
    let (w, h) = s.trim().split_once('x').or_else(|| s.trim().split_once('X'))?;
    let w: i32 = w.parse().ok()?;
    let h: i32 = h.parse().ok()?;
    if w >= 320 && h >= 240 {
        Some((w, h))
    } else {
        None
    }
}

fn parse_args(args_vec: Vec<String>) -> Result<CliArgs, i32> {
    let mut socket = std::env::var("AMICE_DESK_SOCKET").ok().filter(|s| !s.is_empty());
    let mut startup_cmd = None;
    let (mut width, mut height) = std::env::var("AMICE_DESK_SIZE")
        .ok()
        .and_then(|s| parse_size_str(&s))
        .unwrap_or((1280, 720));
    let mut corner_radius = std::env::var("AMICE_CORNER_RADIUS")
        .ok()
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(28)
        .clamp(0, 64);

    if args_vec.iter().any(|a| a == "--apps") {
        let mut query = String::new();
        let mut category = String::new();
        let mut limit: usize = 500;
        let mut i = 0;
        while i < args_vec.len() {
            match args_vec[i].as_str() {
                "--query" => {
                    i += 1;
                    if let Some(v) = args_vec.get(i) {
                        query = v.clone();
                    }
                }
                "--category" => {
                    i += 1;
                    if let Some(v) = args_vec.get(i) {
                        category = v.clone();
                    }
                }
                "--limit" => {
                    i += 1;
                    if let Some(v) = args_vec.get(i).and_then(|s| s.parse::<usize>().ok()) {
                        limit = v.clamp(1, 2000);
                    }
                }
                _ => {}
            }
            i += 1;
        }
        let all = apps::load_installed_applications();
        let matches = apps::search_apps(&all, &query, &category, limit);
        println!("{}", apps::apps_reply(&matches, all.len(), &query, &category));
        return Err(0);
    }

    let mut it = args_vec.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "amice desk — nested Wayland compositor & desktop\n\n\
                     USAGE:\n  amice desk [--socket wayland-N] [--size WxH] [--corner-radius R] [-s <cmd>]\n  \
                     amice desk --apps [--query Q] [--category C] [--limit N]"
                );
                return Err(0);
            }
            "--socket" => {
                socket = it.next();
            }
            "--size" => {
                if let Some(val) = it.next().and_then(|v| parse_size_str(&v)) {
                    width = val.0;
                    height = val.1;
                }
            }
            "--corner-radius" => {
                if let Some(val) = it.next().and_then(|v| v.parse::<i32>().ok()) {
                    corner_radius = val.clamp(0, 64);
                }
            }
            "-s" | "--startup" => {
                startup_cmd = it.next();
            }
            other => {
                eprintln!("amice-desk: ignoring unknown option {other}");
            }
        }
    }

    Ok(CliArgs {
        socket,
        startup_cmd,
        width,
        height,
        corner_radius,
    })
}

fn bind_listening_socket(requested: Option<&str>) -> Result<(ListeningSocket, String), String> {
    if let Some(name) = requested {
        let sock = ListeningSocket::bind(name)
            .map_err(|e| format!("Failed binding socket {name}: {e}"))?;
        return Ok((sock, name.to_string()));
    }
    let host_wayland = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    for idx in 1..32 {
        let cand = format!("wayland-{idx}");
        if cand == host_wayland {
            continue;
        }
        if let Ok(sock) = ListeningSocket::bind(&cand) {
            return Ok((sock, cand));
        }
    }
    let sock = ListeningSocket::bind_auto("wayland", 1..32)
        .map_err(|e| format!("Failed binding auto Wayland socket: {e}"))?;
    let name = sock
        .socket_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "wayland-1".to_string());
    Ok((sock, name))
}

static RUNNING: AtomicBool = AtomicBool::new(true);

extern "C" fn on_term_signal(_sig: i32) {
    RUNNING.store(false, Ordering::SeqCst);
}

fn install_signal_handlers() {
    unsafe extern "C" {
        fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }
    unsafe {
        signal(2, on_term_signal);  // SIGINT
        signal(15, on_term_signal); // SIGTERM
    }
}

fn send_frames_surface_tree(surface: &WlSurface, time: u32) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_surf, states, &()| {
            for callback in states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .drain(..)
            {
                callback.done(time);
            }
        },
        |_, _, &()| true,
    );
}

fn send_frame_callbacks(state: &DeskState, now_ms: u32) {
    for win in state.space.elements() {
        win.send_frame(&state.output, std::time::Duration::from_millis(now_ms as u64), None, |_, _| {
            Some(state.output.clone())
        });
    }
    for layer in layer_map_for_output(&state.output).layers() {
        layer.send_frame(&state.output, std::time::Duration::from_millis(now_ms as u64), None, |_, _| {
            Some(state.output.clone())
        });
    }
    if let CursorImageStatus::Surface(ref surf) = state.cursor_status {
        send_frames_surface_tree(surf, now_ms);
    }
}

fn upload_pending_texture(
    renderer: &mut GlesRenderer,
    pending: &mut Option<(i32, i32, Vec<u8>)>,
    slot: &mut Option<TextureBuffer<GlesTexture>>,
) {
    if let Some((w, h, bytes)) = pending.take()
        && let Ok(tb) = TextureBuffer::from_memory(
            renderer,
            &bytes,
            Fourcc::Abgr8888,
            (w, h),
            false,
            1,
            Transform::Normal,
            None,
        )
    {
        *slot = Some(tb);
    }
}

fn push_texture_element(
    elements: &mut Vec<DeskElement>,
    tex: &Option<TextureBuffer<GlesTexture>>,
    pos: Point<f64, Physical>,
) {
    if let Some(tb) = tex {
        elements.push(DeskElement::Texture(TextureRenderElement::from_texture_buffer(
            pos,
            tb,
            None,
            None,
            None,
            Kind::Unspecified,
        )));
    }
}

fn compose_elements(
    renderer: &mut GlesRenderer,
    state: &mut DeskState,
    include_cursor: bool,
) -> Vec<DeskElement> {
    let mut elements: Vec<DeskElement> = Vec::new();
    let scale = Scale::from(1.0);

    // Elements are ordered FRONT-TO-BACK (index 0 = topmost)!

    // 1. Pointer cursor & Keystroke HUD card
    if include_cursor {
        let ptr_x = state.pointer_loc.x.round() as i32;
        let ptr_y = state.pointer_loc.y.round() as i32;

        if let Some(hud_alpha) = state.ptr_hud.poll_hud(&state.ui.fonts) {
            if state.ptr_hud.hud_size.w > 0 && state.ptr_hud.hud_size.h > 0 {
                let badge_bottom = ptr_y - state.ptr_hud.hotspot.y + state.ptr_hud.cursor_size.h;
                let hx = (ptr_x + 20).min(state.output_size().w - state.ptr_hud.hud_size.w - 8).max(4);
                let hy = (badge_bottom + 4).min(state.output_size().h - state.ptr_hud.hud_size.h - 8).max(4);
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    Point::<f64, Physical>::from((hx as f64, hy as f64)),
                    &state.ptr_hud.hud_buffer,
                    Some(hud_alpha),
                    None,
                    Some(state.ptr_hud.hud_size),
                    Kind::Unspecified,
                ) {
                    elements.push(DeskElement::Memory(elem));
                }
            }
        }

        let mut drew_client_cursor = false;
        if let CursorImageStatus::Surface(ref surf) = state.cursor_status {
            let hotspot = smithay::wayland::compositor::with_states(surf, |states| {
                states
                    .data_map
                    .get::<smithay::input::pointer::CursorImageSurfaceData>()
                    .map(|d| d.lock().unwrap().hotspot)
                    .unwrap_or_default()
            });
            let c_elems: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = render_elements_from_surface_tree(
                renderer,
                surf,
                Point::from((ptr_x - hotspot.x, ptr_y - hotspot.y)),
                scale,
                1.0,
                Kind::Cursor,
            );
            if !c_elems.is_empty() {
                drew_client_cursor = true;
                elements.extend(c_elems.into_iter().map(DeskElement::Surface));
            }
        }
        if !drew_client_cursor {
            if let Some(ref cbuf) = state.ptr_hud.cursor_buffer {
                let cx = ptr_x - state.ptr_hud.hotspot.x;
                let cy = ptr_y - state.ptr_hud.hotspot.y;
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    Point::<f64, Physical>::from((cx as f64, cy as f64)),
                    cbuf,
                    None,
                    None,
                    Some(state.ptr_hud.cursor_size),
                    Kind::Cursor,
                ) {
                    elements.push(DeskElement::Memory(elem));
                }
            }
        }

        let half_ripple = (RIPPLE_SIZE as f64) * 0.5;
        let ripple_size = Size::from((RIPPLE_SIZE, RIPPLE_SIZE));
        for ripple in state.ptr_hud.update_ripples() {
            if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                Point::<f64, Physical>::from((ripple.x - half_ripple, ripple.y - half_ripple)),
                &ripple.buffer,
                None,
                None,
                Some(ripple_size),
                Kind::Unspecified,
            ) {
                elements.push(DeskElement::Memory(elem));
            }
        }
    }

    // 2. Liquid-glass perimeter gradient overlay (shown ONLY when agent takes control)
    if state.agent_control.active {
        upload_pending_texture(
            renderer,
            &mut state.wallpaper.frame_pending,
            &mut state.wallpaper.frame_texture,
        );
        push_texture_element(
            &mut elements,
            &state.wallpaper.frame_texture,
            Point::<f64, Physical>::from((0.0, 0.0)),
        );
    }

    // 3. Layer-shell Overlay / Top layers
    let layer_map = layer_map_for_output(&state.output);
    let mut lower_layers = Vec::new();
    for layer in layer_map.layers().rev() {
        let Some(geo) = layer_map.layer_geometry(layer) else {
            continue;
        };
        if matches!(layer.layer(), Layer::Overlay | Layer::Top) {
            let l_elems: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = AsRenderElements::render_elements(
                layer,
                renderer,
                geo.loc.to_physical_precise_round(scale),
                scale,
                1.0,
            );
            elements.extend(l_elems.into_iter().map(DeskElement::Surface));
        } else {
            lower_layers.push((geo.loc, layer.clone()));
        }
    }
    drop(layer_map);

    // 3. Normal windows (top-to-bottom), each with popups, surface tree, and SSD titlebar/frame
    let space_windows: Vec<&Window> = state.space.elements().rev().collect();
    for win in space_windows {
        let Some(loc) = state.space.element_location(win) else {
            continue;
        };
        let geo = win.geometry();
        let render_loc = (loc - geo.loc).to_physical_precise_round(scale);
        let w_elems: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
            AsRenderElements::render_elements(win, renderer, render_loc, scale, 1.0);
        elements.extend(w_elems.into_iter().map(DeskElement::Surface));

        if let Some(mw) = state.windows.iter().find(|m| &m.window == win) {
            if mw.has_ssd && !mw.maximized && !mw.fullscreen {
                let (title, _) = DeskState::window_meta(mw);
                let activated = state.active_win_id == Some(mw.id);
                let ssd_buf = state.ssd.get_or_render(
                    mw.id,
                    geo.size,
                    &title,
                    activated,
                    mw.hovered_btn,
                    &state.ui.fonts,
                );
                let frame_pos = Point::<f64, Physical>::from((
                    (loc.x - SSD_BORDER) as f64,
                    (loc.y - SSD_TITLEBAR_HEIGHT) as f64,
                ));
                let frame_sz = Size::from((
                    geo.size.w.max(120) + SSD_BORDER * 2,
                    geo.size.h.max(40) + SSD_TITLEBAR_HEIGHT + SSD_BORDER,
                ));
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    frame_pos,
                    ssd_buf,
                    None,
                    None,
                    Some(frame_sz),
                    Kind::Unspecified,
                ) {
                    elements.push(DeskElement::Memory(elem));
                }
            }
        }
    }

    // 4. Layer-shell Bottom / Background layers
    for (loc, layer) in lower_layers {
        let l_elems: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = AsRenderElements::render_elements(
            &layer,
            renderer,
            loc.to_physical_precise_round(scale),
            scale,
            1.0,
        );
        elements.extend(l_elems.into_iter().map(DeskElement::Surface));
    }

    // 5. Pure-Rust Floating Dock (GPU texture)
    upload_pending_texture(renderer, &mut state.ui.dock_pending, &mut state.ui.dock_texture);
    push_texture_element(
        &mut elements,
        &state.ui.dock_texture,
        Point::<f64, Physical>::from((state.ui.dock_origin.x as f64, state.ui.dock_origin.y as f64)),
    );

    // 6. Pure-Rust App Grid (GPU texture) + GPU solid scrim
    if state.ui.grid_visible {
        upload_pending_texture(renderer, &mut state.ui.grid_pending, &mut state.ui.grid_texture);
        push_texture_element(&mut elements, &state.ui.grid_texture, Point::<f64, Physical>::from((0.0, 0.0)));
        elements.push(DeskElement::Solid(SolidColorRenderElement::from_buffer(
            &state.ui.scrim_buf,
            Point::<i32, Physical>::from((0, 0)),
            scale,
            1.0,
            Kind::Unspecified,
        )));
    }

    // 7. Background Wallpaper (GPU texture, or solid fallback)
    upload_pending_texture(
        renderer,
        &mut state.wallpaper.pending_upload,
        &mut state.wallpaper.texture,
    );
    if state.wallpaper.texture.is_some() {
        push_texture_element(&mut elements, &state.wallpaper.texture, Point::<f64, Physical>::from((0.0, 0.0)));
    } else {
        elements.push(DeskElement::Solid(SolidColorRenderElement::from_buffer(
            &state.wallpaper.fallback_buf,
            Point::<i32, Physical>::from((0, 0)),
            scale,
            1.0,
            Kind::Unspecified,
        )));
    }

    elements
}

fn render_pass_capture(
    backend: &mut HostBackend,
    state: &mut DeskState,
    phys_size: Size<i32, Physical>,
    damage: Rectangle<i32, Physical>,
    corner_cuts: &[Rectangle<i32, Physical>],
    include_cursor: bool,
    capture: bool,
) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error>> {
    let (renderer, mut framebuffer) = backend.bind()?;
    let elements = compose_elements(renderer, state, include_cursor);
    {
        let mut frame = renderer.render(&mut framebuffer, phys_size, Transform::Flipped180)?;
        frame.clear(Color32F::TRANSPARENT, &[damage])?;
        draw_render_elements(&mut frame, 1.0, &elements, &[damage])?;
        if !corner_cuts.is_empty() {
            frame.clear(Color32F::TRANSPARENT, corner_cuts)?;
        }
        let _ = frame.finish()?;
    }
    if capture {
        Ok(capture_framebuffer_rgba(renderer, &framebuffer, phys_size))
    } else {
        Ok(None)
    }
}

fn capture_framebuffer_rgba(
    renderer: &mut GlesRenderer,
    fb: &smithay::backend::renderer::gles::GlesTarget<'_>,
    phys_size: Size<i32, Physical>,
) -> Option<Vec<u8>> {
    let region = Rectangle::from_size((phys_size.w, phys_size.h).into());
    let mapping = renderer.copy_framebuffer(fb, region, Fourcc::Abgr8888).ok()?;
    let mapped_bytes = renderer.map_texture(&mapping).ok()?;
    let stride = (phys_size.w as usize) * 4;
    let h = phys_size.h as usize;
    if mapped_bytes.len() < stride * h {
        return None;
    }
    // Check orientation: GlesRenderer renders with Transform::Flipped180 into GL_BACK,
    // so screen row 0 lies at the bottom GL scanline (or top depending on driver); flip rows
    // cleanly if inverted. Wait: let's flip top-to-bottom from GL_BACK (row h-1 is screen top).
    let mut out = Vec::with_capacity(stride * h);
    for row in 0..h {
        let src_row = (h - 1 - row) * stride;
        out.extend_from_slice(&mapped_bytes[src_row..src_row + stride]);
    }
    Some(out)
}

/// Hand large freed buffers straight back to the system instead of keeping them.
fn limit_allocator_retention() {
    #[cfg(target_env = "gnu")]
    {
        unsafe extern "C" {
            fn mallopt(param: i32, value: i32) -> i32;
        }
        const M_MMAP_THRESHOLD: i32 = -3;
        unsafe {
            mallopt(M_MMAP_THRESHOLD, 128 * 1024);
        }
    }
}

/// Resolve the DRM render node backing the active EGL display so clients allocate
/// DMA-BUFs on the same GPU as the compositor's GLES renderer (critical on dual-GPU hosts).
fn renderer_render_node(egl_display: &EGLDisplay) -> Option<std::path::PathBuf> {
    if let Ok(dev) = EGLDevice::device_for_display(egl_display) {
        if let Ok(path) = dev.render_device_path() {
            if path.exists() {
                return Some(path);
            }
        }
        if let Ok(card_path) = dev.drm_device_path() {
            if let Some(card_name) = card_path.file_name().and_then(|s| s.to_str()) {
                let drm_dir = std::path::Path::new("/sys/class/drm")
                    .join(card_name)
                    .join("device/drm");
                if let Ok(entries) = std::fs::read_dir(drm_dir) {
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if name.starts_with("renderD") {
                            let cand = std::path::Path::new("/dev/dri").join(name);
                            if cand.exists() {
                                return Some(cand);
                            }
                        }
                    }
                }
            }
        }
    }

    let mesa_only = apps::MESA_ONLY.load(Ordering::SeqCst);
    let mut nodes: Vec<(u8, std::path::PathBuf)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with("renderD") {
                continue;
            }
            let dev_path = std::path::Path::new("/dev/dri").join(&name);
            if !dev_path.exists() {
                continue;
            }
            let vendor = std::fs::read_to_string(entry.path().join("device/vendor"))
                .unwrap_or_default()
                .trim()
                .to_string();
            let prio = if mesa_only && matches!(vendor.as_str(), "0x1002" | "0x8086") {
                0
            } else if vendor != "0x10de" {
                1
            } else {
                2
            };
            nodes.push((prio, dev_path));
        }
    }
    nodes.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    nodes.into_iter().next().map(|(_, p)| p)
}

/// On machines with an AMD or Intel GPU, load only the Mesa driver, which keeps
/// the NVIDIA libraries out of the desktop's memory. Apps are not affected.
/// `AMICE_DESK_GPU=all` turns this off.
fn prefer_mesa_driver() {
    const MESA: &str = "/usr/share/glvnd/egl_vendor.d/50_mesa.json";
    if std::env::var("AMICE_DESK_GPU").is_ok_and(|v| v.eq_ignore_ascii_case("all"))
        || std::env::var_os(apps::EGL_VENDOR_VAR).is_some()
        || !std::path::Path::new(MESA).exists()
    {
        return;
    }
    let has_mesa_gpu = std::fs::read_dir("/sys/class/drm").is_ok_and(|entries| {
        entries.flatten().any(|e| {
            e.file_name().to_string_lossy().starts_with("renderD")
                && std::fs::read_to_string(e.path().join("device/vendor"))
                    .is_ok_and(|v| matches!(v.trim(), "0x1002" | "0x8086"))
        })
    });
    if has_mesa_gpu {
        // SAFETY: called first thing in main, before any other thread exists.
        unsafe { std::env::set_var(apps::EGL_VENDOR_VAR, MESA) };
        apps::MESA_ONLY.store(true, Ordering::SeqCst);
    }
}

fn spawn_startup_cmd(cmd_str: &str, socket_name: &str) {
    let trimmed = cmd_str.trim();
    if trimmed.is_empty() || matches!(trimmed, "shell" | "amice" | "default" | "desktop") {
        return;
    }
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(trimmed);
    cmd.env("WAYLAND_DISPLAY", socket_name);
    cmd.env("XDG_SESSION_TYPE", "wayland");
    cmd.env("GDK_BACKEND", "wayland");
    cmd.env("QT_QPA_PLATFORM", "wayland");
    cmd.env("XDG_CURRENT_DESKTOP", "GNOME");
    cmd.env_remove("DISPLAY");
    apps::restore_gpu_env(&mut cmd);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::inherit());
    cmd.stderr(Stdio::inherit());
    let _ = cmd.spawn();
}

#[derive(Default)]
struct HostInputGate {
    held_keys: HashSet<u32>,
    held_buttons: HashSet<u32>,
}

impl HostInputGate {
    fn allow_code(held: &mut HashSet<u32>, code: u32, pressed: bool, agent_controlled: bool) -> bool {
        if !agent_controlled {
            if pressed {
                held.insert(code);
            } else {
                held.remove(&code);
            }
            true
        } else if !pressed {
            held.remove(&code)
        } else {
            false
        }
    }

    fn dispatch(&mut self, event: HostEvent, state: &mut DeskState) {
        match event {
            HostEvent::Resized { width, height } => {
                state.resize_output(width, height);
            }
            HostEvent::CloseRequested => {
                RUNNING.store(false, Ordering::SeqCst);
            }
            HostEvent::Redraw | HostEvent::Focus => {
                state.needs_redraw = true;
            }
            HostEvent::Keyboard {
                keycode,
                state: key_state,
                time_msec,
            } => {
                let restricted = state.is_agent_controlled();
                if Self::allow_code(
                    &mut self.held_keys,
                    keycode.raw(),
                    key_state == KeyState::Pressed,
                    restricted,
                ) {
                    state.handle_physical_key(keycode, key_state, time_msec);
                }
            }
            HostEvent::PointerMotion { loc, time_msec } => {
                if !state.is_agent_controlled() {
                    state.handle_pointer_motion_abs(loc, time_msec);
                }
            }
            HostEvent::PointerButton {
                button,
                state: btn_state,
                time_msec,
            } => {
                let restricted = state.is_agent_controlled();
                if Self::allow_code(
                    &mut self.held_buttons,
                    button,
                    btn_state == ButtonState::Pressed,
                    restricted,
                ) {
                    state.handle_pointer_button(button, btn_state, time_msec);
                }
            }
            HostEvent::PointerAxis {
                dx,
                dy,
                discrete_x,
                discrete_y,
                source,
                time_msec,
            } => {
                if !state.is_agent_controlled() {
                    state.handle_pointer_axis(dx, dy, discrete_x, discrete_y, source, time_msec);
                }
            }
        }
    }
}

/// `amice desk ...`: must run before any thread is started (see `prefer_mesa_driver`).
pub fn run(argv: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    limit_allocator_retention();
    prefer_mesa_driver();
    let args = match parse_args(argv) {
        Ok(a) => a,
        Err(code) => std::process::exit(code),
    };

    let (listener, socket_name) = bind_listening_socket(args.socket.as_deref())?;
    let mut display: Display<DeskState> = Display::new()?;
    let dh = display.handle();

    let mut state = DeskState::new(&dh, socket_name.clone(), args.width, args.height);
    let mut ctl = ctl::CtlServer::bind(&socket_name);

    let mut backend = HostBackend::connect_and_open(
        args.width,
        args.height,
        "amice Desktop",
        "amice-desk",
        state.ptr_hud.cursor_buffer.is_some(),
    )?;

    {
        let render_node = renderer_render_node(backend.egl_display());
        let renderer = backend.renderer();
        let formats = renderer.dmabuf_formats();
        let global = if let Some(md) = render_node.and_then(|p| std::fs::metadata(p).ok()) {
            use std::os::unix::fs::MetadataExt;
            DmabufFeedbackBuilder::new(md.rdev(), formats.clone())
                .build()
                .ok()
                .map(|fb| state.dmabuf_state.create_global_with_default_feedback::<DeskState>(&dh, &fb))
        } else {
            None
        };
        state.dmabuf_global =
            Some(global.unwrap_or_else(|| state.dmabuf_state.create_global::<DeskState>(&dh, formats)));
    }

    let start_time = Instant::now();
    let mut last_draw = Instant::now();
    let mut trimmed_initial_heap = false;

    if let Some(ref startup) = args.startup_cmd {
        spawn_startup_cmd(startup, &socket_name);
    }
    install_signal_handlers();
    println!(
        "AMICE_DESK_READY socket={socket_name} size={}x{} radius={}",
        args.width, args.height, args.corner_radius
    );
    let _ = std::io::stdout().flush();

    let mut input_gate = HostInputGate::default();

    while RUNNING.load(Ordering::SeqCst) {
        for event in backend.pump_events()? {
            input_gate.dispatch(event, &mut state);
        }

        while let Some(stream) = listener.accept()? {
            if let Err(e) = display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()))
            {
                eprintln!("amice-desk: rejected client: {e}");
            }
        }

        display.dispatch_clients(&mut state)?;
        if let Some(ref mut ctl_srv) = ctl {
            ctl_srv.poll(&mut state, &mut last_draw);
        }
        state.sync_external_state();

        let phys_size = backend.window_size();
        let damage = Rectangle::from_size(phys_size);
        let corner_cuts = corner_cut_rects(phys_size, args.corner_radius);

        // Offscreen/screencopy passes run before the visible swap pass so GlesRenderer::map_texture's
        // egl.make_current(EGL_NO_SURFACE) never leaves the swap surface unbound at submit().
        let want_ctl_no_cursor = ctl
            .as_ref()
            .is_some_and(|c| c.pending_screenshots.iter().any(|s| !s.include_cursor));
        if want_ctl_no_cursor {
            state.needs_redraw = true;
            if let Some(rgba) =
                render_pass_capture(&mut backend, &mut state, phys_size, damage, &corner_cuts, false, true)?
            {
                if let Some(ref mut ctl_srv) = ctl {
                    let mut keep = Vec::new();
                    for pend in ctl_srv.pending_screenshots.drain(..) {
                        if !pend.include_cursor {
                            ctl::write_screenshot_reply(pend, phys_size.w, phys_size.h, &rgba);
                        } else {
                            keep.push(pend);
                        }
                    }
                    ctl_srv.pending_screenshots = keep;
                }
            }
        }

        let want_ctl_cursor = ctl
            .as_ref()
            .is_some_and(|c| c.pending_screenshots.iter().any(|s| s.include_cursor));
        if want_ctl_cursor {
            state.needs_redraw = true;
            if let Some(rgba) =
                render_pass_capture(&mut backend, &mut state, phys_size, damage, &corner_cuts, true, true)?
            {
                if let Some(ref mut ctl_srv) = ctl {
                    for pend in ctl_srv.pending_screenshots.drain(..) {
                        ctl::write_screenshot_reply(pend, phys_size.w, phys_size.h, &rgba);
                    }
                }
            }
        }

        if !state.needs_redraw && state.ptr_hud.is_animating() && last_draw.elapsed().as_millis() >= 16 {
            state.needs_redraw = true;
        }

        // Redraw only on change and wait on host/client/ctl fds to keep idle CPU near zero.
        // Capture passes rebind the surface above, so they must be followed by a visible pass.
        if !state.needs_redraw {
            display.flush_clients()?;
            let idle_ms = if last_draw.elapsed().as_millis() > 500 {
                100
            } else {
                16
            };
            backend.wait_idle(
                display.as_fd().as_raw_fd(),
                listener.as_raw_fd(),
                ctl.as_ref().map(|c| c.raw_fd()),
                idle_ms,
            )?;
            continue;
        }
        state.needs_redraw = false;
        last_draw = Instant::now();

        // Main visible frame pass (leaves egl_surface bound as current before backend.submit)
        let _ = render_pass_capture(&mut backend, &mut state, phys_size, damage, &corner_cuts, true, false)?;

        let now_ms = start_time.elapsed().as_millis() as u32;
        send_frame_callbacks(&state, now_ms);
        display.flush_clients()?;
        backend.submit(Some(&[damage]))?;

        if !trimmed_initial_heap {
            trimmed_initial_heap = true;
            #[cfg(target_env = "gnu")]
            {
                unsafe extern "C" {
                    fn malloc_trim(pad: usize) -> i32;
                }
                unsafe {
                    malloc_trim(0);
                }
            }
        }

        // Prevent empty busy-spin when active (~60-120Hz cadence)
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_input_gate_blocks_presses_during_agent_control_but_allows_held_releases() {
        let mut gate = HostInputGate::default();
        // User presses key 30 in normal mode
        assert!(HostInputGate::allow_code(&mut gate.held_keys, 30, true, false));
        // Agent takes control -> new presses are blocked, unknown releases are blocked,
        // but releasing pre-held key 30 succeeds once (never stuck)
        assert!(!HostInputGate::allow_code(&mut gate.held_keys, 31, true, true));
        assert!(!HostInputGate::allow_code(&mut gate.held_keys, 31, false, true));
        assert!(HostInputGate::allow_code(&mut gate.held_keys, 30, false, true));
        assert!(!HostInputGate::allow_code(&mut gate.held_keys, 30, false, true));
    }
}
