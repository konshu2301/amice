//! Core compositor & desktop state, Wayland protocol handlers, focus/grab routing,
//! window management, popups, clipboard, and input handling.

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::input::{Axis, AxisSource, ButtonState, KeyState, Keycode};
use smithay::backend::renderer::utils::on_commit_buffer_handler;
use smithay::desktop::{
    find_popup_root_surface, layer_map_for_output, LayerSurface,
    PopupKind, PopupManager, Space, Window, WindowSurfaceType,
};
use smithay::input::keyboard::{
    FilterResult, KeyboardTarget, KeysymHandle, ModifiersState, XkbConfig,
};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorImageStatus, GestureHoldBeginEvent, GestureHoldEndEvent,
    GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
    GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, MotionEvent,
    PointerTarget, RelativeMotionEvent,
};
use smithay::input::touch::{
    DownEvent, MotionEvent as TouchMotionEvent, OrientationEvent, ShapeEvent, TouchTarget,
    UpEvent,
};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::{self, ResizeEdge};
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason, ObjectId};
use smithay::reexports::wayland_server::protocol::{
    wl_buffer::WlBuffer, wl_output::WlOutput, wl_seat::WlSeat, wl_surface::WlSurface,
};
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::utils::{IsAlive, Logical, Point, Rectangle, Serial, SERIAL_COUNTER};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    with_states, CompositorClientState, CompositorHandler, CompositorState,
};
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier};
use smithay::wayland::fractional_scale::{
    with_fractional_scale, FractionalScaleHandler, FractionalScaleManagerState,
};
use smithay::wayland::output::{OutputHandler, OutputManagerState};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::data_device::{
    set_data_device_focus, ClientDndGrabHandler, DataDeviceHandler, DataDeviceState,
    ServerDndGrabHandler,
};
use smithay::wayland::selection::primary_selection::{
    set_primary_focus, PrimarySelectionHandler, PrimarySelectionState,
};
use smithay::wayland::selection::SelectionHandler;
use smithay::wayland::shell::wlr_layer::{
    Layer, LayerSurface as WlrLayerSurface, WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::decoration::{XdgDecorationHandler, XdgDecorationState};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
    XdgToplevelSurfaceData,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::wayland::single_pixel_buffer::SinglePixelBufferState;
use smithay::wayland::viewporter::ViewporterState;
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};
use smithay::{
    delegate_compositor, delegate_cursor_shape, delegate_data_device, delegate_dmabuf,
    delegate_fractional_scale, delegate_layer_shell, delegate_output, delegate_primary_selection,
    delegate_seat, delegate_shm, delegate_single_pixel_buffer, delegate_viewporter,
    delegate_xdg_activation, delegate_xdg_decoration, delegate_xdg_shell,
};
use xkbcommon::xkb::Keysym;

use crate::desk::apps::{
    desktop_dir_snapshot, launch_app, load_installed_applications, DesktopApp, HostSync, IconCache,
};
use crate::desk::ui::{
    DockWindowInfo, PointerAndHudRenderer, ShellUi, SsdRenderer, TitlebarHit, UiHit,
    WallpaperRenderer, SSD_BORDER, SSD_TITLEBAR_HEIGHT,
};
use crate::desk::wlr::{
    ForeignToplevelManagerState, ScreencopyState, ToplevelSnapshot, VirtualKeyboardState,
    VirtualPointerState,
};

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

/// Focus wrapper allowing both regular surfaces and xdg_popups to share Seat focus targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusTarget(pub WlSurface);

impl From<WlSurface> for FocusTarget {
    fn from(s: WlSurface) -> Self {
        Self(s)
    }
}

impl From<PopupKind> for FocusTarget {
    fn from(p: PopupKind) -> Self {
        Self(p.wl_surface().clone())
    }
}

impl IsAlive for FocusTarget {
    fn alive(&self) -> bool {
        self.0.alive()
    }
}

impl WaylandFocus for FocusTarget {
    fn wl_surface(&self) -> Option<std::borrow::Cow<'_, WlSurface>> {
        Some(std::borrow::Cow::Borrowed(&self.0))
    }

    fn same_client_as(&self, object_id: &ObjectId) -> bool {
        self.0.same_client_as(object_id)
    }
}

impl PointerTarget<DeskState> for FocusTarget {
    fn enter(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &MotionEvent) {
        PointerTarget::enter(&self.0, seat, data, event);
    }
    fn leave(&self, seat: &Seat<DeskState>, data: &mut DeskState, serial: Serial, time: u32) {
        PointerTarget::leave(&self.0, seat, data, serial, time);
    }
    fn motion(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &MotionEvent) {
        PointerTarget::motion(&self.0, seat, data, event);
    }
    fn relative_motion(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &RelativeMotionEvent) {
        PointerTarget::relative_motion(&self.0, seat, data, event);
    }
    fn button(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &ButtonEvent) {
        PointerTarget::button(&self.0, seat, data, event);
    }
    fn axis(&self, seat: &Seat<DeskState>, data: &mut DeskState, details: AxisFrame) {
        PointerTarget::axis(&self.0, seat, data, details);
    }
    fn frame(&self, seat: &Seat<DeskState>, data: &mut DeskState) {
        PointerTarget::frame(&self.0, seat, data);
    }
    fn gesture_swipe_begin(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &GestureSwipeBeginEvent) {
        PointerTarget::gesture_swipe_begin(&self.0, seat, data, event);
    }
    fn gesture_swipe_update(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &GestureSwipeUpdateEvent) {
        PointerTarget::gesture_swipe_update(&self.0, seat, data, event);
    }
    fn gesture_swipe_end(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &GestureSwipeEndEvent) {
        PointerTarget::gesture_swipe_end(&self.0, seat, data, event);
    }
    fn gesture_pinch_begin(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &GesturePinchBeginEvent) {
        PointerTarget::gesture_pinch_begin(&self.0, seat, data, event);
    }
    fn gesture_pinch_update(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &GesturePinchUpdateEvent) {
        PointerTarget::gesture_pinch_update(&self.0, seat, data, event);
    }
    fn gesture_pinch_end(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &GesturePinchEndEvent) {
        PointerTarget::gesture_pinch_end(&self.0, seat, data, event);
    }
    fn gesture_hold_begin(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &GestureHoldBeginEvent) {
        PointerTarget::gesture_hold_begin(&self.0, seat, data, event);
    }
    fn gesture_hold_end(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &GestureHoldEndEvent) {
        PointerTarget::gesture_hold_end(&self.0, seat, data, event);
    }
}

impl KeyboardTarget<DeskState> for FocusTarget {
    fn enter(
        &self,
        seat: &Seat<DeskState>,
        data: &mut DeskState,
        keys: Vec<KeysymHandle<'_>>,
        serial: Serial,
    ) {
        KeyboardTarget::enter(&self.0, seat, data, keys, serial);
    }
    fn leave(&self, seat: &Seat<DeskState>, data: &mut DeskState, serial: Serial) {
        KeyboardTarget::leave(&self.0, seat, data, serial);
    }
    fn key(
        &self,
        seat: &Seat<DeskState>,
        data: &mut DeskState,
        key: KeysymHandle<'_>,
        state: KeyState,
        serial: Serial,
        time: u32,
    ) {
        KeyboardTarget::key(&self.0, seat, data, key, state, serial, time);
    }
    fn modifiers(&self, seat: &Seat<DeskState>, data: &mut DeskState, modifiers: ModifiersState, serial: Serial) {
        KeyboardTarget::modifiers(&self.0, seat, data, modifiers, serial);
    }
}

impl TouchTarget<DeskState> for FocusTarget {
    fn down(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &DownEvent, seq: Serial) {
        TouchTarget::down(&self.0, seat, data, event, seq);
    }
    fn up(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &UpEvent, seq: Serial) {
        TouchTarget::up(&self.0, seat, data, event, seq);
    }
    fn motion(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &TouchMotionEvent, seq: Serial) {
        TouchTarget::motion(&self.0, seat, data, event, seq);
    }
    fn frame(&self, seat: &Seat<DeskState>, data: &mut DeskState, seq: Serial) {
        TouchTarget::frame(&self.0, seat, data, seq);
    }
    fn cancel(&self, seat: &Seat<DeskState>, data: &mut DeskState, seq: Serial) {
        TouchTarget::cancel(&self.0, seat, data, seq);
    }
    fn shape(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &ShapeEvent, seq: Serial) {
        TouchTarget::shape(&self.0, seat, data, event, seq);
    }
    fn orientation(&self, seat: &Seat<DeskState>, data: &mut DeskState, event: &OrientationEvent, seq: Serial) {
        TouchTarget::orientation(&self.0, seat, data, event, seq);
    }
}

pub struct ManagedWindow {
    pub id: u64,
    pub window: Window,
    pub minimized: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    pub has_ssd: bool,
    pub initial_placed: bool,
    pub saved_loc: Point<i32, Logical>,
    pub saved_size: Option<smithay::utils::Size<i32, Logical>>,
    pub hovered_btn: Option<TitlebarHit>,
}

pub enum GrabMode {
    None,
    Move {
        win_id: u64,
        start_ptr: Point<f64, Logical>,
        start_loc: Point<i32, Logical>,
    },
    Resize {
        win_id: u64,
        start_ptr: Point<f64, Logical>,
        start_loc: Point<i32, Logical>,
        start_size: smithay::utils::Size<i32, Logical>,
        edges: ResizeEdge,
    },
}

