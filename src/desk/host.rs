//! Pure Wayland + EGL host window backend for `amice-desk`.
//! Connects directly to the host Wayland compositor using `wayland-client`,
//! `xdg-shell`, and `wayland-egl` + `smithay::backend::egl`, replacing `winit`,
//! `smithay-client-toolkit`, `x11rb`, `x11-dl`, and `wayland-cursor`.

use std::ffi::c_void;
use std::os::fd::{AsRawFd, RawFd};
use std::sync::Arc;
use std::time::Instant;

use smithay::backend::egl::context::{GlAttributes, PixelFormatRequirements};
use smithay::backend::egl::display::{EGLDisplay, EGLDisplayHandle};
use smithay::backend::egl::native::{EGLNativeDisplay, EGLNativeSurface, EGLPlatform};
use smithay::backend::egl::{ffi, wrap_egl_call_ptr, EGLContext, EGLError, EGLSurface};
use smithay::backend::input::{AxisSource, ButtonState, KeyState, Keycode};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTarget};
use smithay::backend::renderer::Bind;
use smithay::backend::SwapBuffersError;
use smithay::egl_platform;
use smithay::utils::{Logical, Physical, Point, Rectangle, Size};
use wayland_client::backend::ReadEventsGuard;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_egl::WlEglSurface;
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

#[derive(Debug)]
pub enum HostEvent {
    Resized { width: i32, height: i32 },
    CloseRequested,
    Focus,
    Redraw,
    Keyboard {
        keycode: Keycode,
        state: KeyState,
        time_msec: u32,
    },
    PointerMotion {
        loc: Point<f64, Logical>,
        time_msec: u32,
    },
    PointerButton {
        button: u32,
        state: ButtonState,
        time_msec: u32,
    },
    PointerAxis {
        dx: f64,
        dy: f64,
        discrete_x: i32,
        discrete_y: i32,
        source: Option<AxisSource>,
        time_msec: u32,
    },
}

struct HostEglDisplay {
    // Kept alive so libwayland's wl_display stays valid until EGLDisplay drops.
    _conn: Connection,
    display_ptr: *mut c_void,
}

unsafe impl Send for HostEglDisplay {}

impl EGLNativeDisplay for HostEglDisplay {
    fn supported_platforms(&self) -> Vec<EGLPlatform<'_>> {
        vec![
            egl_platform!(
                PLATFORM_WAYLAND_KHR,
                self.display_ptr,
                &["EGL_KHR_platform_wayland"]
            ),
            egl_platform!(
                PLATFORM_WAYLAND_EXT,
                self.display_ptr,
                &["EGL_EXT_platform_wayland"]
            ),
        ]
    }

    fn identifier(&self) -> Option<String> {
        Some("amice-host-wayland".into())
    }
}

static HOST_SURFACE_ATTRIBS: [i32; 3] = [
    ffi::egl::RENDER_BUFFER as i32,
    ffi::egl::BACK_BUFFER as i32,
    ffi::egl::NONE as i32,
];

struct HostEglSurface(WlEglSurface);

unsafe impl EGLNativeSurface for HostEglSurface {
    unsafe fn create(
        &self,
        display: &Arc<EGLDisplayHandle>,
        config_id: ffi::egl::types::EGLConfig,
    ) -> Result<*const c_void, EGLError> {
        wrap_egl_call_ptr(|| unsafe {
            ffi::egl::CreatePlatformWindowSurfaceEXT(
                display.handle,
                config_id,
                self.0.ptr() as *mut _,
                HOST_SURFACE_ATTRIBS.as_ptr(),
            )
        })
    }

    fn resize(&self, width: i32, height: i32, dx: i32, dy: i32) -> bool {
        self.0.resize(width, height, dx, dy);
        true
    }

    fn identifier(&self) -> Option<String> {
        Some("amice-host-wayland".into())
    }
}

#[derive(Default)]
struct PendingAxis {
    dx: f64,
    dy: f64,
    discrete_x: i32,
    discrete_y: i32,
    v120_x: i32,
    v120_y: i32,
    source: Option<AxisSource>,
    time_msec: u32,
    active: bool,
}

struct HostWaylandState {
    compositor: Option<WlCompositor>,
    wm_base: Option<XdgWmBase>,
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    keyboard: Option<WlKeyboard>,
    surface: Option<WlSurface>,
    _xdg_surface: Option<XdgSurface>,
    _toplevel: Option<XdgToplevel>,

    width: i32,
    height: i32,
    pending_configure_size: Option<(i32, i32)>,
    configured: bool,

