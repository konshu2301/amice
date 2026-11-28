//! wlroots & misc Wayland extension protocols needed by amice controls & standard tools:
//! - zwlr_foreign_toplevel_manager_v1 (window listing & focus/min/max/fullscreen/close)
//! - zwlr_screencopy_manager_v1 (framebuffer capture into wl_shm buffers)
//! - zwlr_virtual_pointer_manager_v1 (agent/synthetic pointer input)
//! - zwp_virtual_keyboard_manager_v1 (agent/synthetic keyboard input across clients & shell)

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use smithay::backend::input::{AxisSource, ButtonState};
use smithay::reexports::rustix;
use smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::{
    zwp_virtual_keyboard_manager_v1::{self, ZwpVirtualKeyboardManagerV1},
    zwp_virtual_keyboard_v1::{self, ZwpVirtualKeyboardV1},
};
use smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::{
    zwlr_foreign_toplevel_handle_v1::{self, State as ToplevelState, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self, Flags as ScreencopyFlags, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
};
use smithay::reexports::wayland_protocols_wlr::virtual_pointer::v1::server::{
    zwlr_virtual_pointer_manager_v1::{self, ZwlrVirtualPointerManagerV1},
    zwlr_virtual_pointer_v1::{self, ZwlrVirtualPointerV1},
};
use smithay::reexports::wayland_server::{
    backend::{ClientId, GlobalId},
    protocol::{
        wl_buffer::WlBuffer,
        wl_keyboard::{KeyState as WlKeyState, KeymapFormat as WlKeymapFormat},
        wl_pointer::{Axis as WlAxis, AxisSource as WlAxisSource, ButtonState as WlButtonState},
        wl_shm,
    },
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
};
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shm::{with_buffer_contents_mut, BufferData};
use xkbcommon::xkb;

use crate::desk::state::DeskState;

// =========================================================================
// 1. zwlr_foreign_toplevel_manager_v1
// =========================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToplevelSnapshot {
    pub id: u64,
    pub title: String,
    pub app_id: String,
    pub maximized: bool,
    pub minimized: bool,
    pub activated: bool,
    pub fullscreen: bool,
}

pub struct ForeignToplevelManagerState {
    _global: GlobalId,
    managers: Vec<ZwlrForeignToplevelManagerV1>,
    /// win_id -> list of client handle proxies (one per active manager)
    handles: HashMap<u64, Vec<ZwlrForeignToplevelHandleV1>>,
    last_snapshots: HashMap<u64, ToplevelSnapshot>,
}

#[derive(Debug, Clone)]
pub struct ForeignToplevelHandleData {
    pub win_id: u64,
}

impl ForeignToplevelManagerState {
    pub fn new(dh: &DisplayHandle) -> Self {
        let global = dh.create_global::<DeskState, ZwlrForeignToplevelManagerV1, ()>(3, ());
        Self {
            _global: global,
            managers: Vec::new(),
            handles: HashMap::new(),
            last_snapshots: HashMap::new(),
        }
    }

    pub fn sync_windows(&mut self, dh: &DisplayHandle, output: &smithay::output::Output, current: &[ToplevelSnapshot]) {
        self.managers.retain(|m| m.is_alive());
        let current_ids: HashMap<u64, &ToplevelSnapshot> = current.iter().map(|s| (s.id, s)).collect();

        // Remove closed windows
        let closed_ids: Vec<u64> = self
            .last_snapshots
            .keys()
            .filter(|id| !current_ids.contains_key(id))
            .copied()
            .collect();
        for cid in closed_ids {
            self.last_snapshots.remove(&cid);
            if let Some(list) = self.handles.remove(&cid) {
                for h in list {
                    if h.is_alive() {
                        h.closed();
                    }
                }
            }
        }

        // Create or update existing windows
        for snap in current {
            let prev = self.last_snapshots.get(&snap.id);
            if prev.is_none() {
                let mut created = Vec::new();
                for mgr in &self.managers {
                    if let Ok(client) = dh.get_client(mgr.id()) {
                        if let Ok(handle) = client.create_resource::<ZwlrForeignToplevelHandleV1, _, DeskState>(
                            dh,
                            mgr.version(),
                            ForeignToplevelHandleData { win_id: snap.id },
                        ) {
                            mgr.toplevel(&handle);
                            send_all_handle_events(&handle, snap, &client, output);
                            created.push(handle);
                        }
                    }
                }
                self.handles.insert(snap.id, created);
                self.last_snapshots.insert(snap.id, snap.clone());
            } else if let Some(prev_snap) = prev {
                if prev_snap != snap {
                    if let Some(list) = self.handles.get_mut(&snap.id) {
                        list.retain(|h| h.is_alive());
                        for h in list.iter() {
                            if prev_snap.title != snap.title {
                                h.title(snap.title.clone());
                            }
                            if prev_snap.app_id != snap.app_id {
                                h.app_id(snap.app_id.clone());
                            }
                            if prev_snap.maximized != snap.maximized
                                || prev_snap.minimized != snap.minimized
                                || prev_snap.activated != snap.activated
                                || prev_snap.fullscreen != snap.fullscreen
                            {
                                h.state(encode_toplevel_states(snap));
                            }
                            h.done();
                        }
                    }
                    self.last_snapshots.insert(snap.id, snap.clone());
                }
            }
        }
    }
}