#[allow(dead_code)]
/// Tracks whether the AI agent currently owns desktop control (restricting host user input
/// and revealing the liquid-glass perimeter gradient).
pub struct AgentControlState {
    pub active: bool,
    pub explicit_hold: bool,
    pub last_activity: std::time::Instant,
    pub lease_duration: std::time::Duration,
}

impl AgentControlState {
    pub fn from_env() -> Self {
        let lease_ms = std::env::var("AMICE_AGENT_LEASE_MS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(10_000)
            .clamp(500, 300_000);
        Self {
            active: false,
            explicit_hold: false,
            last_activity: std::time::Instant::now(),
            lease_duration: std::time::Duration::from_millis(lease_ms),
        }
    }

    pub fn engage_auto(&mut self) -> bool {
        let changed = !self.active;
        self.active = true;
        self.last_activity = std::time::Instant::now();
        changed
    }

    pub fn set_explicit(&mut self, hold: bool) -> bool {
        if hold {
            let changed = !self.active || !self.explicit_hold;
            self.active = true;
            self.explicit_hold = true;
            self.last_activity = std::time::Instant::now();
            changed
        } else {
            let changed = self.active || self.explicit_hold;
            self.active = false;
            self.explicit_hold = false;
            changed
        }
    }

    pub fn refresh(&mut self) -> bool {
        if self.active && !self.explicit_hold && self.last_activity.elapsed() >= self.lease_duration {
            self.active = false;
            true
        } else {
            false
        }
    }

    pub fn mode_str(&self) -> &'static str {
        if !self.active {
            "user"
        } else if self.explicit_hold {
            "explicit"
        } else {
            "auto"
        }
    }
}

pub struct DeskState {
    pub dh: DisplayHandle,
    pub socket_name: String,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub _xdg_decoration_state: XdgDecorationState,
    pub shm_state: ShmState,
    pub _output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub _viewporter_state: ViewporterState,
    pub _single_pixel_buffer_state: SinglePixelBufferState,
    pub _fractional_scale_state: FractionalScaleManagerState,
    pub xdg_activation_state: XdgActivationState,
    pub _cursor_shape_state: CursorShapeManagerState,
    pub layer_shell_state: WlrLayerShellState,
    pub dmabuf_state: DmabufState,
    pub dmabuf_global: Option<DmabufGlobal>,

    pub foreign_toplevel: ForeignToplevelManagerState,
    pub screencopy: ScreencopyState,
    pub _virtual_pointer: VirtualPointerState,
    pub virtual_keyboard: VirtualKeyboardState,
    /// Set whenever the screen content may have changed.
    pub needs_redraw: bool,
    published: String,

    pub space: Space<Window>,
    pub popups: PopupManager,
    pub output: Output,
    pub seat: Seat<Self>,

    pub windows: Vec<ManagedWindow>,
    pub next_win_id: u64,
    pub active_win_id: Option<u64>,
    pub pointer_loc: Point<f64, Logical>,
    pub cursor_status: CursorImageStatus,
    pub grab: GrabMode,
    pub needs_keymap_restore: bool,

    // Pure-Rust desktop shell & host integration
    pub all_apps: Vec<DesktopApp>,
    pub dir_snapshot: Vec<(std::path::PathBuf, Option<std::time::SystemTime>)>,
    pub last_dir_check: std::time::Instant,
    pub host_sync: HostSync,
    pub icons: IconCache,
    pub wallpaper: WallpaperRenderer,
    pub ui: ShellUi,
    pub ssd: SsdRenderer,
    pub ptr_hud: PointerAndHudRenderer,
    pub agent_control: AgentControlState,
}

fn rect_subtract(
    r: Rectangle<i32, Logical>,
    cut: Rectangle<i32, Logical>,
    out: &mut Vec<Rectangle<i32, Logical>>,
) {
    let rx0 = r.loc.x;
    let ry0 = r.loc.y;
    let rx1 = rx0 + r.size.w;
    let ry1 = ry0 + r.size.h;
    let ix0 = rx0.max(cut.loc.x);
    let iy0 = ry0.max(cut.loc.y);
    let ix1 = rx1.min(cut.loc.x + cut.size.w);
    let iy1 = ry1.min(cut.loc.y + cut.size.h);
    if ix0 >= ix1 || iy0 >= iy1 {
        out.push(r);
        return;
    }
    if iy0 > ry0 {
        out.push(Rectangle::new((rx0, ry0).into(), (rx1 - rx0, iy0 - ry0).into()));
    }
    if iy1 < ry1 {
        out.push(Rectangle::new((rx0, iy1).into(), (rx1 - rx0, ry1 - iy1).into()));
    }
    if ix0 > rx0 {
        out.push(Rectangle::new((rx0, iy0).into(), (ix0 - rx0, iy1 - iy0).into()));
    }
    if ix1 < rx1 {
        out.push(Rectangle::new((ix1, iy0).into(), (rx1 - ix1, iy1 - iy0).into()));
    }
}

pub fn is_rect_occluded(
    target: Rectangle<i32, Logical>,
    blockers: &[Rectangle<i32, Logical>],
) -> bool {
    if target.size.w <= 0 || target.size.h <= 0 || blockers.is_empty() {
        return false;
    }
    let mut rem = vec![target];
    let mut next = Vec::new();
    for &b in blockers {
        if b.size.w <= 0 || b.size.h <= 0 {
            continue;
        }
        next.clear();
        for piece in rem.drain(..) {
            rect_subtract(piece, b, &mut next);
        }
        std::mem::swap(&mut rem, &mut next);
        if rem.is_empty() {
            return true;
        }
    }
    rem.is_empty()
}

fn push_rect_json(out: &mut String, r: Rectangle<i32, Logical>) {
    use std::fmt::Write;
    let _ = write!(out, "[{},{},{},{}]", r.loc.x, r.loc.y, r.size.w, r.size.h);
}

fn push_center_json(out: &mut String, r: Rectangle<i32, Logical>) {
    use std::fmt::Write;
    let _ = write!(out, "[{},{}]", r.loc.x + r.size.w / 2, r.loc.y + r.size.h / 2);
}

impl DeskState {
    pub fn new(dh: &DisplayHandle, socket_name: String, init_w: i32, init_h: i32) -> Self {
        let compositor_state = CompositorState::new::<Self>(dh);
        let xdg_shell_state = XdgShellState::new::<Self>(dh);
        let _xdg_decoration_state = XdgDecorationState::new::<Self>(dh);
        let shm_state = ShmState::new::<Self>(dh, vec![]);
        let _output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(dh);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(dh);
        let primary_selection_state = PrimarySelectionState::new::<Self>(dh);
        let _viewporter_state = ViewporterState::new::<Self>(dh);
        let _single_pixel_buffer_state = SinglePixelBufferState::new::<Self>(dh);
        let _fractional_scale_state = FractionalScaleManagerState::new::<Self>(dh);
        let xdg_activation_state = XdgActivationState::new::<Self>(dh);
        let _cursor_shape_state = CursorShapeManagerState::new::<Self>(dh);
        let layer_shell_state = WlrLayerShellState::new::<Self>(dh);
        let dmabuf_state = DmabufState::new();

        let foreign_toplevel = ForeignToplevelManagerState::new(dh);
        let screencopy = ScreencopyState::new(dh);
        let _virtual_pointer = VirtualPointerState::new(dh);
        let virtual_keyboard = VirtualKeyboardState::new(dh);

        let mut seat = seat_state.new_wl_seat(dh, "seat0");
        let _ = seat.add_keyboard(XkbConfig::default(), 200, 25);
        seat.add_pointer();

        let output = Output::new(
            "amice-1".to_string(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "amice".to_string(),
                model: "Nested Desktop".to_string(),
            },
        );
        let mode = Mode {
            size: (init_w, init_h).into(),
            refresh: 60_000,
        };
        output.change_current_state(Some(mode), None, None, Some((0, 0).into()));
        output.set_preferred(mode);
        let _ = output.create_global::<Self>(dh);

        let mut space = Space::default();
        space.map_output(&output, (0, 0));

        let all_apps = load_installed_applications();
        let dir_snapshot = desktop_dir_snapshot();
        let host_sync = HostSync::new();
        let icons = IconCache::new(&all_apps);

        Self {
            dh: dh.clone(),
            socket_name,
            compositor_state,
            xdg_shell_state,
            _xdg_decoration_state,
            shm_state,
            _output_manager_state,
            seat_state,
            data_device_state,
            primary_selection_state,
            _viewporter_state,
            _single_pixel_buffer_state,
            _fractional_scale_state,
            xdg_activation_state,
            _cursor_shape_state,
            layer_shell_state,
            dmabuf_state,
            dmabuf_global: None,
            foreign_toplevel,
            screencopy,
            _virtual_pointer,
            virtual_keyboard,
            needs_redraw: true,
            published: String::new(),
            space,
            popups: PopupManager::default(),
            output,
            seat,
            windows: Vec::new(),
            next_win_id: 1,
            active_win_id: None,
            pointer_loc: Point::from((init_w as f64 * 0.5, init_h as f64 * 0.5)),
            cursor_status: CursorImageStatus::default_named(),
            grab: GrabMode::None,
            needs_keymap_restore: false,
            all_apps,
            dir_snapshot,
            last_dir_check: std::time::Instant::now(),
            host_sync,
            icons,
            wallpaper: WallpaperRenderer::new(),
            ui: ShellUi::new(),
            ssd: SsdRenderer::new(),
            ptr_hud: PointerAndHudRenderer::new(),
            agent_control: AgentControlState::from_env(),
        }
    }

    pub fn engage_agent_control(&mut self) {
        if self.agent_control.engage_auto() {
            self.needs_redraw = true;
            self.publish_state();
        }
    }