    hide_host_cursor: bool,
    start_time: Instant,
    pressed_scancodes: Vec<u32>,
    pending_axis: PendingAxis,
    events: Vec<HostEvent>,
}

impl HostWaylandState {
    fn now_msec(&self) -> u32 {
        self.start_time.elapsed().as_millis() as u32
    }

    fn flush_pending_axis(&mut self) {
        if !self.pending_axis.active {
            return;
        }
        let ax = std::mem::take(&mut self.pending_axis);
        let discrete_x = if ax.v120_x != 0 {
            (ax.v120_x as f64 / 120.0).round() as i32
        } else {
            ax.discrete_x
        };
        let discrete_y = if ax.v120_y != 0 {
            (ax.v120_y as f64 / 120.0).round() as i32
        } else {
            ax.discrete_y
        };
        let dx = if ax.dx == 0.0 && ax.v120_x != 0 {
            ax.v120_x as f64 * (15.0 / 120.0)
        } else {
            ax.dx
        };
        let dy = if ax.dy == 0.0 && ax.v120_y != 0 {
            ax.v120_y as f64 * (15.0 / 120.0)
        } else {
            ax.dy
        };
        if dx != 0.0 || dy != 0.0 || discrete_x != 0 || discrete_y != 0 {
            self.events.push(HostEvent::PointerAxis {
                dx,
                dy,
                discrete_x,
                discrete_y,
                source: ax.source,
                time_msec: ax.time_msec,
            });
        }
    }
}