fn encode_toplevel_states(snap: &ToplevelSnapshot) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut push = |st: ToplevelState| {
        bytes.extend_from_slice(&(st as u32).to_ne_bytes());
    };
    if snap.maximized {
        push(ToplevelState::Maximized);
    }
    if snap.minimized {
        push(ToplevelState::Minimized);
    }
    if snap.activated {
        push(ToplevelState::Activated);
    }
    if snap.fullscreen {
        push(ToplevelState::Fullscreen);
    }
    bytes
}

fn send_all_handle_events(
    handle: &ZwlrForeignToplevelHandleV1,
    snap: &ToplevelSnapshot,
    client: &Client,
    output: &smithay::output::Output,
) {
    handle.title(snap.title.clone());
    handle.app_id(snap.app_id.clone());
    for wl_out in output.client_outputs(client) {
        handle.output_enter(&wl_out);
    }
    handle.state(encode_toplevel_states(snap));
    handle.done();
}

impl GlobalDispatch<ZwlrForeignToplevelManagerV1, (), DeskState> for ForeignToplevelManagerState {
    fn bind(
        state: &mut DeskState,
        dh: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, DeskState>,
    ) {
        let mgr = data_init.init(resource, ());
        let snapshots = state.toplevel_snapshots();
        let output = state.output.clone();
        for snap in &snapshots {
            if let Ok(handle) = client.create_resource::<ZwlrForeignToplevelHandleV1, _, DeskState>(
                dh,
                mgr.version(),
                ForeignToplevelHandleData { win_id: snap.id },
            ) {
                mgr.toplevel(&handle);
                send_all_handle_events(&handle, snap, client, &output);
                state
                    .foreign_toplevel
                    .handles
                    .entry(snap.id)
                    .or_default()
                    .push(handle);
            }
        }
        state.foreign_toplevel.managers.push(mgr);
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, (), DeskState> for ForeignToplevelManagerState {
    fn request(
        state: &mut DeskState,
        _client: &Client,
        resource: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, DeskState>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Request::Stop = request {
            resource.finished();
            state
                .foreign_toplevel
                .managers
                .retain(|m| m.id() != resource.id());
        }
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ForeignToplevelHandleData, DeskState>
    for ForeignToplevelManagerState
{
    fn request(
        state: &mut DeskState,
        _client: &Client,
        _resource: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        data: &ForeignToplevelHandleData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, DeskState>,
    ) {
        let id = data.win_id;
        match request {
            zwlr_foreign_toplevel_handle_v1::Request::SetMaximized => {
                state.engage_agent_control();
                state.set_window_maximized(id, true);
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetMaximized => {
                state.engage_agent_control();
                state.set_window_maximized(id, false);
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetMinimized => {
                state.engage_agent_control();
                state.set_window_minimized(id, true);
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetMinimized => {
                state.engage_agent_control();
                state.set_window_minimized(id, false);
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetFullscreen { .. } => {
                state.engage_agent_control();
                state.set_window_fullscreen(id, true);
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetFullscreen => {
                state.engage_agent_control();
                state.set_window_fullscreen(id, false);
            }
            zwlr_foreign_toplevel_handle_v1::Request::Activate { .. } => {
                state.engage_agent_control();
                state.focus_window(id);
            }
            zwlr_foreign_toplevel_handle_v1::Request::Close => {
                state.engage_agent_control();
                state.close_window(id);
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetRectangle { .. }
            | zwlr_foreign_toplevel_handle_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

// =========================================================================
// 2. zwlr_screencopy_manager_v1
// =========================================================================

pub struct ScreencopyState {
    _global: GlobalId,
    pub pending: Vec<PendingScreencopy>,
}

pub struct PendingScreencopy {
    pub frame: ZwlrScreencopyFrameV1,
    pub buffer: WlBuffer,
    pub region: Rectangle<i32, Logical>,
    pub overlay_cursor: bool,
    pub with_damage: bool,
}

#[derive(Debug, Clone)]
pub struct ScreencopyFrameData {
    inner: Arc<Mutex<ScreencopyFrameMeta>>,
}

#[derive(Debug, Clone)]
struct ScreencopyFrameMeta {
    region: Rectangle<i32, Logical>,
    overlay_cursor: bool,
    consumed: bool,
}

impl ScreencopyState {
    pub fn new(dh: &DisplayHandle) -> Self {
        let global = dh.create_global::<DeskState, ZwlrScreencopyManagerV1, ()>(3, ());
        Self {
            _global: global,
            pending: Vec::new(),
        }
    }

    pub fn has_pending_cursorless(&self) -> bool {
        self.pending.iter().any(|p| !p.overlay_cursor)
    }

    pub fn has_pending_with_cursor(&self) -> bool {
        self.pending.iter().any(|p| p.overlay_cursor)
    }

    pub fn fulfill_copies(
        &mut self,
        cursor_overlay: bool,
        out_w: i32,
        out_h: i32,
        rgba_top_down: &[u8],
    ) {
        let mut remaining = Vec::new();
        for item in self.pending.drain(..) {
            if item.overlay_cursor != cursor_overlay {
                remaining.push(item);
                continue;
            }
            if !item.frame.is_alive() {
                continue;
            }
            let ok = write_framebuffer_to_wl_buffer(&item.buffer, out_w, out_h, item.region, rgba_top_down);
            if ok {
                item.frame.flags(ScreencopyFlags::empty());
                if item.with_damage && item.frame.version() >= 2 {
                    item.frame.damage(0, 0, item.region.size.w as u32, item.region.size.h as u32);
                }
                let (sec_hi, sec_lo, nsec) = now_timespec();
                item.frame.ready(sec_hi, sec_lo, nsec);
            } else {
                item.frame.failed();
            }
        }
        self.pending = remaining;
    }
}

fn write_framebuffer_to_wl_buffer(
    wl_buf: &WlBuffer,
    fb_w: i32,
    fb_h: i32,
    region: Rectangle<i32, Logical>,
    src_rgba: &[u8],
) -> bool {
    let res = with_buffer_contents_mut(wl_buf, |ptr, len, data: BufferData| {
        if data.width != region.size.w || data.height != region.size.h || data.stride < region.size.w * 4 {
            return false;
        }
        let needed = (data.offset as usize) + (data.stride as usize) * (data.height as usize);
        if needed > len {
            return false;
        }
        let dst_slice = unsafe { std::slice::from_raw_parts_mut(ptr.add(data.offset as usize), (data.stride * data.height) as usize) };
        let rw = region.size.w.min(fb_w - region.loc.x).max(0) as usize;
        let rh = region.size.h.min(fb_h - region.loc.y).max(0) as usize;
        let is_bgra = matches!(
            data.format,
            wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888
        );
        let is_rgba = matches!(
            data.format,
            wl_shm::Format::Abgr8888 | wl_shm::Format::Xbgr8888
        );
        if !is_bgra && !is_rgba {
            return false;
        }

        for row in 0..rh {
            let sy = (region.loc.y as usize) + row;
            let src_row_off = (sy * (fb_w as usize) + (region.loc.x as usize)) * 4;
            let dst_row_off = row * (data.stride as usize);
            if src_row_off + rw * 4 > src_rgba.len() {
                break;
            }
            let srow = &src_rgba[src_row_off..src_row_off + rw * 4];
            let drow = &mut dst_slice[dst_row_off..dst_row_off + rw * 4];
            if is_bgra {
                for (spx, dpx) in srow.as_chunks::<4>().0.iter().zip(drow.as_chunks_mut::<4>().0.iter_mut()) {
                    // Un-premultiply if alpha in (0..255) for crisp SHM screenshot consumers
                    let a = spx[3];
                    if a == 255 || a == 0 {
                        dpx[0] = spx[2];
                        dpx[1] = spx[1];
                        dpx[2] = spx[0];
                        dpx[3] = a;
                    } else {
                        dpx[0] = ((spx[2] as u16 * 255) / a as u16).min(255) as u8;
                        dpx[1] = ((spx[1] as u16 * 255) / a as u16).min(255) as u8;
                        dpx[2] = ((spx[0] as u16 * 255) / a as u16).min(255) as u8;
                        dpx[3] = a;
                    }
                }
            } else {
                drow[..rw * 4].copy_from_slice(&srow[..rw * 4]);
            }
        }
        true
    });
    res.unwrap_or(false)
}

fn now_timespec() -> (u32, u32, u32) {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = d.as_secs();
    ((secs >> 32) as u32, (secs & 0xffff_ffff) as u32, d.subsec_nanos())
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, (), DeskState> for ScreencopyState {
    fn bind(
        _state: &mut DeskState,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, DeskState>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, (), DeskState> for ScreencopyState {
    fn request(
        state: &mut DeskState,
        _client: &Client,
        _resource: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, DeskState>,
    ) {
        let out_sz = state.output_size();
        match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput {
                frame,
                overlay_cursor,
                ..
            } => {
                let region = Rectangle::from_size(out_sz);
                init_screencopy_frame(data_init, frame, region, overlay_cursor != 0);
            }
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                x,
                y,
                width,
                height,
                ..
            } => {
                let cx = x.clamp(0, out_sz.w);
                let cy = y.clamp(0, out_sz.h);
                let cw = width.clamp(1, (out_sz.w - cx).max(1));
                let ch = height.clamp(1, (out_sz.h - cy).max(1));
                let region = Rectangle::new((cx, cy).into(), (cw, ch).into());
                init_screencopy_frame(data_init, frame, region, overlay_cursor != 0);
            }
            zwlr_screencopy_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

fn init_screencopy_frame(
    data_init: &mut DataInit<'_, DeskState>,
    frame: New<ZwlrScreencopyFrameV1>,
    region: Rectangle<i32, Logical>,
    overlay_cursor: bool,
) {
    let data = ScreencopyFrameData {
        inner: Arc::new(Mutex::new(ScreencopyFrameMeta {
            region,
            overlay_cursor,
            consumed: false,
        })),
    };
    let proxy = data_init.init(frame, data);
    let w = region.size.w as u32;
    let h = region.size.h as u32;
    let stride = w * 4;
    proxy.buffer(wl_shm::Format::Argb8888, w, h, stride);
    if proxy.version() >= 3 {
        proxy.buffer_done();
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ScreencopyFrameData, DeskState> for ScreencopyState {
    fn request(
        state: &mut DeskState,
        _client: &Client,
        resource: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        data: &ScreencopyFrameData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, DeskState>,
    ) {
        let (buffer, with_damage) = match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => (buffer, false),
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => (buffer, true),
            zwlr_screencopy_frame_v1::Request::Destroy => return,
            _ => return,
        };
        let mut meta = data.inner.lock().unwrap();
        if meta.consumed {
            resource.post_error(zwlr_screencopy_frame_v1::Error::AlreadyUsed, "frame already copied");
            return;
        }
        meta.consumed = true;
        state.screencopy.pending.push(PendingScreencopy {
            frame: resource.clone(),
            buffer,
            region: meta.region,
            overlay_cursor: meta.overlay_cursor,
            with_damage,
        });
    }
}

// =========================================================================
// 3. zwlr_virtual_pointer_manager_v1
// =========================================================================

pub struct VirtualPointerState {
    _global: GlobalId,
}

#[derive(Default)]
pub struct VirtualPointerData {
    inner: Arc<Mutex<PendingPointerFrame>>,
}

#[derive(Default)]
struct PendingPointerFrame {
    motion: Option<(Point<f64, Logical>, u32)>,
    buttons: Vec<(u32, ButtonState, u32)>,
    scroll_dx: f64,
    scroll_dy: f64,
    discrete_x: i32,
    discrete_y: i32,
    axis_source: Option<AxisSource>,
    has_axis: bool,
    time: u32,
}

impl VirtualPointerState {
    pub fn new(dh: &DisplayHandle) -> Self {
        let global = dh.create_global::<DeskState, ZwlrVirtualPointerManagerV1, ()>(2, ());
        Self { _global: global }
    }
}

impl GlobalDispatch<ZwlrVirtualPointerManagerV1, (), DeskState> for VirtualPointerState {
    fn bind(
        _state: &mut DeskState,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrVirtualPointerManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, DeskState>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrVirtualPointerManagerV1, (), DeskState> for VirtualPointerState {
    fn request(
        _state: &mut DeskState,
        _client: &Client,
        _resource: &ZwlrVirtualPointerManagerV1,
        request: zwlr_virtual_pointer_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, DeskState>,
    ) {
        match request {
            zwlr_virtual_pointer_manager_v1::Request::CreateVirtualPointer { id, .. }
            | zwlr_virtual_pointer_manager_v1::Request::CreateVirtualPointerWithOutput { id, .. } => {
                data_init.init(id, VirtualPointerData::default());
            }
            zwlr_virtual_pointer_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ZwlrVirtualPointerV1, VirtualPointerData, DeskState> for VirtualPointerState {
    fn request(
        state: &mut DeskState,
        _client: &Client,
        _resource: &ZwlrVirtualPointerV1,
        request: zwlr_virtual_pointer_v1::Request,
        data: &VirtualPointerData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, DeskState>,
    ) {
        let out_sz = state.output_size();
        let mut pf = data.inner.lock().unwrap();
        match request {
            zwlr_virtual_pointer_v1::Request::Motion { time, dx, dy } => {
                let base = pf.motion.map(|(p, _)| p).unwrap_or(state.pointer_loc);
                let nx = (base.x + dx).clamp(0.0, out_sz.w.max(1) as f64);
                let ny = (base.y + dy).clamp(0.0, out_sz.h.max(1) as f64);
                pf.motion = Some((Point::from((nx, ny)), time));
                pf.time = time;
            }
            zwlr_virtual_pointer_v1::Request::MotionAbsolute {
                time,
                x,
                y,
                x_extent,
                y_extent,
            } => {
                let ew = x_extent.max(1) as f64;
                let eh = y_extent.max(1) as f64;
                let nx = ((x as f64) / ew) * (out_sz.w.max(1) as f64);
                let ny = ((y as f64) / eh) * (out_sz.h.max(1) as f64);
                pf.motion = Some((
                    Point::from((
                        nx.clamp(0.0, out_sz.w.max(1) as f64),
                        ny.clamp(0.0, out_sz.h.max(1) as f64),
                    )),
                    time,
                ));
                pf.time = time;
            }
            zwlr_virtual_pointer_v1::Request::Button {
                time,
                button,
                state: WEnum::Value(st),
            } => {
                let bs = match st {
                    WlButtonState::Pressed => ButtonState::Pressed,
                    WlButtonState::Released => ButtonState::Released,
                    _ => return,
                };
                pf.buttons.push((button, bs, time));
                pf.time = time;
            }
            zwlr_virtual_pointer_v1::Request::Axis {
                time,
                axis: WEnum::Value(ax),
                value,
            } => {
                match ax {
                    WlAxis::VerticalScroll => pf.scroll_dy += value,
                    WlAxis::HorizontalScroll => pf.scroll_dx += value,
                    _ => {}
                }
                pf.has_axis = true;
                pf.time = time;
            }
            zwlr_virtual_pointer_v1::Request::AxisDiscrete {
                time,
                axis: WEnum::Value(ax),
                value,
                discrete,
            } => {
                match ax {
                    WlAxis::VerticalScroll => {
                        pf.scroll_dy += value;
                        pf.discrete_y += discrete;
                    }
                    WlAxis::HorizontalScroll => {
                        pf.scroll_dx += value;
                        pf.discrete_x += discrete;
                    }
                    _ => {}
                }
                pf.has_axis = true;
                pf.time = time;
            }
            zwlr_virtual_pointer_v1::Request::AxisSource {
                axis_source: WEnum::Value(src),
            } => {
                pf.axis_source = Some(match src {
                    WlAxisSource::Wheel => AxisSource::Wheel,
                    WlAxisSource::Finger => AxisSource::Finger,
                    WlAxisSource::Continuous => AxisSource::Continuous,
                    WlAxisSource::WheelTilt => AxisSource::WheelTilt,
                    _ => AxisSource::Wheel,
                });
            }
            zwlr_virtual_pointer_v1::Request::Frame => {
                state.engage_agent_control();
                let frame = std::mem::take(&mut *pf);
                drop(pf);
                if let Some((loc, t)) = frame.motion {
                    state.handle_pointer_motion_abs(loc, t);
                }
                for (btn, bs, t) in frame.buttons {
                    state.handle_pointer_button(btn, bs, t);
                }
                if frame.has_axis {
                    state.handle_pointer_axis(
                        frame.scroll_dx,
                        frame.scroll_dy,
                        frame.discrete_x,
                        frame.discrete_y,
                        frame.axis_source,
                        frame.time,
                    );
                }
            }
            _ => {}
        }
    }
}

// =========================================================================
// 4. zwp_virtual_keyboard_manager_v1
// =========================================================================

pub struct VirtualKeyboardState {
    _global: GlobalId,
    next_vk_id: u64,
    next_keymap_id: u64,
    devices: HashMap<u64, VkInternal>,
}

#[derive(Debug, Clone, Copy)]
pub struct VirtualKeyboardData {
    pub vk_id: u64,
}

struct VkInternal {
    keymap_id: u64,
    keymap_bytes: Vec<u8>,
    xkb_state: xkb::State,
    mods_depressed: u32,
    mods_latched: u32,
    mods_locked: u32,
    group: u32,
    sent_to_clients: HashMap<ClientId, u64>,
}

impl VirtualKeyboardState {
    pub fn new(dh: &DisplayHandle) -> Self {
        let global = dh.create_global::<DeskState, ZwpVirtualKeyboardManagerV1, ()>(1, ());
        Self {
            _global: global,
            next_vk_id: 1,
            next_keymap_id: 1,
            devices: HashMap::new(),
        }
    }
}

impl GlobalDispatch<ZwpVirtualKeyboardManagerV1, (), DeskState> for VirtualKeyboardState {
    fn bind(
        _state: &mut DeskState,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpVirtualKeyboardManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, DeskState>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, (), DeskState> for VirtualKeyboardState {
    fn request(
        state: &mut DeskState,
        _client: &Client,
        _resource: &ZwpVirtualKeyboardManagerV1,
        request: zwp_virtual_keyboard_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, DeskState>,
    ) {
        if let zwp_virtual_keyboard_manager_v1::Request::CreateVirtualKeyboard { id, .. } = request {
            let vk_id = state.virtual_keyboard.next_vk_id;
            state.virtual_keyboard.next_vk_id += 1;
            data_init.init(id, VirtualKeyboardData { vk_id });
        }
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, VirtualKeyboardData, DeskState> for VirtualKeyboardState {
    fn request(
        state: &mut DeskState,
        _client: &Client,
        _resource: &ZwpVirtualKeyboardV1,
        request: zwp_virtual_keyboard_v1::Request,
        data: &VirtualKeyboardData,
        dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, DeskState>,
    ) {
        let vk_id = data.vk_id;
        match request {
            zwp_virtual_keyboard_v1::Request::Keymap { format: _, fd, size } => {
                let mut f = std::fs::File::from(fd);
                let _ = f.seek(SeekFrom::Start(0));
                let mut buf = vec![0u8; size as usize];
                if f.read_exact(&mut buf).is_err() {
                    return;
                }
                let raw_str = String::from_utf8_lossy(
                    buf.split(|&b| b == 0).next().unwrap_or(&buf),
                )
                .to_string();
                let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
                let Some(keymap) = xkb::Keymap::new_from_string(
                    &ctx,
                    raw_str,
                    xkb::KEYMAP_FORMAT_TEXT_V1,
                    xkb::KEYMAP_COMPILE_NO_FLAGS,
                ) else {
                    return;
                };
                let xkb_state = xkb::State::new(&keymap);
                let kid = state.virtual_keyboard.next_keymap_id;
                state.virtual_keyboard.next_keymap_id += 1;
                state.virtual_keyboard.devices.insert(
                    vk_id,
                    VkInternal {
                        keymap_id: kid,
                        keymap_bytes: buf,
                        xkb_state,
                        mods_depressed: 0,
                        mods_latched: 0,
                        mods_locked: 0,
                        group: 0,
                        sent_to_clients: HashMap::new(),
                    },
                );
            }
            zwp_virtual_keyboard_v1::Request::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            } => {
                state.engage_agent_control();
                let kbd_handle = state.seat.get_keyboard();
                let client = kbd_handle
                    .as_ref()
                    .and_then(|kh| kh.current_focus())
                    .and_then(|f| f.wl_surface().map(|s| s.into_owned()))
                    .and_then(|surf| dh.get_client(surf.id()).ok());

                let Some(vk) = state.virtual_keyboard.devices.get_mut(&vk_id) else {
                    return;
                };
                vk.mods_depressed = mods_depressed;
                vk.mods_latched = mods_latched;
                vk.mods_locked = mods_locked;
                vk.group = group;
                vk.xkb_state
                    .update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);

                if let (Some(kh), Some(cl)) = (kbd_handle, client) {
                    ensure_vk_keymap_sent(&kh, &cl, vk);
                    let serial: u32 = SERIAL_COUNTER.next_serial().into();
                    for kbd in kh.client_keyboards(&cl) {
                        kbd.modifiers(serial, mods_depressed, mods_latched, mods_locked, group);
                    }
                }
            }
            zwp_virtual_keyboard_v1::Request::Key { time, key, state: kstate } => {
                state.engage_agent_control();
                let kbd_handle = state.seat.get_keyboard();
                let client = kbd_handle
                    .as_ref()
                    .and_then(|kh| kh.current_focus())
                    .and_then(|f| f.wl_surface().map(|s| s.into_owned()))
                    .and_then(|surf| dh.get_client(surf.id()).ok());

                let pressed = kstate == 1;
                let (sym, utf8, mods_dep, forwarded) = {
                    let Some(vk) = state.virtual_keyboard.devices.get_mut(&vk_id) else {
                        return;
                    };
                    let xkb_code = xkb::Keycode::new(key + 8);
                    let sym = vk.xkb_state.key_get_one_sym(xkb_code);
                    let utf8 = vk.xkb_state.key_get_utf8(xkb_code);
                    let mods_dep = vk.mods_depressed;

                    let forwarded = if let (Some(kh), Some(cl)) = (kbd_handle.as_ref(), client.as_ref()) {
                        ensure_vk_keymap_sent(kh, cl, vk);
                        let serial: u32 = SERIAL_COUNTER.next_serial().into();
                        let wl_state = if pressed { WlKeyState::Pressed } else { WlKeyState::Released };
                        for kbd in kh.client_keyboards(cl) {
                            kbd.key(serial, time, key, wl_state);
                        }
                        true
                    } else {
                        false
                    };
                    (sym, utf8, mods_dep, forwarded)
                };

                if forwarded {
                    state.needs_keymap_restore = true;
                } else if pressed {
                    state.handle_shell_virtual_key(sym, &utf8, mods_dep);
                }
            }
            zwp_virtual_keyboard_v1::Request::Destroy => {
                state.virtual_keyboard.devices.remove(&vk_id);
            }
            _ => {}
        }
    }
}

fn ensure_vk_keymap_sent(
    kbd_handle: &smithay::input::keyboard::KeyboardHandle<DeskState>,
    client: &Client,
    vk: &mut VkInternal,
) {
    let cid = client.id();
    if vk.sent_to_clients.get(&cid).copied() == Some(vk.keymap_id) {
        return;
    }
    let Ok(fd) = rustix::fs::memfd_create(c"amice-vk-keymap", rustix::fs::MemfdFlags::CLOEXEC) else {
        return;
    };
    let mut file = std::fs::File::from(fd);
    if file.write_all(&vk.keymap_bytes).is_err() || file.seek(SeekFrom::Start(0)).is_err() {
        return;
    }
    let size = vk.keymap_bytes.len() as u32;
    for kbd in kbd_handle.client_keyboards(client) {
        kbd.keymap(WlKeymapFormat::XkbV1, file.as_fd(), size);
        let serial: u32 = SERIAL_COUNTER.next_serial().into();
        kbd.modifiers(serial, vk.mods_depressed, vk.mods_latched, vk.mods_locked, vk.group);
    }
    vk.sent_to_clients.insert(cid, vk.keymap_id);
}