    pub fn set_agent_control(&mut self, active: bool) {
        if self.agent_control.set_explicit(active) {
            self.needs_redraw = true;
            self.publish_state();
        }
    }

    pub fn is_agent_controlled(&mut self) -> bool {
        if self.agent_control.refresh() {
            self.needs_redraw = true;
            self.publish_state();
        }
        self.agent_control.active
    }

    pub fn output_size(&self) -> smithay::utils::Size<i32, Logical> {
        self.output
            .current_mode()
            .map(|m| (m.size.w, m.size.h).into())
            .unwrap_or_else(|| (1280, 720).into())
    }

    pub fn resize_output(&mut self, w: i32, h: i32) {
        self.needs_redraw = true;
        if w <= 0 || h <= 0 {
            return;
        }
        let cur = self.output_size();
        if cur.w == w && cur.h == h {
            return;
        }
        let mode = Mode {
            size: (w, h).into(),
            refresh: 60_000,
        };
        self.output.change_current_state(Some(mode), None, None, None);
        self.output.set_preferred(mode);
        layer_map_for_output(&self.output).arrange();

        // Re-fit maximized / fullscreen windows to the new output dimensions
        let updates: Vec<(u64, Window, bool, bool)> = self
            .windows
            .iter()
            .filter(|mw| mw.maximized || mw.fullscreen)
            .map(|mw| (mw.id, mw.window.clone(), mw.maximized, mw.fullscreen))
            .collect();
        for (_id, win, _max, _fs) in updates {
            if let Some(tl) = win.toplevel() {
                tl.with_pending_state(|s| s.size = Some((w, h).into()));
                tl.send_pending_configure();
            }
            self.space.map_element(win, (0, 0), false);
        }
    }

    pub fn window_meta(mw: &ManagedWindow) -> (String, String) {
        let Some(tl) = mw.window.toplevel() else {
            return (String::new(), String::new());
        };
        with_states(tl.wl_surface(), |states| {
            let guard = states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap();
            (
                guard.title.clone().unwrap_or_default(),
                guard.app_id.clone().unwrap_or_default(),
            )
        })
    }

    pub fn toplevel_snapshots(&self) -> Vec<ToplevelSnapshot> {
        self.windows
            .iter()
            .filter(|mw| mw.window.alive())
            .map(|mw| {
                let (title, app_id) = Self::window_meta(mw);
                let activated = self.active_win_id == Some(mw.id) && !mw.minimized;
                ToplevelSnapshot {
                    id: mw.id,
                    title,
                    app_id,
                    maximized: mw.maximized,
                    minimized: mw.minimized,
                    activated,
                    fullscreen: mw.fullscreen,
                }
            })
            .collect()
    }

    pub fn sync_external_state(&mut self) {
        // 1. Clean up dead windows
        let dead_ids: Vec<u64> = self
            .windows
            .iter()
            .filter(|mw| !mw.window.alive())
            .map(|mw| mw.id)
            .collect();
        for did in dead_ids {
            if let Some(pos) = self.windows.iter().position(|mw| mw.id == did) {
                let mw = self.windows.remove(pos);
                self.space.unmap_elem(&mw.window);
                self.ssd.remove(did);
            }
        }

        // 2. Periodically check .desktop directories and GNOME host sync
        if self.last_dir_check.elapsed().as_secs_f32() >= 1.5 {
            self.last_dir_check = std::time::Instant::now();
            let snap = desktop_dir_snapshot();
            if snap != self.dir_snapshot {
                self.dir_snapshot = snap;
                self.all_apps = load_installed_applications();
                self.icons.rebuild_app_lookup(&self.all_apps);
                self.ui.mark_grid_dirty();
                self.ui.mark_dock_dirty();
            }
        }
        let (favs_changed, _wall_changed) = self.host_sync.poll_if_due();
        if favs_changed {
            self.ui.mark_dock_dirty();
        }

        // 3. Push window snapshots to zwlr_foreign_toplevel_manager_v1 and Dock UI
        let snaps = self.toplevel_snapshots();
        self.foreign_toplevel
            .sync_windows(&self.dh, &self.output, &snaps);
        let dock_wins: Vec<DockWindowInfo> = snaps
            .iter()
            .map(|s| DockWindowInfo {
                id: s.id,
                app_id: s.app_id.clone(),
                title: s.title.clone(),
                activated: s.activated,
                minimized: s.minimized,
            })
            .collect();
        self.ui.sync_windows(&dock_wins);

        // 4. Refresh Space & Popups
        self.space.refresh();
        self.popups.cleanup();

        // 5. Render UI/Wallpaper caches
        if self.agent_control.refresh() {
            self.needs_redraw = true;
        }
        let sz = self.output_size();
        self.wallpaper.ensure(
            self.host_sync.wallpaper_path(),
            sz,
            self.ui.grid_visible,
            self.agent_control.active,
        );
        if self
            .ui
            .layout_and_render(sz, &self.all_apps, &self.host_sync, &mut self.icons)
        {
            self.needs_redraw = true;
        }
        if self.needs_redraw {
            self.publish_state();
        }
    }

    pub fn build_state_json(&self) -> String {
        use std::fmt::Write;
        let out_sz = self.output_size();
        let px = self.pointer_loc.x.round() as i32;
        let py = self.pointer_loc.y.round() as i32;

        struct VisWin<'a> {
            mw: &'a ManagedWindow,
            title: String,
            app_id: String,
            bbox: Rectangle<i32, Logical>,
            frame_bbox: Rectangle<i32, Logical>,
            loc: Point<i32, Logical>,
            client_size: smithay::utils::Size<i32, Logical>,
            z_order: usize,
            occluded: bool,
        }

        let mut visible: Vec<VisWin<'_>> = Vec::new();
        let mut popups_list: Vec<(u64, Rectangle<i32, Logical>)> = Vec::new();
        let mut upper_blockers: Vec<Rectangle<i32, Logical>> = Vec::new();

        // Visible windows stacked top-to-bottom (`space.elements().rev()`).
        for win in self.space.elements().rev() {
            let Some(mw) = self.windows.iter().find(|m| &m.window == win) else {
                continue;
            };
            if !mw.window.alive() || mw.minimized {
                continue;
            }
            let Some(loc) = self.space.element_location(win) else {
                continue;
            };
            let client_size = win.geometry().size;
            let bbox = Rectangle::new(loc, client_size);
            let frame_bbox = if mw.has_ssd && !mw.maximized && !mw.fullscreen {
                Rectangle::new(
                    (loc.x - SSD_BORDER, loc.y - SSD_TITLEBAR_HEIGHT).into(),
                    (
                        client_size.w.max(120) + SSD_BORDER * 2,
                        client_size.h.max(40) + SSD_TITLEBAR_HEIGHT + SSD_BORDER,
                    )
                        .into(),
                )
            } else {
                bbox
            };

            let occluded = is_rect_occluded(frame_bbox, &upper_blockers);

            if let Some(surf) = win.wl_surface() {
                for (popup, rel) in PopupManager::popups_for_surface(&surf) {
                    let psz = popup.geometry().size;
                    if psz.w > 0 && psz.h > 0 {
                        let pr = Rectangle::new((loc.x + rel.x, loc.y + rel.y).into(), psz);
                        popups_list.push((mw.id, pr));
                        upper_blockers.push(pr);
                    }
                }
            }

            let z_order = visible.len();
            let (title, app_id) = Self::window_meta(mw);
            visible.push(VisWin {
                mw,
                title,
                app_id,
                bbox,
                frame_bbox,
                loc,
                client_size,
                z_order,
                occluded,
            });
            upper_blockers.push(frame_bbox);
        }

        let (grid_vis, search_text, search_focused, cat_name, scroll_y, max_scroll_y, total_matches) =
            self.ui.grid_snapshot();

        let mut text = String::with_capacity(4096);
        let _ = write!(
            text,
            "{{\"output\":{{\"width\":{},\"height\":{}}},\"pointer\":[{},{}],\"active_window_id\":",
            out_sz.w, out_sz.h, px, py
        );
        match self.active_win_id {
            Some(id) => {
                let _ = write!(text, "{id}");
            }
            None => text.push_str("null"),
        }
        let _ = write!(
            text,
            ",\"agent_control\":{},\"agent_control_mode\":\"{}\"",
            self.agent_control.active,
            self.agent_control.mode_str()
        );
        text.push_str(",\"grid\":{\"visible\":");
        let _ = write!(text, "{grid_vis},\"search_text\":");
        crate::desk::json::push_quoted(&mut text, search_text);
        let _ = write!(text, ",\"search_focused\":{search_focused},\"category\":");
        crate::desk::json::push_quoted(&mut text, cat_name);
        let _ = write!(
            text,
            ",\"scroll_y\":{:.1},\"max_scroll_y\":{:.1},\"total_matches\":{}}}",
            scroll_y, max_scroll_y, total_matches
        );
        text.push_str(
            ",\"theme\":{\"background\":\"#063428\",\"surface\":\"#06241c\",\"accent\":\"#9cc677\",\"foreground\":\"#f4f9f1\",\"border\":\"#9cc677\"}",
        );

