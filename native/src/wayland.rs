use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use memmap2::MmapMut;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_keyboard::{KeyState, KeymapFormat},
    wl_output::{self, WlOutput},
    wl_pointer::{Axis, AxisSource, ButtonState},
    wl_registry::{self, WlRegistry},
    wl_seat::WlSeat,
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self, State as ToplevelState, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, Flags as ScreencopyFlags, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

use crate::paths::runtime_dir;

pub type Rgb = [u8; 3];

#[derive(Clone, Debug)]
pub struct RgbFrame {
    pub width: u32,
    pub height: u32,
    /// Packed RGB888 bytes (`width * height * 3`).
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToplevelOutput {
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToplevelInfo {
    pub id: i32,
    pub app_id: String,
    pub title: String,
    pub maximized: bool,
    pub minimized: bool,
    pub activated: bool,
    pub fullscreen: bool,
    pub parent_id: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToplevelSnapshot {
    pub ok: bool,
    pub supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub affected_ids: Option<Vec<i32>>,
    pub outputs: Vec<ToplevelOutput>,
    pub windows: Vec<ToplevelInfo>,
}

struct TrackedOutput {
    proxy: WlOutput,
    width: i32,
    height: i32,
}

struct TrackedToplevel {
    id: i32,
    handle: ZwlrForeignToplevelHandleV1,
    app_id: String,
    title: String,
    maximized: bool,
    minimized: bool,
    activated: bool,
    fullscreen: bool,
    closed: bool,
    parent_handle: Option<ZwlrForeignToplevelHandleV1>,
}

#[derive(Default)]
struct ShmOffer {
    format: Option<wl_shm::Format>,
    width: u32,
    height: u32,
    stride: u32,
}

struct WaylandState {
    seat: Option<WlSeat>,
    shm: Option<WlShm>,
    toplevel_mgr: Option<ZwlrForeignToplevelManagerV1>,
    pointer_mgr: Option<ZwlrVirtualPointerManagerV1>,
    keyboard_mgr: Option<ZwpVirtualKeyboardManagerV1>,
    screencopy_mgr: Option<ZwlrScreencopyManagerV1>,
    outputs: Vec<TrackedOutput>,
    toplevels: Vec<TrackedToplevel>,
    next_id: i32,
    // Screencopy state
    shm_offer: Option<ShmOffer>,
    shm_fallback: Option<ShmOffer>,
    buffer_done: bool,
    copy_sent: bool,
    y_invert: bool,
    frame_ready: bool,
    frame_failed: bool,
    mmap_buf: Option<MmapMut>,
    shm_pool: Option<WlShmPool>,
    shm_buffer: Option<WlBuffer>,
    frame_proxy: Option<ZwlrScreencopyFrameV1>,
    frame_version: u32,
}

impl WaylandState {
    fn new() -> Self {
        Self {
            seat: None,
            shm: None,
            toplevel_mgr: None,
            pointer_mgr: None,
            keyboard_mgr: None,
            screencopy_mgr: None,
            outputs: Vec::new(),
            toplevels: Vec::new(),
            next_id: 0,
            shm_offer: None,
            shm_fallback: None,
            buffer_done: false,
            copy_sent: false,
            y_invert: false,
            frame_ready: false,
            frame_failed: false,
            mmap_buf: None,
            shm_pool: None,
            shm_buffer: None,
            frame_proxy: None,
            frame_version: 1,
        }
    }

    fn try_copy_frame(&mut self, qh: &QueueHandle<Self>) {
        if self.copy_sent || self.frame_failed {
            return;
        }
        let Some(offer) = self.shm_offer.as_ref().or(self.shm_fallback.as_ref()) else {
            return;
        };
        let (Some(fmt), Some(shm), Some(frame)) = (offer.format, &self.shm, &self.frame_proxy) else {
            return;
        };
        let size = (offer.stride as usize) * (offer.height as usize);
        if size == 0 {
            self.frame_failed = true;
            return;
        }
        let Ok(fd) = nix::sys::memfd::memfd_create(
            c"amice-screencopy",
            nix::sys::memfd::MFdFlags::MFD_CLOEXEC,
        ) else {
            self.frame_failed = true;
            return;
        };
        if nix::unistd::ftruncate(&fd, size as i64).is_err() {
            self.frame_failed = true;
            return;
        }
        let Ok(mmap) = (unsafe { MmapMut::map_mut(&fd) }) else {
            self.frame_failed = true;
            return;
        };
        let pool = shm.create_pool(fd.as_fd(), size as i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            offer.width as i32,
            offer.height as i32,
            offer.stride as i32,
            fmt,
            qh,
            (),
        );
        frame.copy(&buffer);
        self.mmap_buf = Some(mmap);
        self.shm_pool = Some(pool);
        self.shm_buffer = Some(buffer);
        self.copy_sent = true;
    }
}

impl Dispatch<WlRegistry, ()> for WaylandState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_seat" if state.seat.is_none() => {
                    let s = registry.bind::<WlSeat, _, _>(name, version.min(5), qh, ());
                    state.seat = Some(s);
                }
                "wl_shm" if state.shm.is_none() => {
                    let shm = registry.bind::<WlShm, _, _>(name, 1, qh, ());
                    state.shm = Some(shm);
                }
                "wl_output" => {
                    let out = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, ());
                    state.outputs.push(TrackedOutput {
                        proxy: out,
                        width: 0,
                        height: 0,
                    });
                }
                "zwlr_foreign_toplevel_manager_v1" if state.toplevel_mgr.is_none() => {
                    let mgr = registry.bind::<ZwlrForeignToplevelManagerV1, _, _>(
                        name,
                        version.min(3),
                        qh,
                        (),
                    );
                    state.toplevel_mgr = Some(mgr);
                }
                "zwlr_virtual_pointer_manager_v1" if state.pointer_mgr.is_none() => {
                    let mgr = registry.bind::<ZwlrVirtualPointerManagerV1, _, _>(
                        name,
                        version.min(2),
                        qh,
                        (),
                    );
                    state.pointer_mgr = Some(mgr);
                }
                "zwp_virtual_keyboard_manager_v1" if state.keyboard_mgr.is_none() => {
                    let mgr = registry.bind::<ZwpVirtualKeyboardManagerV1, _, _>(name, 1, qh, ());
                    state.keyboard_mgr = Some(mgr);
                }
                "zwlr_screencopy_manager_v1" if state.screencopy_mgr.is_none() => {
                    let ver = version.min(3);
                    state.frame_version = ver;
                    let mgr = registry.bind::<ZwlrScreencopyManagerV1, _, _>(name, ver, qh, ());
                    state.screencopy_mgr = Some(mgr);
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlOutput, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Mode {
            flags: WEnum::Value(flags),
            width,
            height,
            ..
        } = event
        {
            if flags.contains(wl_output::Mode::Current) {
                if let Some(out) = state.outputs.iter_mut().find(|o| &o.proxy == proxy) {
                    out.width = width;
                    out.height = height;
                }
            }
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = event {
            let id = state.next_id;
            state.next_id += 1;
            state.toplevels.push(TrackedToplevel {
                id,
                handle: toplevel,
                app_id: String::new(),
                title: String::new(),
                maximized: false,
                minimized: false,
                activated: false,
                fullscreen: false,
                closed: false,
                parent_handle: None,
            });
        }
    }

    wayland_client::event_created_child!(WaylandState, ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ())
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(item) = state.toplevels.iter_mut().find(|t| &t.handle == proxy) else {
            return;
        };
        match event {
            zwlr_foreign_toplevel_handle_v1::Event::Title { title } => {
                item.title = title;
            }
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                item.app_id = app_id;
            }
            zwlr_foreign_toplevel_handle_v1::Event::State { state: raw } => {
                item.maximized = false;
                item.minimized = false;
                item.activated = false;
                item.fullscreen = false;
                for chunk in raw.chunks_exact(4) {
                    let val = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    if val == ToplevelState::Maximized as u32 {
                        item.maximized = true;
                    } else if val == ToplevelState::Minimized as u32 {
                        item.minimized = true;
                    } else if val == ToplevelState::Activated as u32 {
                        item.activated = true;
                    } else if val == ToplevelState::Fullscreen as u32 {
                        item.fullscreen = true;
                    }
                }
            }
            zwlr_foreign_toplevel_handle_v1::Event::Closed => {
                item.closed = true;
            }
            zwlr_foreign_toplevel_handle_v1::Event::Parent { parent } => {
                item.parent_handle = parent;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format: WEnum::Value(fmt),
                width,
                height,
                stride,
            } => {
                let offer = ShmOffer {
                    format: Some(fmt),
                    width,
                    height,
                    stride,
                };
                match fmt {
                    wl_shm::Format::Argb8888
                    | wl_shm::Format::Xrgb8888
                    | wl_shm::Format::Abgr8888
                    | wl_shm::Format::Xbgr8888 => {
                        state.shm_offer = Some(offer);
                    }
                    _ => {
                        state.shm_fallback = Some(offer);
                    }
                }
                if state.frame_version < 3 {
                    state.try_copy_frame(qh);
                }
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => {
                state.buffer_done = true;
                state.try_copy_frame(qh);
            }
            zwlr_screencopy_frame_v1::Event::Flags {
                flags: WEnum::Value(f),
            } => {
                state.y_invert = f.contains(ScreencopyFlags::YInvert);
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => {
                state.frame_ready = true;
            }
            zwlr_screencopy_frame_v1::Event::Failed => {
                state.frame_failed = true;
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(WaylandState: ignore WlSeat);
wayland_client::delegate_noop!(WaylandState: ignore WlShm);
wayland_client::delegate_noop!(WaylandState: ignore WlShmPool);
wayland_client::delegate_noop!(WaylandState: ignore WlBuffer);
wayland_client::delegate_noop!(WaylandState: ignore ZwlrVirtualPointerManagerV1);
wayland_client::delegate_noop!(WaylandState: ignore ZwlrVirtualPointerV1);
wayland_client::delegate_noop!(WaylandState: ignore ZwpVirtualKeyboardManagerV1);
wayland_client::delegate_noop!(WaylandState: ignore ZwpVirtualKeyboardV1);
wayland_client::delegate_noop!(WaylandState: ignore ZwlrScreencopyManagerV1);

fn connect_wayland(wayland_socket: Option<&str>) -> Result<(Connection, EventQueue<WaylandState>, WaylandState), String> {
    let sock_name = wayland_socket
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| std::env::var("WAYLAND_DISPLAY").ok().filter(|s| !s.is_empty()))
        .ok_or_else(|| "No active WAYLAND_DISPLAY socket".to_string())?;

    let sock_path = if sock_name.starts_with('/') {
        std::path::PathBuf::from(&sock_name)
    } else {
        runtime_dir().join(&sock_name)
    };
    let stream = UnixStream::connect(&sock_path)
        .map_err(|e| format!("Cannot connect to Wayland socket {}: {e}", sock_path.display()))?;
    let conn = Connection::from_socket(stream)
        .map_err(|e| format!("Wayland handshake failed: {e}"))?;
    let mut eq = conn.new_event_queue::<WaylandState>();
    let qh = eq.handle();
    let display = conn.display();
    let _registry = display.get_registry(&qh, ());
    let mut state = WaylandState::new();

    eq.roundtrip(&mut state)
        .map_err(|e| format!("Wayland initial roundtrip failed: {e}"))?;
    eq.roundtrip(&mut state)
        .map_err(|e| format!("Wayland metadata roundtrip failed: {e}"))?;

    Ok((conn, eq, state))
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

fn matches_selector(item: &TrackedToplevel, selector: &str) -> bool {
    if selector.is_empty() {
        return item.activated;
    }
    if selector == "all" {
        return true;
    }
    if let Some(rest) = selector.strip_prefix("id:") {
        if let Ok(target_id) = rest.parse::<i32>() {
            return item.id == target_id;
        }
        return false;
    }
    if let Some(rest) = selector.strip_prefix("app_id:") {
        return contains_ci(&item.app_id, rest);
    }
    if let Some(rest) = selector.strip_prefix("title:") {
        return contains_ci(&item.title, rest);
    }
    if let Ok(num_id) = selector.parse::<i32>() {
        if item.id == num_id {
            return true;
        }
    }
    contains_ci(&item.app_id, selector) || contains_ci(&item.title, selector)
}

fn build_snapshot(
    state: &WaylandState,
    action: Option<&str>,
    affected_ids: Option<Vec<i32>>,
    ok: bool,
    err: Option<String>,
) -> ToplevelSnapshot {
    let outputs = state
        .outputs
        .iter()
        .map(|o| ToplevelOutput {
            width: o.width,
            height: o.height,
        })
        .collect();

    let mut windows = Vec::new();
    for item in &state.toplevels {
        if item.closed {
            continue;
        }
        let parent_id = item
            .parent_handle
            .as_ref()
            .and_then(|ph| {
                state
                    .toplevels
                    .iter()
                    .find(|t| !t.closed && &t.handle == ph)
                    .map(|t| t.id)
            })
            .unwrap_or(-1);
        windows.push(ToplevelInfo {
            id: item.id,
            app_id: item.app_id.clone(),
            title: item.title.clone(),
            maximized: item.maximized,
            minimized: item.minimized,
            activated: item.activated,
            fullscreen: item.fullscreen,
            parent_id,
        });
    }

    ToplevelSnapshot {
        ok,
        supported: true,
        action: action.map(ToString::to_string),
        error: err,
        affected_ids,
        outputs,
        windows,
    }
}

pub fn toplevel_ctl(action: &str, selector: &str, wayland_socket: Option<&str>) -> ToplevelSnapshot {
    let (_, mut eq, mut state) = match connect_wayland(wayland_socket) {
        Ok(v) => v,
        Err(e) => {
            return ToplevelSnapshot {
                ok: false,
                supported: false,
                action: Some(action.to_string()),
                error: Some(e),
                affected_ids: None,
                outputs: Vec::new(),
                windows: Vec::new(),
            };
        }
    };

    if state.toplevel_mgr.is_none() {
        let mut snap = build_snapshot(
            &state,
            Some(action),
            None,
            false,
            Some("Compositor does not expose zwlr_foreign_toplevel_manager_v1".to_string()),
        );
        snap.supported = false;
        return snap;
    }

    if action == "list" {
        return build_snapshot(&state, Some("list"), None, true, None);
    }

    let is_min_all = action == "minimize_all" || action == "minimize-all";
    let match_sel = if is_min_all { "all" } else { selector };
    let mut affected = Vec::new();

    for item in &state.toplevels {
        if item.closed || !matches_selector(item, match_sel) {
            continue;
        }
        match action {
            "minimize" | "minimize_all" | "minimize-all" => item.handle.set_minimized(),
            "unminimize" => {
                item.handle.unset_minimized();
                if let Some(seat) = &state.seat {
                    item.handle.activate(seat);
                }
            }
            "maximize" => {
                item.handle.unset_minimized();
                item.handle.set_maximized();
                if let Some(seat) = &state.seat {
                    item.handle.activate(seat);
                }
            }
            "unmaximize" => {
                item.handle.unset_minimized();
                item.handle.unset_maximized();
                if let Some(seat) = &state.seat {
                    item.handle.activate(seat);
                }
            }
            "restore" => {
                item.handle.unset_minimized();
                item.handle.unset_maximized();
                item.handle.unset_fullscreen();
                if let Some(seat) = &state.seat {
                    item.handle.activate(seat);
                }
            }
            "fullscreen" => {
                item.handle.unset_minimized();
                item.handle.set_fullscreen(None);
                if let Some(seat) = &state.seat {
                    item.handle.activate(seat);
                }
            }
            "unfullscreen" => {
                item.handle.unset_fullscreen();
            }
            "focus" | "activate" => {
                item.handle.unset_minimized();
                if let Some(seat) = &state.seat {
                    item.handle.activate(seat);
                }
            }
            "close" => item.handle.close(),
            _ => {
                return build_snapshot(&state, Some(action), None, false, Some("Unknown action".to_string()));
            }
        }
        affected.push(item.id);
        if !is_min_all && match_sel != "all" {
            break;
        }
    }

    if affected.is_empty() && !is_min_all {
        return build_snapshot(
            &state,
            Some(action),
            Some(affected),
            false,
            Some("No matching window found".to_string()),
        );
    }

    let _ = eq.roundtrip(&mut state);
    std::thread::sleep(Duration::from_millis(40));
    let _ = eq.roundtrip(&mut state);

    build_snapshot(&state, Some(action), Some(affected), true, None)
}

fn millis_now() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_millis() & 0xffff_ffff) as u32)
        .unwrap_or(1)
}

fn button_code(name: &str) -> Result<u32, String> {
    match name.to_lowercase().as_str() {
        "left" => Ok(0x110),
        "right" => Ok(0x111),
        "middle" => Ok(0x112),
        other => Err(format!("Unknown mouse button '{other}'")),
    }
}

/// Last known virtual-pointer position, persisted so separate amice processes agree.
fn load_pointer_pos(out_w: i32, out_h: i32) -> (i32, i32) {
    if let Ok(raw) = std::fs::read_to_string(crate::paths::pointer_pos_file()) {
        let mut it = raw.split_whitespace().filter_map(|v| v.parse::<i32>().ok());
        if let (Some(x), Some(y)) = (it.next(), it.next()) {
            return (x.clamp(0, out_w), y.clamp(0, out_h));
        }
    }
    (out_w / 2, out_h / 2)
}

fn store_pointer_pos(x: i32, y: i32) {
    let _ = std::fs::write(crate::paths::pointer_pos_file(), format!("{x} {y}"));
}

/// Forget the remembered pointer position (called when a fresh display starts).
pub fn reset_pointer_pos() {
    let _ = std::fs::remove_file(crate::paths::pointer_pos_file());
}

fn smooth_pointer_enabled() -> bool {
    !std::env::var("AMICE_POINTER_SMOOTH")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
        .unwrap_or(false)
}

fn ease_in_out_cubic(t: f64) -> f64 {
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// Move the virtual pointer to `to`, easing from `from` so the cursor glides
/// instead of teleporting. Set AMICE_POINTER_SMOOTH=off for instant moves.
fn glide_pointer(
    vptr: &ZwlrVirtualPointerV1,
    conn: &Connection,
    from: (i32, i32),
    to: (i32, i32),
    out_w: i32,
    out_h: i32,
) {
    let send = |x: f64, y: f64| {
        vptr.motion_absolute(
            millis_now(),
            x.round().clamp(0.0, out_w as f64) as u32,
            y.round().clamp(0.0, out_h as f64) as u32,
            out_w as u32,
            out_h as u32,
        );
        vptr.frame();
        let _ = conn.flush();
    };
    let (fx, fy) = (from.0 as f64, from.1 as f64);
    let (tx, ty) = (to.0 as f64, to.1 as f64);
    let dist = ((tx - fx).powi(2) + (ty - fy).powi(2)).sqrt();
    if !smooth_pointer_enabled() || dist < 3.0 {
        send(tx, ty);
        return;
    }
    let duration_ms = (140.0 + dist * 0.5).clamp(140.0, 520.0);
    let frame_ms = 12.0;
    let steps = (duration_ms / frame_ms).ceil() as u32;
    for i in 1..=steps {
        let t = ease_in_out_cubic(i as f64 / steps as f64);
        send(fx + (tx - fx) * t, fy + (ty - fy) * t);
        if i < steps {
            std::thread::sleep(Duration::from_millis(frame_ms as u64));
        }
    }
}

pub fn pointer_move(x: i32, y: i32, wayland_socket: Option<&str>) -> Result<(), String> {
    let (conn, mut eq, mut state) = connect_wayland(wayland_socket)?;
    let mgr = state
        .pointer_mgr
        .as_ref()
        .ok_or_else(|| "Compositor does not support zwlr_virtual_pointer_manager_v1".to_string())?;
    let vptr = if mgr.version() >= 2 {
        mgr.create_virtual_pointer_with_output(
            state.seat.as_ref(),
            state.outputs.first().map(|o| &o.proxy),
            &eq.handle(),
            (),
        )
    } else {
        mgr.create_virtual_pointer(state.seat.as_ref(), &eq.handle(), ())
    };

    let out_w = state.outputs.first().map(|o| o.width).filter(|&w| w > 0).unwrap_or(1280);
    let out_h = state.outputs.first().map(|o| o.height).filter(|&h| h > 0).unwrap_or(720);
    let tx = x.clamp(0, out_w);
    let ty = y.clamp(0, out_h);

    let from = load_pointer_pos(out_w, out_h);
    glide_pointer(&vptr, &conn, from, (tx, ty), out_w, out_h);
    store_pointer_pos(tx, ty);
    let _ = eq.roundtrip(&mut state);
    vptr.destroy();
    let _ = eq.roundtrip(&mut state);
    Ok(())
}

pub fn pointer_click(
    button: &str,
    x: Option<i32>,
    y: Option<i32>,
    wayland_socket: Option<&str>,
) -> Result<(), String> {
    let code = button_code(button)?;
    let (conn, mut eq, mut state) = connect_wayland(wayland_socket)?;
    let mgr = state
        .pointer_mgr
        .as_ref()
        .ok_or_else(|| "Compositor does not support zwlr_virtual_pointer_manager_v1".to_string())?;
    let vptr = if mgr.version() >= 2 {
        mgr.create_virtual_pointer_with_output(
            state.seat.as_ref(),
            state.outputs.first().map(|o| &o.proxy),
            &eq.handle(),
            (),
        )
    } else {
        mgr.create_virtual_pointer(state.seat.as_ref(), &eq.handle(), ())
    };

    if let (Some(cx), Some(cy)) = (x, y) {
        let out_w = state.outputs.first().map(|o| o.width).filter(|&w| w > 0).unwrap_or(1280);
        let out_h = state.outputs.first().map(|o| o.height).filter(|&h| h > 0).unwrap_or(720);
        let to = (cx.clamp(0, out_w), cy.clamp(0, out_h));
        let from = load_pointer_pos(out_w, out_h);
        glide_pointer(&vptr, &conn, from, to, out_w, out_h);
        store_pointer_pos(to.0, to.1);
        // Let the cursor visibly settle on the target before pressing.
        let settle = if smooth_pointer_enabled() { 70 } else { 45 };
        std::thread::sleep(Duration::from_millis(settle));
    }

    let t0 = millis_now();
    vptr.button(t0, code, ButtonState::Pressed);
    vptr.frame();
    let _ = conn.flush();
    std::thread::sleep(Duration::from_millis(20));
    vptr.button(t0.wrapping_add(20), code, ButtonState::Released);
    vptr.frame();
    let _ = conn.flush();
    let _ = eq.roundtrip(&mut state);
    vptr.destroy();
    let _ = eq.roundtrip(&mut state);
    Ok(())
}

pub fn pointer_double_click(x: Option<i32>, y: Option<i32>, wayland_socket: Option<&str>) -> Result<(), String> {
    pointer_click("left", x, y, wayland_socket)?;
    std::thread::sleep(Duration::from_millis(80));
    pointer_click("left", None, None, wayland_socket)
}

pub fn pointer_scroll(dy: i32, dx: i32, wayland_socket: Option<&str>) -> Result<(), String> {
    let (conn, mut eq, mut state) = connect_wayland(wayland_socket)?;
    let mgr = state
        .pointer_mgr
        .as_ref()
        .ok_or_else(|| "Compositor does not support zwlr_virtual_pointer_manager_v1".to_string())?;
    let vptr = mgr.create_virtual_pointer(state.seat.as_ref(), &eq.handle(), ());
    let t = millis_now();
    vptr.axis_source(AxisSource::Wheel);
    if dy != 0 {
        vptr.axis_discrete(t, Axis::VerticalScroll, (dy as f64) * 15.0, dy);
    }
    if dx != 0 {
        vptr.axis_discrete(t, Axis::HorizontalScroll, (dx as f64) * 15.0, dx);
    }
    vptr.frame();
    let _ = conn.flush();
    let _ = eq.roundtrip(&mut state);
    vptr.destroy();
    let _ = eq.roundtrip(&mut state);
    Ok(())
}

fn named_keysym(name: &str) -> String {
    match name.to_lowercase().as_str() {
        "enter" | "return" => "Return".to_string(),
        "esc" | "escape" => "Escape".to_string(),
        "backspace" => "BackSpace".to_string(),
        "tab" => "Tab".to_string(),
        "space" => "space".to_string(),
        "up" => "Up".to_string(),
        "down" => "Down".to_string(),
        "left" => "Left".to_string(),
        "right" => "Right".to_string(),
        "delete" | "del" => "Delete".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "page_up" | "pageup" | "prior" => "Page_Up".to_string(),
        "page_down" | "pagedown" | "next" => "Page_Down".to_string(),
        _ if name.chars().count() == 1 => {
            let ch = name.chars().next().unwrap();
            char_keysym(ch)
        }
        _ => name.to_string(),
    }
}

fn char_keysym(ch: char) -> String {
    match ch {
        '\n' => "Return".to_string(),
        '\t' => "Tab".to_string(),
        ' ' => "space".to_string(),
        '!' => "exclam".to_string(),
        '"' => "quotedbl".to_string(),
        '#' => "numbersign".to_string(),
        '$' => "dollar".to_string(),
        '%' => "percent".to_string(),
        '&' => "ampersand".to_string(),
        '\'' => "apostrophe".to_string(),
        '(' => "parenleft".to_string(),
        ')' => "parenright".to_string(),
        '*' => "asterisk".to_string(),
        '+' => "plus".to_string(),
        ',' => "comma".to_string(),
        '-' => "minus".to_string(),
        '.' => "period".to_string(),
        '/' => "slash".to_string(),
        ':' => "colon".to_string(),
        ';' => "semicolon".to_string(),
        '<' => "less".to_string(),
        '=' => "equal".to_string(),
        '>' => "greater".to_string(),
        '?' => "question".to_string(),
        '@' => "at".to_string(),
        '[' => "bracketleft".to_string(),
        '\\' => "backslash".to_string(),
        ']' => "bracketright".to_string(),
        '^' => "asciicircum".to_string(),
        '_' => "underscore".to_string(),
        '`' => "grave".to_string(),
        '{' => "braceleft".to_string(),
        '|' => "bar".to_string(),
        '}' => "braceright".to_string(),
        '~' => "asciitilde".to_string(),
        c if c.is_ascii_alphanumeric() => c.to_string(),
        c => format!("U{:04X}", c as u32),
    }
}

fn build_xkb_keymap(keysyms: &[String]) -> (String, HashMap<String, u32>) {
    // Keycodes 9..=12 are reserved for Shift_L, Control_L, Alt_L, Super_L
    // Dynamic keysyms start at XKB keycode 13 -> evdev keycode (13 - 8) = 5
    let mut map: HashMap<String, u32> = HashMap::new();
    let mut keycode_defs = String::from(
        "    <MODS> = 9;\n    <MODC> = 10;\n    <MODA> = 11;\n    <MODM> = 12;\n",
    );
    let mut symbol_defs = String::from(
        "    key <MODS> { [ Shift_L ] };\n    modifier_map Shift { <MODS> };\n\
         key <MODC> { [ Control_L ] };\n    modifier_map Control { <MODC> };\n\
         key <MODA> { [ Alt_L ] };\n    modifier_map Mod1 { <MODA> };\n\
         key <MODM> { [ Super_L ] };\n    modifier_map Mod4 { <MODM> };\n",
    );

    let mut next_xkb: u32 = 13;
    for sym in keysyms {
        if map.contains_key(sym) {
            continue;
        }
        let xkb_code = next_xkb;
        next_xkb += 1;
        let evdev_code = xkb_code - 8;
        let idx = evdev_code;
        keycode_defs.push_str(&format!("    <K{idx}> = {xkb_code};\n"));
        symbol_defs.push_str(&format!("    key <K{idx}> {{ [ {sym} ] }};\n"));
        map.insert(sym.clone(), evdev_code);
    }
    let max_kc = (next_xkb.saturating_sub(1)).max(12);
    let keymap = format!(
        "xkb_keymap {{\n\
         xkb_keycodes \"(unnamed)\" {{\n    minimum = 8;\n    maximum = {max_kc};\n{keycode_defs}}};\n\
         xkb_types \"(unnamed)\" {{ include \"complete\" }};\n\
         xkb_compatibility \"(unnamed)\" {{ include \"complete\" }};\n\
         xkb_symbols \"(unnamed)\" {{\n{symbol_defs}}};\n\
         }};\n"
    );
    (keymap, map)
}

fn send_virtual_keys(keysyms: &[String], mods: &[&str], wayland_socket: Option<&str>) -> Result<(), String> {
    if keysyms.is_empty() {
        return Ok(());
    }
    let (conn, mut eq, mut state) = connect_wayland(wayland_socket)?;
    let mgr = state
        .keyboard_mgr
        .as_ref()
        .ok_or_else(|| "Compositor does not support zwp_virtual_keyboard_manager_v1".to_string())?;
    let seat = state
        .seat
        .as_ref()
        .ok_or_else(|| "Compositor does not expose wl_seat".to_string())?;

    let vkb: ZwpVirtualKeyboardV1 = mgr.create_virtual_keyboard(seat, &eq.handle(), ());
    let mut unique_syms: Vec<String> = Vec::new();
    for s in keysyms {
        if !unique_syms.contains(s) {
            unique_syms.push(s.clone());
        }
    }
    let (keymap_str, code_map) = build_xkb_keymap(&unique_syms);
    let bytes = keymap_str.as_bytes();
    let mut tmp_file: File = nix::sys::memfd::memfd_create(
        c"amice-keymap",
        nix::sys::memfd::MFdFlags::MFD_CLOEXEC,
    )
    .map(File::from)
    .map_err(|e| format!("memfd failed: {e}"))?;
    tmp_file
        .write_all(bytes)
        .and_then(|_| tmp_file.write_all(&[0]))
        .map_err(|e| format!("keymap write failed: {e}"))?;

    vkb.keymap(
        KeymapFormat::XkbV1 as u32,
        tmp_file.as_fd(),
        (bytes.len() + 1) as u32,
    );
    let _ = eq.roundtrip(&mut state);

    let mut mod_mask: u32 = 0;
    for m in mods {
        match m.to_lowercase().as_str() {
            "shift" => mod_mask |= 0x01,
            "ctrl" | "control" => mod_mask |= 0x04,
            "alt" | "mod1" => mod_mask |= 0x08,
            "super" | "logo" | "win" | "mod4" => mod_mask |= 0x40,
            _ => {}
        }
    }
    if mod_mask != 0 {
        vkb.modifiers(mod_mask, 0, 0, 0);
        let _ = conn.flush();
        std::thread::sleep(Duration::from_millis(8));
    }

    let mut t = millis_now();
    for sym in keysyms {
        if let Some(&evdev_code) = code_map.get(sym) {
            vkb.key(t, evdev_code, KeyState::Pressed as u32);
            let _ = conn.flush();
            std::thread::sleep(Duration::from_millis(6));
            t = t.wrapping_add(6);
            vkb.key(t, evdev_code, KeyState::Released as u32);
            let _ = conn.flush();
            std::thread::sleep(Duration::from_millis(4));
            t = t.wrapping_add(4);
        }
    }

    if mod_mask != 0 {
        vkb.modifiers(0, 0, 0, 0);
        let _ = conn.flush();
    }
    let _ = eq.roundtrip(&mut state);
    vkb.destroy();
    let _ = eq.roundtrip(&mut state);
    Ok(())
}

pub fn keyboard_type_text(text: &str, wayland_socket: Option<&str>) -> Result<(), String> {
    crate::hud::emit_text(text);
    let syms: Vec<String> = text.chars().map(char_keysym).collect();
    send_virtual_keys(&syms, &[], wayland_socket)
}

pub fn keyboard_key_combo(combo: &str, wayland_socket: Option<&str>) -> Result<(), String> {
    let parts: Vec<&str> = combo.split('+').collect();
    if parts.is_empty() {
        return Ok(());
    }
    crate::hud::emit_combo(combo);
    let key = parts[parts.len() - 1].trim();
    let mods = &parts[..parts.len() - 1];
    let sym = named_keysym(key);
    send_virtual_keys(&[sym], mods, wayland_socket)
}

fn capture_screen_rgb_once(wayland_socket: Option<&str>, overlay_cursor: bool) -> Result<(RgbFrame, bool), String> {
    let (conn, mut eq, mut state) = connect_wayland(wayland_socket)?;
    let mgr = state
        .screencopy_mgr
        .clone()
        .ok_or_else(|| "Compositor does not support zwlr_screencopy_manager_v1".to_string())?;
    let output = state
        .outputs
        .first()
        .map(|o| o.proxy.clone())
        .ok_or_else(|| "No active wl_output available".to_string())?;

    let frame = mgr.capture_output(i32::from(overlay_cursor), &output, &eq.handle(), ());
    state.frame_proxy = Some(frame);

    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while !state.frame_ready && !state.frame_failed {
        let now = std::time::Instant::now();
        if now >= deadline {
            break;
        }
        let _ = conn.flush();
        if eq
            .dispatch_pending(&mut state)
            .map_err(|e| format!("Screencopy dispatch failed: {e}"))?
            > 0
        {
            continue;
        }
        if let Some(guard) = eq.prepare_read() {
            let rem_ms = (deadline - now).as_millis().clamp(1, 250) as u16;
            let mut fds = [nix::poll::PollFd::new(
                guard.connection_fd(),
                nix::poll::PollFlags::POLLIN,
            )];
            let poll_res = nix::poll::poll(&mut fds, nix::poll::PollTimeout::from(rem_ms));
            match poll_res {
                Ok(n) if n > 0 => {
                    let _ = guard.read();
                    eq.dispatch_pending(&mut state)
                        .map_err(|e| format!("Screencopy dispatch failed: {e}"))?;
                }
                Ok(_) => drop(guard),
                Err(nix::errno::Errno::EINTR) => drop(guard),
                Err(e) => {
                    drop(guard);
                    return Err(format!("Screencopy poll failed: {e}"));
                }
            }
        }
    }

    if let Some(f) = state.frame_proxy.take() {
        f.destroy();
    }
    if state.frame_failed {
        return Err("Compositor reported screencopy frame failed".to_string());
    }
    if !state.frame_ready {
        return Err("Screencopy timed out waiting for compositor frame".to_string());
    }

    let offer = state
        .shm_offer
        .as_ref()
        .or(state.shm_fallback.as_ref())
        .ok_or_else(|| "Missing SHM buffer specification".to_string())?;
    let mmap = state
        .mmap_buf
        .as_ref()
        .ok_or_else(|| "Missing captured pixel buffer".to_string())?;

    let w = offer.width as usize;
    let h = offer.height as usize;
    let stride = offer.stride as usize;
    let fmt = offer.format.unwrap_or(wl_shm::Format::Argb8888);
    let mut rgb = Vec::with_capacity(w * h * 3);

    for row_idx in 0..h {
        let src_row = if state.y_invert { h - 1 - row_idx } else { row_idx };
        let row_slice = &mmap[src_row * stride..src_row * stride + w * 4];
        for px in row_slice.chunks_exact(4) {
            match fmt {
                wl_shm::Format::Abgr8888 | wl_shm::Format::Xbgr8888 => {
                    rgb.push(px[0]);
                    rgb.push(px[1]);
                    rgb.push(px[2]);
                }
                _ => {
                    // Argb8888 / Xrgb8888 little-endian: [B, G, R, A/X]
                    rgb.push(px[2]);
                    rgb.push(px[1]);
                    rgb.push(px[0]);
                }
            }
        }
    }

    if let Some(buf) = state.shm_buffer.take() {
        buf.destroy();
    }
    if let Some(pool) = state.shm_pool.take() {
        pool.destroy();
    }
    let _ = eq.roundtrip(&mut state);

    Ok((
        RgbFrame {
            width: w as u32,
            height: h as u32,
            data: rgb,
        },
        false,
    ))
}

pub fn capture_screen_rgb(wayland_socket: Option<&str>) -> Result<RgbFrame, String> {
    capture_screen_rgb_opts(wayland_socket, false)
}

fn capture_screen_rgb_opts(wayland_socket: Option<&str>, overlay_cursor: bool) -> Result<RgbFrame, String> {
    match capture_screen_rgb_once(wayland_socket, overlay_cursor) {
        Ok((frame, _)) => Ok(frame),
        Err(err) if err.contains("frame failed") => {
            std::thread::sleep(Duration::from_millis(50));
            capture_screen_rgb_once(wayland_socket, overlay_cursor).map(|(frame, _)| frame)
        }
        Err(err) => Err(err),
    }
}

pub fn capture_png_file(path: &std::path::Path, wayland_socket: Option<&str>) -> Result<u64, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
    }
    // Screenshots include the amice pointer so you can see where it is.
    let with_cursor = !std::env::var("AMICE_SCREENSHOT_CURSOR")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
        .unwrap_or(false);
    let frame = capture_screen_rgb_opts(wayland_socket, with_cursor)?;
    let file = File::create(path).map_err(|e| format!("create screenshot failed: {e}"))?;
    let w = std::io::BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, frame.width, frame.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| format!("PNG header failed: {e}"))?;
    writer
        .write_image_data(&frame.data)
        .map_err(|e| format!("PNG write failed: {e}"))?;
    drop(writer);
    std::fs::metadata(path)
        .map(|m| m.len())
        .map_err(|e| format!("stat failed: {e}"))
}

// =========================================================================
// Native In-Memory RGB Color & Layout Detection (zero PIL/grim overhead)
// =========================================================================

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

fn cluster_pixels(pixels: &[Rgb], step: u8, merge_dist: i64, max_colors: usize) -> Vec<(Rgb, usize)> {
    if pixels.is_empty() {
        return Vec::new();
    }
    let s = step.max(1);
    let mut buckets: HashMap<(u8, u8, u8), (u64, u64, u64, usize)> = HashMap::new();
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
    raw.sort_by(|a, b| b.1.cmp(&a.1));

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
    merged.sort_by(|a, b| b.1.cmp(&a.1));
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
    let cw = (full_w + step_x - 1) / step_x;
    let ch = (full_h + step_y - 1) / step_y;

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
    elements: &mut Vec<Value>,
    window_bbox: Option<&[i32]>,
    wayland_socket: Option<&str>,
    cdp_layout: Option<&Value>,
) -> Value {
    let frame = capture_screen_rgb(wayland_socket).ok();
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