impl Dispatch<WlRegistry, ()> for HostWaylandState {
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
                "wl_compositor" => {
                    if state.compositor.is_none() {
                        state.compositor =
                            Some(registry.bind::<WlCompositor, _, _>(name, version.min(6), qh, ()));
                    }
                }
                "xdg_wm_base" => {
                    if state.wm_base.is_none() {
                        state.wm_base =
                            Some(registry.bind::<XdgWmBase, _, _>(name, version.min(5), qh, ()));
                    }
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat =
                        Some(registry.bind::<WlSeat, _, _>(name, version.min(8), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlCompositor, ()> for HostWaylandState {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: <WlCompositor as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for HostWaylandState {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgWmBase, ()> for HostWaylandState {
    fn event(
        _: &mut Self,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for HostWaylandState {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            state.configured = true;
            if let Some((w, h)) = state.pending_configure_size.take() {
                if w > 0 && h > 0 && (w != state.width || h != state.height) {
                    state.width = w;
                    state.height = h;
                    state.events.push(HostEvent::Resized {
                        width: w,
                        height: h,
                    });
                }
            }
            state.events.push(HostEvent::Redraw);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for HostWaylandState {
    fn event(
        state: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                if width > 0 && height > 0 {
                    state.pending_configure_size = Some((width.max(320), height.max(240)));
                }
            }
            xdg_toplevel::Event::Close => {
                state.events.push(HostEvent::CloseRequested);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for HostWaylandState {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) {
                if state.pointer.is_none() {
                    state.pointer = Some(seat.get_pointer(qh, ()));
                }
            } else if let Some(ptr) = state.pointer.take() {
                ptr.release();
            }

            if caps.contains(wl_seat::Capability::Keyboard) {
                if state.keyboard.is_none() {
                    state.keyboard = Some(seat.get_keyboard(qh, ()));
                }
            } else if let Some(kbd) = state.keyboard.take() {
                kbd.release();
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for HostWaylandState {
    fn event(
        state: &mut Self,
        pointer: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface_x,
                surface_y,
                ..
            } => {
                if state.hide_host_cursor {
                    pointer.set_cursor(serial, None, 0, 0);
                }
                let time_msec = state.now_msec();
                state.events.push(HostEvent::PointerMotion {
                    loc: Point::from((surface_x, surface_y)),
                    time_msec,
                });
            }
            wl_pointer::Event::Leave { .. } => {
                state.pending_axis = PendingAxis::default();
            }
            wl_pointer::Event::Motion {
                time,
                surface_x,
                surface_y,
            } => {
                state.events.push(HostEvent::PointerMotion {
                    loc: Point::from((surface_x, surface_y)),
                    time_msec: time,
                });
            }
            wl_pointer::Event::Button {
                time,
                button,
                state: WEnum::Value(btn_state),
                ..
            } => {
                let st = match btn_state {
                    wl_pointer::ButtonState::Pressed => ButtonState::Pressed,
                    wl_pointer::ButtonState::Released => ButtonState::Released,
                    _ => return,
                };
                state.events.push(HostEvent::PointerButton {
                    button,
                    state: st,
                    time_msec: time,
                });
            }
            wl_pointer::Event::AxisSource {
                axis_source: WEnum::Value(src),
            } => {
                state.pending_axis.source = match src {
                    wl_pointer::AxisSource::Wheel => Some(AxisSource::Wheel),
                    wl_pointer::AxisSource::Finger => Some(AxisSource::Finger),
                    wl_pointer::AxisSource::Continuous => Some(AxisSource::Continuous),
                    wl_pointer::AxisSource::WheelTilt => Some(AxisSource::WheelTilt),
                    _ => None,
                };
            }
            wl_pointer::Event::Axis {
                time,
                axis: WEnum::Value(axis),
                value,
            } => {
                state.pending_axis.active = true;
                state.pending_axis.time_msec = time;
                match axis {
                    wl_pointer::Axis::VerticalScroll => state.pending_axis.dy += value,
                    wl_pointer::Axis::HorizontalScroll => state.pending_axis.dx += value,
                    _ => {}
                }
            }
            wl_pointer::Event::AxisDiscrete {
                axis: WEnum::Value(axis),
                discrete,
            } => {
                state.pending_axis.active = true;
                match axis {
                    wl_pointer::Axis::VerticalScroll => state.pending_axis.discrete_y += discrete,
                    wl_pointer::Axis::HorizontalScroll => state.pending_axis.discrete_x += discrete,
                    _ => {}
                }
            }
            wl_pointer::Event::AxisValue120 {
                axis: WEnum::Value(axis),
                value120,
            } => {
                state.pending_axis.active = true;
                match axis {
                    wl_pointer::Axis::VerticalScroll => state.pending_axis.v120_y += value120,
                    wl_pointer::Axis::HorizontalScroll => state.pending_axis.v120_x += value120,
                    _ => {}
                }
            }
            wl_pointer::Event::AxisStop { time, .. } => {
                if !state.pending_axis.active {
                    state.pending_axis.time_msec = time;
                }
            }
            wl_pointer::Event::Frame => {
                state.flush_pending_axis();
            }
            _ => {}
        }
    }
}

impl Dispatch<WlKeyboard, ()> for HostWaylandState {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { .. } => {
                state.events.push(HostEvent::Focus);
            }
            wl_keyboard::Event::Leave { .. } => {
                let time_msec = state.now_msec();
                for scancode in state.pressed_scancodes.drain(..) {
                    state.events.push(HostEvent::Keyboard {
                        keycode: (scancode + 8).into(),
                        state: KeyState::Released,
                        time_msec,
                    });
                }
                state.events.push(HostEvent::Focus);
            }
            wl_keyboard::Event::Key {
                time,
                key,
                state: WEnum::Value(key_state),
                ..
            } => {
                let kst = match key_state {
                    wl_keyboard::KeyState::Pressed => {
                        if !state.pressed_scancodes.contains(&key) {
                            state.pressed_scancodes.push(key);
                        }
                        KeyState::Pressed
                    }
                    wl_keyboard::KeyState::Released => {
                        state.pressed_scancodes.retain(|&k| k != key);
                        KeyState::Released
                    }
                    _ => return,
                };
                state.events.push(HostEvent::Keyboard {
                    keycode: (key + 8).into(),
                    state: kst,
                    time_msec: time,
                });
            }
            _ => {}
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

const POLLIN: i16 = 0x0001;

fn poll_fds(fds: &mut [PollFd], timeout_ms: i32) -> std::io::Result<usize> {
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: usize, timeout: i32) -> i32;
    }
    loop {
        let rc = unsafe { poll(fds.as_mut_ptr(), fds.len(), timeout_ms) };
        if rc >= 0 {
            return Ok(rc as usize);
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

fn read_and_dispatch(
    guard: ReadEventsGuard,
    queue: &mut EventQueue<HostWaylandState>,
    wl_state: &mut HostWaylandState,
) -> Result<(), Box<dyn std::error::Error>> {
    match guard.read() {
        Ok(_) => {
            queue.dispatch_pending(wl_state)?;
        }
        Err(wayland_client::backend::WaylandError::Io(ref e))
            if e.kind() == std::io::ErrorKind::WouldBlock => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// Host Wayland window + hardware EGL/GLES renderer backend.
///
/// Field drop order matters: `renderer` and `egl_surface` (`WlEglSurface`)
/// must be dropped BEFORE `wl_state` (`WlSurface`) and `_egl_display` (`EGLDisplay`).
pub struct HostBackend {
    renderer: GlesRenderer,
    egl_surface: EGLSurface,
    _egl_display: EGLDisplay,
    damage_tracking: bool,
    bind_size: Option<Size<i32, Physical>>,
    wl_state: HostWaylandState,
    queue: EventQueue<HostWaylandState>,
    conn: Connection,
}

impl HostBackend {
    pub fn connect_and_open(
        width: i32,
        height: i32,
        title: &str,
        app_id: &str,
        hide_host_cursor: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let conn = Connection::connect_to_env().map_err(|e| {
            format!(
                "Failed connecting to host Wayland display (check WAYLAND_DISPLAY / XDG_RUNTIME_DIR): {e}"
            )
        })?;
        let mut queue: EventQueue<HostWaylandState> = conn.new_event_queue();
        let qh = queue.handle();

        let mut wl_state = HostWaylandState {
            compositor: None,
            wm_base: None,
            seat: None,
            pointer: None,
            keyboard: None,
            surface: None,
            _xdg_surface: None,
            _toplevel: None,
            width,
            height,
            pending_configure_size: None,
            configured: false,
            hide_host_cursor,
            start_time: Instant::now(),
            pressed_scancodes: Vec::new(),
            pending_axis: PendingAxis::default(),
            events: Vec::new(),
        };

        let _registry = conn.display().get_registry(&qh, ());
        queue.roundtrip(&mut wl_state)?;
        // Dispatch seat capabilities advertised after binding wl_seat.
        queue.roundtrip(&mut wl_state)?;

        let compositor = wl_state
            .compositor
            .as_ref()
            .ok_or("Host Wayland compositor missing wl_compositor")?
            .clone();
        let wm_base = wl_state
            .wm_base
            .as_ref()
            .ok_or("Host Wayland compositor missing xdg_wm_base")?
            .clone();

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_title(title.to_string());
        toplevel.set_app_id(app_id.to_string());
        toplevel.set_min_size(320, 240);
        // Never attach a buffer until initial xdg_surface.configure is acked.
        surface.commit();

        wl_state.surface = Some(surface.clone());
        wl_state._xdg_surface = Some(xdg_surface);
        wl_state._toplevel = Some(toplevel);

        while !wl_state.configured {
            queue.blocking_dispatch(&mut wl_state)?;
        }

        let init_w = wl_state.width.max(320);
        let init_h = wl_state.height.max(240);

        let egl_display = unsafe {
            EGLDisplay::new(HostEglDisplay {
                _conn: conn.clone(),
                display_ptr: conn.backend().display_ptr() as *mut c_void,
            })?
        };
        let gl_attrs = GlAttributes {
            version: (3, 0),
            profile: None,
            debug: cfg!(debug_assertions),
            vsync: false,
        };
        let egl_context = EGLContext::new_with_config(
            &egl_display,
            gl_attrs,
            PixelFormatRequirements::_8_bit(),
        )
        .or_else(|_| {
            EGLContext::new_with_config(
                &egl_display,
                gl_attrs,
                PixelFormatRequirements::_10_bit(),
            )
        })?;

        let wl_egl = WlEglSurface::new(surface.id(), init_w, init_h)?;
        let egl_surface = unsafe {
            EGLSurface::new(
                &egl_display,
                egl_context
                    .pixel_format()
                    .ok_or("EGL context missing pixel format")?,
                egl_context.config_id(),
                HostEglSurface(wl_egl),
            )?
        };

        unsafe {
            let _ = egl_context.make_current_with_surface(&egl_surface);
            ffi::egl::SwapInterval(**egl_display.get_display_handle(), 0);
            let _ = egl_context.unbind();
        }

        let renderer = unsafe { GlesRenderer::new(egl_context)? };
        let damage_tracking = egl_display.supports_damage();

        Ok(Self {
            renderer,
            egl_surface,
            _egl_display: egl_display,
            damage_tracking,
            bind_size: None,
            wl_state,
            queue,
            conn,
        })
    }

    pub fn window_size(&self) -> Size<i32, Physical> {
        Size::from((self.wl_state.width, self.wl_state.height))
    }

    pub fn renderer(&mut self) -> &mut GlesRenderer {
        &mut self.renderer
    }

    pub fn egl_display(&self) -> &EGLDisplay {
        &self._egl_display
    }

    pub fn bind(&mut self) -> Result<(&mut GlesRenderer, GlesTarget<'_>), SwapBuffersError> {
        let size = self.window_size();
        if Some(size) != self.bind_size {
            self.egl_surface.resize(size.w, size.h, 0, 0);
        }
        self.bind_size = Some(size);
        let fb = self.renderer.bind(&mut self.egl_surface)?;
        Ok((&mut self.renderer, fb))
    }

    pub fn submit(
        &mut self,
        damage: Option<&[Rectangle<i32, Physical>]>,
    ) -> Result<(), SwapBuffersError> {
        let mut flipped = match damage {
            Some(rects) if self.damage_tracking && !rects.is_empty() => {
                let bind_size = self
                    .bind_size
                    .expect("submitting without binding host EGL surface");
                Some(
                    rects
                        .iter()
                        .map(|r| {
                            Rectangle::new(
                                (r.loc.x, bind_size.h - r.loc.y - r.size.h).into(),
                                r.size,
                            )
                        })
                        .collect::<Vec<_>>(),
                )
            }
            _ => None,
        };
        self.egl_surface.swap_buffers(flipped.as_deref_mut())?;
        let _ = self.conn.flush();
        Ok(())
    }

    pub fn pump_events(&mut self) -> Result<Vec<HostEvent>, Box<dyn std::error::Error>> {
        let _ = self.conn.flush();
        self.queue.dispatch_pending(&mut self.wl_state)?;
        if let Some(guard) = self.queue.prepare_read() {
            let mut pfd = [PollFd {
                fd: guard.connection_fd().as_raw_fd(),
                events: POLLIN,
                revents: 0,
            }];
            if poll_fds(&mut pfd, 0)? > 0 && pfd[0].revents != 0 {
                read_and_dispatch(guard, &mut self.queue, &mut self.wl_state)?;
            }
        }
        Ok(std::mem::take(&mut self.wl_state.events))
    }

    /// Wait until either the host Wayland socket, the nested Wayland display,
    /// the listening socket, or an optional control fd has activity (or `timeout_ms` elapses).
    pub fn wait_idle(
        &mut self,
        nested_display_fd: RawFd,
        listener_fd: RawFd,
        extra_fd: Option<RawFd>,
        timeout_ms: i32,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if self.queue.dispatch_pending(&mut self.wl_state)? > 0
            || !self.wl_state.events.is_empty()
        {
            return Ok(());
        }
        let _ = self.conn.flush();
        let Some(guard) = self.queue.prepare_read() else {
            return Ok(());
        };
        let mut fds = Vec::with_capacity(4);
        fds.push(PollFd {
            fd: guard.connection_fd().as_raw_fd(),
            events: POLLIN,
            revents: 0,
        });
        fds.push(PollFd {
            fd: nested_display_fd,
            events: POLLIN,
            revents: 0,
        });
        fds.push(PollFd {
            fd: listener_fd,
            events: POLLIN,
            revents: 0,
        });
        if let Some(efd) = extra_fd {
            fds.push(PollFd {
                fd: efd,
                events: POLLIN,
                revents: 0,
            });
        }
        if poll_fds(&mut fds, timeout_ms)? > 0 && fds[0].revents != 0 {
            read_and_dispatch(guard, &mut self.queue, &mut self.wl_state)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axis_frame_prefers_v120_and_resets_state() {
        let mut st = HostWaylandState {
            compositor: None,
            wm_base: None,
            seat: None,
            pointer: None,
            keyboard: None,
            surface: None,
            _xdg_surface: None,
            _toplevel: None,
            width: 1280,
            height: 720,
            pending_configure_size: None,
            configured: true,
            hide_host_cursor: true,
            start_time: Instant::now(),
            pressed_scancodes: Vec::new(),
            pending_axis: PendingAxis {
                dx: 0.0,
                dy: 15.0,
                discrete_x: 0,
                discrete_y: 2,
                v120_x: 0,
                v120_y: -120,
                source: Some(AxisSource::Wheel),
                time_msec: 42,
                active: true,
            },
            events: Vec::new(),
        };
        st.flush_pending_axis();
        assert!(!st.pending_axis.active);
        assert_eq!(st.events.len(), 1);
        match st.events[0] {
            HostEvent::PointerAxis {
                dx,
                dy,
                discrete_x,
                discrete_y,
                source,
                time_msec,
            } => {
                assert_eq!(dx, 0.0);
                assert_eq!(dy, 15.0);
                assert_eq!(discrete_x, 0);
                assert_eq!(discrete_y, -1);
                assert_eq!(source, Some(AxisSource::Wheel));
                assert_eq!(time_msec, 42);
            }
            _ => panic!("expected PointerAxis"),
        }
    }
}