        text.push_str(",\"windows\":[");
        let mut first_win = true;
        let active_id = self.active_win_id;
        let write_win_entry = |out: &mut String,
                               mw: &ManagedWindow,
                               title: &str,
                               app_id: &str,
                               bbox: Rectangle<i32, Logical>,
                               frame_bbox: Rectangle<i32, Logical>,
                               client_size: smithay::utils::Size<i32, Logical>,
                               loc: Point<i32, Logical>,
                               z_order: i32,
                               occluded: bool| {
            out.push_str("{\"id\":");
            let _ = write!(out, "{},\"app_id\":", mw.id);
            crate::desk::json::push_quoted(out, app_id);
            out.push_str(",\"title\":");
            crate::desk::json::push_quoted(out, title);
            out.push_str(",\"bbox\":");
            push_rect_json(out, bbox);
            out.push_str(",\"frame_bbox\":");
            push_rect_json(out, frame_bbox);
            let _ = write!(
                out,
                ",\"client_size\":[{},{}],\"z_order\":{},\"activated\":{},\"minimized\":{},\"maximized\":{},\"fullscreen\":{},\"has_ssd\":{},\"occluded\":{},\"controls\":[",
                client_size.w,
                client_size.h,
                z_order,
                active_id == Some(mw.id) && !mw.minimized,
                mw.minimized,
                mw.maximized,
                mw.fullscreen,
                mw.has_ssd,
                occluded
            );
            if mw.has_ssd && !mw.minimized && !mw.maximized && !mw.fullscreen {
                for (ci, (kind, name, role, rect)) in
                    SsdRenderer::controls(loc, client_size).into_iter().enumerate()
                {
                    if ci > 0 {
                        out.push(',');
                    }
                    let _ = write!(
                        out,
                        "{{\"kind\":\"{kind}\",\"name\":\"{name}\",\"role\":\"{role}\",\"bbox\":"
                    );
                    push_rect_json(out, rect);
                    out.push_str(",\"center\":");
                    push_center_json(out, rect);
                    out.push('}');
                }
            }
            out.push_str("]}");
        };

        for vw in &visible {
            if !first_win {
                text.push(',');
            }
            first_win = false;
            write_win_entry(
                &mut text,
                vw.mw,
                &vw.title,
                &vw.app_id,
                vw.bbox,
                vw.frame_bbox,
                vw.client_size,
                vw.loc,
                vw.z_order as i32,
                vw.occluded,
            );
        }
        for mw in &self.windows {
            if !mw.window.alive() || visible.iter().any(|vw| vw.mw.id == mw.id) {
                continue;
            }
            let (title, app_id) = Self::window_meta(mw);
            let csz = mw.window.geometry().size;
            let zero = Rectangle::new((0, 0).into(), (0, 0).into());
            if !first_win {
                text.push(',');
            }
            first_win = false;
            write_win_entry(
                &mut text,
                mw,
                &title,
                &app_id,
                zero,
                zero,
                csz,
                (0, 0).into(),
                -1,
                false,
            );
        }

        text.push_str("],\"popups\":[");
        for (pi, (wid, pr)) in popups_list.iter().enumerate() {
            if pi > 0 {
                text.push(',');
            }
            let _ = write!(text, "{{\"window_id\":{wid},\"bbox\":");
            push_rect_json(&mut text, *pr);
            text.push_str(",\"center\":");
            push_center_json(&mut text, *pr);
            text.push('}');
        }

        text.push_str("],\"shell\":[");
        for (i, el) in self.ui.detailed_elements(&self.all_apps).into_iter().enumerate() {
            if i > 0 {
                text.push(',');
            }
            let occluded = el.in_viewport && is_rect_occluded(el.rect, &upper_blockers);
            let _ = write!(
                text,
                "{{\"id\":{i},\"kind\":\"{}\",\"role\":\"{}\",\"name\":",
                el.kind, el.role
            );
            crate::desk::json::push_quoted(&mut text, &el.name);
            text.push_str(",\"bbox\":");
            push_rect_json(&mut text, el.rect);
            text.push_str(",\"center\":");
            push_center_json(&mut text, el.rect);
            let _ = write!(
                text,
                ",\"in_viewport\":{},\"occluded\":{},\"selected\":{},\"focused\":{}",
                el.in_viewport, occluded, el.selected, el.focused
            );
            if let Some(ref val) = el.value {
                text.push_str(",\"value\":");
                crate::desk::json::push_quoted(&mut text, val);
            }
            if let Some(ref app_id) = el.app_id {
                text.push_str(",\"app_id\":");
                crate::desk::json::push_quoted(&mut text, app_id);
            }
            if let Some(wid) = el.window_id {
                let _ = write!(text, ",\"window_id\":{wid}");
            }
            if let Some(act) = el.activated {
                let _ = write!(text, ",\"activated\":{act}");
            }
            if let Some(min) = el.minimized {
                let _ = write!(text, ",\"minimized\":{min}");
            }
            if let Some(ref cats) = el.categories {
                text.push_str(",\"categories\":");
                crate::desk::json::push_quoted(&mut text, cats);
            }
            text.push_str(",\"states\":[\"VISIBLE\"");
            if el.in_viewport && !occluded {
                text.push_str(",\"SHOWING\"");
            }
            text.push_str(",\"SENSITIVE\",\"FOCUSABLE\"");
            if el.focused {
                text.push_str(",\"FOCUSED\"");
            }
            if el.role == "text" {
                text.push_str(",\"EDITABLE\"");
            }
            if el.selected {
                text.push_str(",\"SELECTED\"");
            }
            if el.activated == Some(true) && el.minimized != Some(true) {
                text.push_str(",\"ACTIVE\"");
            }
            if el.minimized == Some(true) {
                text.push_str(",\"MINIMIZED\"");
            }
            if occluded {
                text.push_str(",\"OCCLUDED\"");
            }
            let _ = write!(
                text,
                "],\"colors\":{{\"background\":\"{}\",\"foreground\":\"{}\",\"border\":\"{}\"}}}}",
                el.bg, el.fg, el.border
            );
        }
        text.push_str("]}");
        text
    }

    /// Write window geometry and rich shell UI details where the amice control plane reads them.
    pub fn publish_state(&mut self) {
        let text = self.build_state_json();
        if text == self.published {
            return;
        }
        let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(runtime).join("amice");
        let path = dir.join(format!("desk-{}.json", self.socket_name));
        let tmp = path.with_extension("tmp");
        let written = std::fs::create_dir_all(&dir)
            .and_then(|_| std::fs::write(&tmp, &text))
            .and_then(|_| std::fs::rename(&tmp, &path));
        match written {
            Ok(()) => self.published = text,
            Err(e) => eprintln!("amice-desk: could not publish state: {e}"),
        }
    }

    pub fn minimize_all_windows(&mut self) -> Vec<u64> {
        let ids: Vec<u64> = self
            .windows
            .iter()
            .filter(|m| !m.minimized)
            .map(|m| m.id)
            .collect();
        for &id in &ids {
            self.set_window_minimized(id, true);
        }
        ids
    }

    pub fn focus_window(&mut self, win_id: u64) {
        self.needs_redraw = true;
        let Some(idx) = self.windows.iter().position(|mw| mw.id == win_id) else {
            return;
        };
        if self.windows[idx].minimized {
            self.windows[idx].minimized = false;
            let loc = self.windows[idx].saved_loc;
            let win = self.windows[idx].window.clone();
            self.space.map_element(win, loc, true);
        }
        let target_win = self.windows[idx].window.clone();
        self.space.raise_element(&target_win, true);
        self.active_win_id = Some(win_id);

        for mw in &mut self.windows {
            let active = mw.id == win_id;
            mw.window.set_activated(active);
            if let Some(tl) = mw.window.toplevel() {
                tl.send_pending_configure();
            }
        }
        if let Some(surf) = target_win.toplevel().map(|tl| tl.wl_surface().clone()) {
            let serial = SERIAL_COUNTER.next_serial();
            if let Some(kbd) = self.seat.get_keyboard() {
                kbd.set_focus(self, Some(FocusTarget::from(surf)), serial);
            }
        }
    }

    pub fn focus_shell(&mut self) {
        self.active_win_id = None;
        for mw in &mut self.windows {
            mw.window.set_activated(false);
            if let Some(tl) = mw.window.toplevel() {
                tl.send_pending_configure();
            }
        }
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(kbd) = self.seat.get_keyboard() {
            kbd.set_focus(self, None, serial);
        }
        self.ui.search_focused = true;
        self.ui.mark_grid_dirty();
    }

    pub fn set_window_minimized(&mut self, win_id: u64, minimized: bool) {
        self.needs_redraw = true;
        let Some(idx) = self.windows.iter().position(|mw| mw.id == win_id) else {
            return;
        };
        if self.windows[idx].minimized == minimized {
            return;
        }
        self.windows[idx].minimized = minimized;
        let win = self.windows[idx].window.clone();
        if minimized {
            if let Some(loc) = self.space.element_location(&win) {
                self.windows[idx].saved_loc = loc;
            }
            self.space.unmap_elem(&win);
            self.windows[idx].window.set_activated(false);
            if let Some(tl) = win.toplevel() {
                tl.send_pending_configure();
            }
            // Focus topmost remaining unminimized window or return focus to shell
            let next_id = self
                .space
                .elements()
                .rev()
                .find_map(|w| self.windows.iter().find(|mw| &mw.window == w).map(|mw| mw.id));
            if let Some(nid) = next_id {
                self.focus_window(nid);
            } else {
                self.focus_shell();
            }
        } else {
            let loc = self.windows[idx].saved_loc;
            self.space.map_element(win, loc, true);
            self.focus_window(win_id);
        }
    }

    pub fn set_window_maximized(&mut self, win_id: u64, maximized: bool) {
        self.needs_redraw = true;
        let Some(idx) = self.windows.iter().position(|mw| mw.id == win_id) else {
            return;
        };
        if self.windows[idx].minimized {
            self.set_window_minimized(win_id, false);
        }
        let Some(idx) = self.windows.iter().position(|mw| mw.id == win_id) else {
            return;
        };
        let out_sz = self.output_size();
        let win = self.windows[idx].window.clone();
        if maximized && !self.windows[idx].maximized {
            if let Some(loc) = self.space.element_location(&win) {
                self.windows[idx].saved_loc = loc;
            }
            self.windows[idx].saved_size = Some(win.geometry().size);
            self.windows[idx].maximized = true;
            if let Some(tl) = win.toplevel() {
                tl.with_pending_state(|s| {
                    s.states.set(xdg_toplevel::State::Maximized);
                    s.size = Some(out_sz);
                });
                tl.send_pending_configure();
            }
            self.space.map_element(win, (0, 0), true);
            self.focus_window(win_id);
        } else if !maximized && self.windows[idx].maximized {
            self.windows[idx].maximized = false;
            let restore_loc = self.windows[idx].saved_loc;
            let restore_sz = self.windows[idx].saved_size;
            if let Some(tl) = win.toplevel() {
                tl.with_pending_state(|s| {
                    s.states.unset(xdg_toplevel::State::Maximized);
                    s.size = restore_sz;
                });
                tl.send_pending_configure();
            }
            self.space.map_element(win, restore_loc, true);
            self.focus_window(win_id);
        }
    }

    pub fn set_window_fullscreen(&mut self, win_id: u64, fullscreen: bool) {
        self.needs_redraw = true;
        let Some(idx) = self.windows.iter().position(|mw| mw.id == win_id) else {
            return;
        };
        let out_sz = self.output_size();
        let win = self.windows[idx].window.clone();
        if fullscreen && !self.windows[idx].fullscreen {
            if let Some(loc) = self.space.element_location(&win) {
                self.windows[idx].saved_loc = loc;
            }
            self.windows[idx].saved_size = Some(win.geometry().size);
            self.windows[idx].fullscreen = true;
            if let Some(tl) = win.toplevel() {
                tl.with_pending_state(|s| {
                    s.states.set(xdg_toplevel::State::Fullscreen);
                    s.size = Some(out_sz);
                });
                tl.send_pending_configure();
            }
            self.space.map_element(win, (0, 0), true);
            self.focus_window(win_id);
        } else if !fullscreen && self.windows[idx].fullscreen {
            self.windows[idx].fullscreen = false;
            let restore_loc = self.windows[idx].saved_loc;
            let restore_sz = self.windows[idx].saved_size;
            if let Some(tl) = win.toplevel() {
                tl.with_pending_state(|s| {
                    s.states.unset(xdg_toplevel::State::Fullscreen);
                    s.size = restore_sz;
                });
                tl.send_pending_configure();
            }
            self.space.map_element(win, restore_loc, true);
            self.focus_window(win_id);
        }
    }

    pub fn close_window(&mut self, win_id: u64) {
        self.needs_redraw = true;
        if let Some(mw) = self.windows.iter().find(|w| w.id == win_id) {
            if let Some(tl) = mw.window.toplevel() {
                tl.send_close();
            }
        }
    }

    fn find_win_id_by_wl(&self, surf: &WlSurface) -> Option<u64> {
        self.windows
            .iter()
            .find(|mw| mw.window.toplevel().is_some_and(|tl| tl.wl_surface() == surf))
            .map(|mw| mw.id)
    }

    fn top_window_under(&self, pos: Point<f64, Logical>) -> Option<(u64, Window, Point<i32, Logical>)> {
        for win in self.space.elements().rev() {
            let Some(loc) = self.space.element_location(win) else {
                continue;
            };
            let Some(mw) = self.windows.iter().find(|m| &m.window == win) else {
                continue;
            };
            let geo = win.geometry();
            let ssd = mw.has_ssd && !mw.maximized && !mw.fullscreen;
            let top = if ssd { loc.y - SSD_TITLEBAR_HEIGHT } else { loc.y };
            let bounds: Rectangle<i32, Logical> = Rectangle::new(
                (loc.x - 1, top).into(),
                (geo.size.w.max(120) + 2, geo.size.h + (loc.y - top) + 1).into(),
            );
            if bounds.contains((pos.x.round() as i32, pos.y.round() as i32)) {
                return Some((mw.id, win.clone(), loc));
            }
            let render_loc = loc - geo.loc;
            if win.surface_under(pos - render_loc.to_f64(), WindowSurfaceType::ALL).is_some() {
                return Some((mw.id, win.clone(), loc));
            }
        }
        None
    }

    fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(FocusTarget, Point<f64, Logical>)> {
        // 1. Check popups of active window first
        for win in self.space.elements().rev() {
            let Some(loc) = self.space.element_location(win) else {
                continue;
            };
            let render_loc = loc - win.geometry().loc;
            if let Some((surf, offset)) = win.surface_under(pos - render_loc.to_f64(), WindowSurfaceType::POPUP) {
                return Some((FocusTarget::from(surf), (render_loc + offset).to_f64()));
            }
        }
        // 2. Check windows (and skip shell if inside window or SSD chrome)
        if let Some((win_id, win, loc)) = self.top_window_under(pos) {
            if let Some(mw) = self.windows.iter().find(|m| m.id == win_id) {
                if mw.has_ssd && !mw.maximized && !mw.fullscreen {
                    if SsdRenderer::hit_test_titlebar(loc, win.geometry().size, pos).is_some() {
                        return None;
                    }
                }
            }
            let render_loc = loc - win.geometry().loc;
            if let Some((surf, offset)) = win.surface_under(pos - render_loc.to_f64(), WindowSurfaceType::ALL) {
                return Some((FocusTarget::from(surf), (render_loc + offset).to_f64()));
            }
            return None;
        }
        None
    }

    pub fn handle_pointer_motion_abs(&mut self, loc: Point<f64, Logical>, time: u32) {
        self.needs_redraw = true;
        let out_sz = self.output_size();
        let clamped = Point::from((
            loc.x.clamp(0.0, out_sz.w.max(1) as f64),
            loc.y.clamp(0.0, out_sz.h.max(1) as f64),
        ));
        self.pointer_loc = clamped;

        // Handle active interactive window Move / Resize grab
        match &self.grab {
            GrabMode::Move {
                win_id,
                start_ptr,
                start_loc,
            } => {
                let dx = (clamped.x - start_ptr.x).round() as i32;
                let dy = (clamped.y - start_ptr.y).round() as i32;
                let new_loc = Point::from((start_loc.x + dx, (start_loc.y + dy).max(SSD_TITLEBAR_HEIGHT)));
                if let Some(win) = self.windows.iter().find(|w| w.id == *win_id).map(|w| w.window.clone()) {
                    self.space.map_element(win, new_loc, false);
                }
                return;
            }
            GrabMode::Resize {
                win_id,
                start_ptr,
                start_loc,
                start_size,
                edges,
            } => {
                let dx = (clamped.x - start_ptr.x).round() as i32;
                let dy = (clamped.y - start_ptr.y).round() as i32;
                let mut nw = start_size.w;
                let mut nh = start_size.h;
                let mut nx = start_loc.x;
                let mut ny = start_loc.y;
                if matches!(edges, ResizeEdge::Right | ResizeEdge::TopRight | ResizeEdge::BottomRight) {
                    nw = (start_size.w + dx).max(200);
                }
                if matches!(edges, ResizeEdge::Bottom | ResizeEdge::BottomLeft | ResizeEdge::BottomRight) {
                    nh = (start_size.h + dy).max(120);
                }
                if matches!(edges, ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft) {
                    let cand_w = (start_size.w - dx).max(200);
                    nx = start_loc.x + (start_size.w - cand_w);
                    nw = cand_w;
                }
                if matches!(edges, ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight) {
                    let cand_h = (start_size.h - dy).max(120);
                    ny = start_loc.y + (start_size.h - cand_h);
                    nh = cand_h;
                }
                if let Some(win) = self.windows.iter().find(|w| w.id == *win_id).map(|w| w.window.clone()) {
                    if let Some(tl) = win.toplevel() {
                        tl.with_pending_state(|s| s.size = Some((nw, nh).into()));
                        tl.send_pending_configure();
                    }
                    self.space.map_element(win, (nx, ny), false);
                }
                return;
            }
            GrabMode::None => {}
        }

        // Update titlebar hover states
        for mw in &mut self.windows {
            mw.hovered_btn = None;
        }
        let under_win = self.top_window_under(clamped);
        if let Some((wid, win, wloc)) = &under_win {
            if let Some(mw) = self.windows.iter_mut().find(|m| m.id == *wid) {
                if mw.has_ssd && !mw.maximized && !mw.fullscreen {
                    mw.hovered_btn = SsdRenderer::hit_test_titlebar(*wloc, win.geometry().size, clamped);
                }
            }
        }

        // Update Shell UI hover only when pointer isn't over an open window
        if under_win.is_none() {
            self.ui.set_hover(clamped);
        } else {
            self.ui.clear_hover();
        }

        let target = self.surface_under(clamped);
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(ptr) = self.seat.get_pointer() {
            ptr.motion(
                self,
                target,
                &MotionEvent {
                    location: clamped,
                    serial,
                    time,
                },
            );
            ptr.frame(self);
        }
    }

    pub fn handle_pointer_button(&mut self, button: u32, state: ButtonState, time: u32) {
        self.needs_redraw = true;
        let loc = self.pointer_loc;
        let serial = SERIAL_COUNTER.next_serial();

        if state == ButtonState::Released && !matches!(self.grab, GrabMode::None) {
            self.grab = GrabMode::None;
            return;
        }

        if state == ButtonState::Pressed && button == 0x110 {
            // If a popup grab is active, forward straight through Seat pointer grab
            if self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) {
                if let Some(ptr) = self.seat.get_pointer() {
                    ptr.button(
                        self,
                        &ButtonEvent {
                            button,
                            state,
                            serial,
                            time,
                        },
                    );
                    ptr.frame(self);
                }
                return;
            }

            // 1. Check active window SSD titlebar or surface click
            if let Some((wid, win, wloc)) = self.top_window_under(loc) {
                self.focus_window(wid);

                let ssd_hit = self
                    .windows
                    .iter()
                    .find(|m| m.id == wid)
                    .filter(|m| m.has_ssd && !m.maximized && !m.fullscreen)
                    .and_then(|_| SsdRenderer::hit_test_titlebar(wloc, win.geometry().size, loc));

                if let Some(hit) = ssd_hit {
                    match hit {
                        TitlebarHit::Close => self.close_window(wid),
                        TitlebarHit::Minimize => self.set_window_minimized(wid, true),
                        TitlebarHit::Maximize => {
                            let is_max = self.windows.iter().find(|m| m.id == wid).is_some_and(|m| m.maximized);
                            self.set_window_maximized(wid, !is_max);
                        }
                        TitlebarHit::Drag => {
                            self.grab = GrabMode::Move {
                                win_id: wid,
                                start_ptr: loc,
                                start_loc: wloc,
                            };
                        }
                    }
                    return;
                }
            } else {
                // 2. Check Shell UI clicks (Dock + App Grid + Search Bar + Categories)
                if let Some(hit) = self.ui.hit_test(loc) {
                    self.focus_shell();
                    match hit {
                        UiHit::SearchBar => {
                            self.ui.search_focused = true;
                            self.ui.mark_grid_dirty();
                        }
                        UiHit::Category(cat_idx) => {
                            self.ui.selected_category = cat_idx;
                            self.ui.scroll_y = 0.0;
                            self.ui.mark_grid_dirty();
                        }
                        UiHit::AppTile(app_idx) => {
                            if let Some(app) = self.all_apps.get(app_idx) {
                                launch_app(&app.args, &self.socket_name);
                            }
                        }
                        UiHit::DockPinned(pin_idx) => {
                            if let Some(args) = self.ui.dock_entry_args(pin_idx) {
                                launch_app(&args, &self.socket_name);
                            }
                        }
                        UiHit::DockWindow(win_id) => {
                            let should_min = self.windows.iter().find(|m| m.id == win_id).is_some_and(|m| {
                                !m.minimized
                                    && m.window
                                        .toplevel()
                                        .is_some_and(|tl| tl.current_state().states.contains(xdg_toplevel::State::Activated))
                            });
                            if should_min {
                                self.set_window_minimized(win_id, true);
                            } else {
                                self.focus_window(win_id);
                            }
                        }
                        UiHit::DockGridToggle => {
                            self.ui.toggle_grid();
                        }
                        UiHit::GridBackground => {
                            self.ui.search_focused = true;
                            self.ui.mark_grid_dirty();
                        }
                    }
                    return;
                } else {
                    self.focus_shell();
                }
            }
        }

        if let Some(ptr) = self.seat.get_pointer() {
            ptr.button(
                self,
                &ButtonEvent {
                    button,
                    state,
                    serial,
                    time,
                },
            );
            ptr.frame(self);
        }
    }

    pub fn handle_pointer_axis(
        &mut self,
        dx: f64,
        dy: f64,
        discrete_x: i32,
        discrete_y: i32,
        source: Option<AxisSource>,
        time: u32,
    ) {
        self.needs_redraw = true;
        if self.top_window_under(self.pointer_loc).is_none() && self.ui.grid_visible {
            let step = if discrete_y != 0 {
                discrete_y as f32 * 48.0
            } else {
                dy as f32 * 2.5
            };
            self.ui.scroll(step);
            return;
        }
        if let Some(ptr) = self.seat.get_pointer() {
            let mut frame = AxisFrame::new(time).source(source.unwrap_or(AxisSource::Wheel));
            if dy.abs() > 0.01 {
                frame = frame.value(Axis::Vertical, dy);
            }
            if dx.abs() > 0.01 {
                frame = frame.value(Axis::Horizontal, dx);
            }
            if discrete_y != 0 {
                frame = frame.v120(Axis::Vertical, discrete_y * 120);
            }
            if discrete_x != 0 {
                frame = frame.v120(Axis::Horizontal, discrete_x * 120);
            }
            ptr.axis(self, frame);
            ptr.frame(self);
        }
    }

    pub fn handle_physical_key(&mut self, keycode: Keycode, state: KeyState, time: u32) {
        self.needs_redraw = true;
        let Some(kbd) = self.seat.get_keyboard() else {
            return;
        };
        if self.needs_keymap_restore {
            let _ = kbd.set_xkb_config(self, XkbConfig::default());
            self.needs_keymap_restore = false;
        }

        let serial = SERIAL_COUNTER.next_serial();
        let mut launch_match: Option<Vec<String>> = None;
        let mut action_to_run: Option<&'static str> = None;

        kbd.input::<(), _>(self, keycode, state, serial, time, |desk, mods, keysym_handle| {
            if state != KeyState::Pressed {
                return FilterResult::Forward;
            }
            let sym = keysym_handle.modified_sym();
            let raw_sym = keysym_handle.raw_latin_sym_or_raw_current_sym().unwrap_or(sym);

            // Global compositor hotkeys
            if matches!(raw_sym, Keysym::Super_L | Keysym::Super_R) {
                action_to_run = Some("toggle_grid");
                return FilterResult::Intercept(());
            }
            if mods.alt && raw_sym == Keysym::Tab {
                action_to_run = Some("cycle_windows");
                return FilterResult::Intercept(());
            }
            if mods.alt && raw_sym == Keysym::F4 {
                action_to_run = Some("close_active");
                return FilterResult::Intercept(());
            }

            // Forward to client if a Wayland window has keyboard focus
            let has_client_focus = desk
                .seat
                .get_keyboard()
                .and_then(|k| k.current_focus())
                .is_some();
            if has_client_focus {
                return FilterResult::Forward;
            }

            // Handle Shell UI keyboard input (App Grid search box)
            match sym {
                Keysym::Escape => action_to_run = Some("escape_shell"),
                Keysym::Return | Keysym::KP_Enter => {
                    if let Some(app) = desk.ui.top_search_match(&desk.all_apps) {
                        launch_match = Some(app.args.clone());
                    }
                }
                Keysym::BackSpace => {
                    desk.ui.on_backspace();
                }
                _ if !mods.ctrl && !mods.alt && !mods.logo => {
                    if let Some(ch) = sym.key_char() {
                        desk.ui.on_text_input(ch);
                    }
                }
                _ => {}
            }
            FilterResult::Intercept(())
        });

        self.apply_shell_key_action(action_to_run, launch_match);
    }

    /// Inject a sequence of non-ASCII Unicode characters via a temporary XKB keymap,
    /// or forward directly to the App Grid search bar when no client is focused.
    pub fn inject_unicode_chars(&mut self, chars: &[char], mut time: u32) -> u32 {
        use std::collections::HashMap;
        use std::io::{Seek, SeekFrom, Write};
        use std::os::fd::AsFd;
        use smithay::reexports::rustix;
        use smithay::reexports::wayland_server::protocol::wl_keyboard::{
            KeyState as WlKeyState, KeymapFormat as WlKeymapFormat,
        };

        self.needs_redraw = true;
        if chars.is_empty() {
            return time;
        }
        let kbd_handle = self.seat.get_keyboard();
        let client = kbd_handle
            .as_ref()
            .and_then(|kh| kh.current_focus())
            .and_then(|f| f.wl_surface().map(|s| s.into_owned()))
            .and_then(|surf| self.dh.get_client(surf.id()).ok());

        let (Some(kh), Some(cl)) = (kbd_handle, client) else {
            for &ch in chars {
                if !ch.is_control() {
                    self.ui.on_text_input(ch);
                }
            }
            return time;
        };

        let mut map: HashMap<char, u32> = HashMap::new();
        let mut kc_defs = String::new();
        let mut sym_defs = String::new();
        let mut next_xkb: u32 = 9;
        for &ch in chars {
            if map.contains_key(&ch) || next_xkb > 245 {
                continue;
            }
            let xkb_code = next_xkb;
            next_xkb += 1;
            let evdev_code = xkb_code - 8;
            let sym = format!("U{:04X}", ch as u32);
            kc_defs.push_str(&format!("    <K{evdev_code}> = {xkb_code};\n"));
            sym_defs.push_str(&format!("    key <K{evdev_code}> {{ [ {sym} ] }};\n"));
            map.insert(ch, evdev_code);
        }
        let max_kc = next_xkb.saturating_sub(1).max(9);
        let keymap = format!(
            "xkb_keymap {{\n\
             xkb_keycodes \"(unnamed)\" {{\n    minimum = 8;\n    maximum = {max_kc};\n{kc_defs}}};\n\
             xkb_types \"(unnamed)\" {{ include \"complete\" }};\n\
             xkb_compatibility \"(unnamed)\" {{ include \"complete\" }};\n\
             xkb_symbols \"(unnamed)\" {{\n{sym_defs}}};\n\
             }};\n"
        );
        let Ok(fd) = rustix::fs::memfd_create(c"amice-ctl-keymap", rustix::fs::MemfdFlags::CLOEXEC) else {
            return time;
        };
        let mut file = std::fs::File::from(fd);
        if file.write_all(keymap.as_bytes()).is_err() || file.seek(SeekFrom::Start(0)).is_err() {
            return time;
        }
        let size = keymap.len() as u32;
        for kbd in kh.client_keyboards(&cl) {
            kbd.keymap(WlKeymapFormat::XkbV1, file.as_fd(), size);
            let serial: u32 = SERIAL_COUNTER.next_serial().into();
            kbd.modifiers(serial, 0, 0, 0, 0);
        }
        for &ch in chars {
            if let Some(&evdev) = map.get(&ch) {
                let s1: u32 = SERIAL_COUNTER.next_serial().into();
                let s2: u32 = SERIAL_COUNTER.next_serial().into();
                for kbd in kh.client_keyboards(&cl) {
                    kbd.key(s1, time, evdev, WlKeyState::Pressed);
                    kbd.key(s2, time.wrapping_add(2), evdev, WlKeyState::Released);
                }
                time = time.wrapping_add(4);
            }
        }
        self.needs_keymap_restore = true;
        time
    }

    pub fn handle_shell_virtual_key(&mut self, sym: Keysym, utf8: &str, mods_depressed: u32) {
        self.needs_redraw = true;
        let mut launch_match = None;
        let mut action_to_run = None;
        let ctrl = (mods_depressed & 0x04) != 0;
        let alt = (mods_depressed & 0x08) != 0;
        let logo = (mods_depressed & 0x40) != 0;

        if matches!(sym, Keysym::Super_L | Keysym::Super_R) {
            action_to_run = Some("toggle_grid");
        } else if alt && sym == Keysym::Tab {
            action_to_run = Some("cycle_windows");
        } else if alt && sym == Keysym::F4 {
            action_to_run = Some("close_active");
        } else {
            match sym {
                Keysym::Escape => action_to_run = Some("escape_shell"),
                Keysym::Return | Keysym::KP_Enter => {
                    if let Some(app) = self.ui.top_search_match(&self.all_apps) {
                        launch_match = Some(app.args.clone());
                    }
                }
                Keysym::BackSpace => {
                    self.ui.on_backspace();
                }
                _ if !ctrl && !alt && !logo => {
                    for ch in utf8.chars() {
                        self.ui.on_text_input(ch);
                    }
                }
                _ => {}
            }
        }
        self.apply_shell_key_action(action_to_run, launch_match);
    }

    fn apply_shell_key_action(&mut self, action: Option<&'static str>, launch_match: Option<Vec<String>>) {
        if let Some(args) = launch_match {
            launch_app(&args, &self.socket_name);
            return;
        }
        match action {
            Some("toggle_grid") => {
                self.ui.toggle_grid();
                if self.ui.grid_visible {
                    self.focus_shell();
                }
            }
            Some("escape_shell") => {
                if !self.ui.search_text.is_empty() {
                    self.ui.search_text.clear();
                    self.ui.scroll_y = 0.0;
                    self.ui.mark_grid_dirty();
                } else {
                    self.ui.toggle_grid();
                }
            }
            Some("cycle_windows") => {
                let ids: Vec<u64> = self.windows.iter().map(|m| m.id).collect();
                if let Some(&first) = ids.first() {
                    let active_pos = self.windows.iter().position(|m| {
                        m.window
                            .toplevel()
                            .is_some_and(|tl| tl.current_state().states.contains(xdg_toplevel::State::Activated))
                    });
                    let next = match active_pos {
                        Some(p) => ids[(p + 1) % ids.len()],
                        None => first,
                    };
                    self.focus_window(next);
                }
            }
            Some("close_active") => {
                let active_id = self
                    .windows
                    .iter()
                    .find(|m| {
                        m.window
                            .toplevel()
                            .is_some_and(|tl| tl.current_state().states.contains(xdg_toplevel::State::Activated))
                    })
                    .map(|m| m.id);
                if let Some(aid) = active_id {
                    self.close_window(aid);
                }
            }
            _ => {}
        }
    }
}

// =========================================================================
// Core Smithay Handler Implementations
// =========================================================================

impl BufferHandler for DeskState {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl ShmHandler for DeskState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl OutputHandler for DeskState {}

impl FractionalScaleHandler for DeskState {}

impl CompositorHandler for DeskState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        self.needs_redraw = true;
        on_commit_buffer_handler::<Self>(surface);

        if let Some(mw_idx) = self
            .windows
            .iter()
            .position(|mw| mw.window.toplevel().is_some_and(|tl| tl.wl_surface() == surface))
        {
            self.windows[mw_idx].window.on_commit();
            let geo = self.windows[mw_idx].window.geometry();

            // Place newly mapped windows cleanly centered in the work area above the dock
            if !self.windows[mw_idx].initial_placed && geo.size.w > 0 && geo.size.h > 0 {
                self.windows[mw_idx].initial_placed = true;
                let out_sz = self.output_size();
                let work_h = (out_sz.h - 90).max(200);
                let top_pad = if self.windows[mw_idx].has_ssd {
                    SSD_TITLEBAR_HEIGHT
                } else {
                    0
                };
                if geo.size.w > out_sz.w || geo.size.h > work_h - top_pad {
                    let clamped_w = geo.size.w.min(out_sz.w);
                    let clamped_h = geo.size.h.min((work_h - top_pad).max(160));
                    if let Some(tl) = self.windows[mw_idx].window.toplevel() {
                        tl.with_pending_state(|s| s.size = Some((clamped_w, clamped_h).into()));
                        tl.send_pending_configure();
                    }
                }
                let eff_w = geo.size.w.min(out_sz.w);
                let eff_h = geo.size.h.min((work_h - top_pad).max(160));
                let cx = ((out_sz.w - eff_w) / 2).max(0);
                let cy = (((work_h - eff_h) / 2).max(top_pad + 4)).max(top_pad);
                let offset = ((mw_idx % 5) as i32) * 18;
                let max_x = (out_sz.w - eff_w).max(0);
                let max_y = (work_h - eff_h).max(top_pad);
                let loc = Point::from(((cx + offset).min(max_x).max(0), (cy + offset).min(max_y).max(top_pad)));
                self.windows[mw_idx].saved_loc = loc;
                let win = self.windows[mw_idx].window.clone();
                if !self.windows[mw_idx].maximized && !self.windows[mw_idx].fullscreen {
                    self.space.map_element(win, loc, true);
                }
                let wid = self.windows[mw_idx].id;
                self.focus_window(wid);
            }
        }

        if let Some(layer) = layer_map_for_output(&self.output)
            .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
            .cloned()
        {
            let initial_configured = with_states(surface, |states| {
                states
                    .data_map
                    .get::<smithay::wayland::shell::wlr_layer::LayerSurfaceData>()
                    .map(|d| d.lock().unwrap().initial_configure_sent)
                    .unwrap_or(false)
            });
            if !initial_configured {
                layer.layer_surface().send_configure();
            }
            layer_map_for_output(&self.output).arrange();
        }

        self.popups.commit(surface);
    }
}

impl XdgShellHandler for DeskState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.needs_redraw = true;
        let win_id = self.next_win_id;
        self.next_win_id += 1;

        surface.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Activated);
        });
        surface.send_configure();

        let window = Window::new_wayland_window(surface.clone());
        self.output.enter(surface.wl_surface());
        with_states(surface.wl_surface(), |states| {
            with_fractional_scale(states, |fs| fs.set_preferred_scale(1.0));
        });

        self.space.map_element(window.clone(), (120, 80), true);
        self.windows.push(ManagedWindow {
            id: win_id,
            window,
            minimized: false,
            maximized: false,
            fullscreen: false,
            has_ssd: false,
            initial_placed: false,
            saved_loc: (120, 80).into(),
            saved_size: None,
            hovered_btn: None,
        });
        self.focus_window(win_id);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.needs_redraw = true;
        if let Some(pos) = self
            .windows
            .iter()
            .position(|mw| mw.window.toplevel().is_some_and(|tl| tl == &surface))
        {
            let mw = self.windows.remove(pos);
            self.space.unmap_elem(&mw.window);
            self.ssd.remove(mw.id);
            let next_id = self
                .space
                .elements()
                .rev()
                .find_map(|w| self.windows.iter().find(|m| &m.window == w).map(|m| m.id));
            if let Some(nid) = next_id {
                self.focus_window(nid);
            } else {
                self.focus_shell();
            }
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(wid) = self.find_win_id_by_wl(surface.wl_surface()) {
            self.set_window_maximized(wid, true);
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(wid) = self.find_win_id_by_wl(surface.wl_surface()) {
            self.set_window_maximized(wid, false);
        }
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if let Some(wid) = self.find_win_id_by_wl(surface.wl_surface()) {
            self.set_window_minimized(wid, true);
        }
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _output: Option<WlOutput>) {
        if let Some(wid) = self.find_win_id_by_wl(surface.wl_surface()) {
            self.set_window_fullscreen(wid, true);
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        if let Some(wid) = self.find_win_id_by_wl(surface.wl_surface()) {
            self.set_window_fullscreen(wid, false);
        }
    }

    fn move_request(&mut self, surface: ToplevelSurface, _seat: WlSeat, _serial: Serial) {
        if let Some(wid) = self.find_win_id_by_wl(surface.wl_surface()) {
            if let Some(mw) = self.windows.iter().find(|m| m.id == wid) {
                let loc = self.space.element_location(&mw.window).unwrap_or(mw.saved_loc);
                self.grab = GrabMode::Move {
                    win_id: wid,
                    start_ptr: self.pointer_loc,
                    start_loc: loc,
                };
            }
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: WlSeat,
        _serial: Serial,
        edges: ResizeEdge,
    ) {
        if let Some(wid) = self.find_win_id_by_wl(surface.wl_surface()) {
            if let Some(mw) = self.windows.iter().find(|m| m.id == wid) {
                let loc = self.space.element_location(&mw.window).unwrap_or(mw.saved_loc);
                let sz = mw.window.geometry().size;
                self.grab = GrabMode::Resize {
                    win_id: wid,
                    start_ptr: self.pointer_loc,
                    start_loc: loc,
                    start_size: sz,
                    edges,
                };
            }
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain_popup(&surface);
        let _ = self.popups.track_popup(PopupKind::from(surface.clone()));
        let _ = surface.send_configure();
    }

    fn grab(&mut self, surface: PopupSurface, _seat: WlSeat, serial: Serial) {
        let popup = PopupKind::from(surface);
        if let Ok(root) = find_popup_root_surface(&popup) {
            let root_target = FocusTarget::from(root);
            if let Ok(mut grab) = self.popups.grab_popup(root_target, popup, &self.seat, serial) {
                if let Some(kbd) = self.seat.get_keyboard() {
                    if !kbd.is_grabbed() {
                        kbd.set_focus(self, grab.current_grab(), serial);
                    }
                }
                if let Some(ptr) = self.seat.get_pointer() {
                    ptr.set_grab(
                        self,
                        smithay::desktop::PopupPointerGrab::new(&grab),
                        serial,
                        smithay::input::pointer::Focus::Keep,
                    );
                }
                let _ = &mut grab;
            }
        }
    }

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|state| {
            let geo = positioner.get_geometry();
            state.geometry = geo;
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }
}

impl DeskState {
    fn unconstrain_popup(&self, popup: &PopupSurface) {
        let Ok(root) = find_popup_root_surface(&PopupKind::from(popup.clone())) else {
            return;
        };
        let Some(win) = self
            .windows
            .iter()
            .find(|mw| mw.window.toplevel().is_some_and(|tl| tl.wl_surface() == &root))
            .map(|mw| &mw.window)
        else {
            return;
        };
        let Some(win_geo) = self.space.element_geometry(win) else {
            return;
        };
        let out_sz = self.output_size();
        let target = Rectangle::new(
            (-win_geo.loc.x, -win_geo.loc.y).into(),
            out_sz,
        );
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}

impl XdgDecorationHandler for DeskState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        });
        toplevel.send_configure();
        if let Some(mw) = self
            .windows
            .iter_mut()
            .find(|m| m.window.toplevel().is_some_and(|tl| tl == &toplevel))
        {
            mw.has_ssd = true;
        }
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: zxdg_toplevel_decoration_v1::Mode) {
        let chosen = match mode {
            zxdg_toplevel_decoration_v1::Mode::ClientSide => zxdg_toplevel_decoration_v1::Mode::ClientSide,
            _ => zxdg_toplevel_decoration_v1::Mode::ServerSide,
        };
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(chosen);
        });
        toplevel.send_configure();
        if let Some(mw) = self
            .windows
            .iter_mut()
            .find(|m| m.window.toplevel().is_some_and(|tl| tl == &toplevel))
        {
            mw.has_ssd = chosen == zxdg_toplevel_decoration_v1::Mode::ServerSide;
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        });
        toplevel.send_configure();
        if let Some(mw) = self
            .windows
            .iter_mut()
            .find(|m| m.window.toplevel().is_some_and(|tl| tl == &toplevel))
        {
            mw.has_ssd = true;
        }
    }
}

impl SeatHandler for DeskState {
    type KeyboardFocus = FocusTarget;
    type PointerFocus = FocusTarget;
    type TouchFocus = FocusTarget;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&FocusTarget>) {
        let client = focused.and_then(|f| self.dh.get_client(f.0.id()).ok());
        set_data_device_focus(&self.dh, seat, client.clone());
        set_primary_focus(&self.dh, seat, client);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
    }
}

impl SelectionHandler for DeskState {
    type SelectionUserData = ();
}

impl DataDeviceHandler for DeskState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for DeskState {}
impl ServerDndGrabHandler for DeskState {}

impl PrimarySelectionHandler for DeskState {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}

impl XdgActivationHandler for DeskState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn request_activation(
        &mut self,
        _token: XdgActivationToken,
        _token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        if let Some(wid) = self.find_win_id_by_wl(&surface) {
            self.focus_window(wid);
        }
    }
}

impl WlrLayerShellHandler for DeskState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        _output: Option<WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        let out = self.output.clone();
        let mut map = layer_map_for_output(&out);
        let _ = map.map_layer(&LayerSurface::new(surface, namespace));
        map.arrange();
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        let out = self.output.clone();
        let mut map = layer_map_for_output(&out);
        let target = map
            .layers()
            .find(|l| l.layer_surface() == &surface)
            .cloned();
        if let Some(layer) = target {
            map.unmap_layer(&layer);
            map.arrange();
        }
    }
}

impl DmabufHandler for DeskState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(&mut self, _global: &DmabufGlobal, _dmabuf: Dmabuf, notifier: ImportNotifier) {
        let _ = notifier.successful::<DeskState>();
    }
}

impl smithay::wayland::tablet_manager::TabletSeatHandler for DeskState {}

// Protocol macro delegations
delegate_compositor!(DeskState);
delegate_shm!(DeskState);
delegate_dmabuf!(DeskState);
delegate_output!(DeskState);
delegate_seat!(DeskState);
delegate_xdg_shell!(DeskState);
delegate_xdg_decoration!(DeskState);
delegate_data_device!(DeskState);
delegate_primary_selection!(DeskState);
delegate_viewporter!(DeskState);
delegate_single_pixel_buffer!(DeskState);
delegate_fractional_scale!(DeskState);
delegate_xdg_activation!(DeskState);
delegate_cursor_shape!(DeskState);
delegate_layer_shell!(DeskState);

// wlr & virtual keyboard delegations
smithay::reexports::wayland_server::delegate_global_dispatch!(
    DeskState: [
        smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1: ()
    ] => ForeignToplevelManagerState
);
smithay::reexports::wayland_server::delegate_dispatch!(
    DeskState: [
        smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1: ()
    ] => ForeignToplevelManagerState
);
smithay::reexports::wayland_server::delegate_dispatch!(
    DeskState: [
        smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1: crate::desk::wlr::ForeignToplevelHandleData
    ] => ForeignToplevelManagerState
);

smithay::reexports::wayland_server::delegate_global_dispatch!(
    DeskState: [
        smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1: ()
    ] => ScreencopyState
);
smithay::reexports::wayland_server::delegate_dispatch!(
    DeskState: [
        smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1: ()
    ] => ScreencopyState
);
smithay::reexports::wayland_server::delegate_dispatch!(
    DeskState: [
        smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1: crate::desk::wlr::ScreencopyFrameData
    ] => ScreencopyState
);

smithay::reexports::wayland_server::delegate_global_dispatch!(
    DeskState: [
        smithay::reexports::wayland_protocols_wlr::virtual_pointer::v1::server::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1: ()
    ] => VirtualPointerState
);
smithay::reexports::wayland_server::delegate_dispatch!(
    DeskState: [
        smithay::reexports::wayland_protocols_wlr::virtual_pointer::v1::server::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1: ()
    ] => VirtualPointerState
);
smithay::reexports::wayland_server::delegate_dispatch!(
    DeskState: [
        smithay::reexports::wayland_protocols_wlr::virtual_pointer::v1::server::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1: crate::desk::wlr::VirtualPointerData
    ] => VirtualPointerState
);

smithay::reexports::wayland_server::delegate_global_dispatch!(
    DeskState: [
        smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1: ()
    ] => VirtualKeyboardState
);
smithay::reexports::wayland_server::delegate_dispatch!(
    DeskState: [
        smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1: ()
    ] => VirtualKeyboardState
);
smithay::reexports::wayland_server::delegate_dispatch!(
    DeskState: [
        smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1: crate::desk::wlr::VirtualKeyboardData
    ] => VirtualKeyboardState
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_rect_occluded_handles_partial_and_multi_cover() {
        let target = Rectangle::new((100, 100).into(), (200, 100).into());
        // Left half covered -> not fully occluded
        let left = Rectangle::new((100, 100).into(), (100, 100).into());
        assert!(!is_rect_occluded(target, &[left]));
        // Left + right halves together cover target completely
        let right = Rectangle::new((200, 100).into(), (100, 100).into());
        assert!(is_rect_occluded(target, &[left, right]));
    }

    #[test]
    fn agent_control_handles_auto_lease_and_explicit_lock() {
        let mut ac = AgentControlState {
            active: false,
            explicit_hold: false,
            last_activity: std::time::Instant::now(),
            lease_duration: std::time::Duration::from_millis(20),
        };
        assert_eq!(ac.mode_str(), "user");
        assert!(ac.engage_auto());
        assert!(ac.active);
        assert_eq!(ac.mode_str(), "auto");

        // After lease expires without explicit hold, auto control releases
        ac.last_activity -= std::time::Duration::from_millis(30);
        assert!(ac.refresh());
        assert!(!ac.active);
        assert_eq!(ac.mode_str(), "user");

        // Explicit hold survives past lease timeout until explicitly released
        assert!(ac.set_explicit(true));
        ac.last_activity -= std::time::Duration::from_secs(60);
        assert!(!ac.refresh());
        assert!(ac.active);
        assert_eq!(ac.mode_str(), "explicit");
        assert!(ac.set_explicit(false));
        assert!(!ac.active);
    }
}
