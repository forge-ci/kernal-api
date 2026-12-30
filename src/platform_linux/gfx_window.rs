//! Linux native top-level window host for `gfx-egui` (Wayland `xdg_shell` and X11).
//!
//! Eliminates `winit` by driving Wayland windows via `smithay-client-toolkit`
//! (`XdgShell` + `WlShm` + `calloop`) when `WAYLAND_DISPLAY` is set, and X11
//! windows via `x11rb` + `poll(2)` when `DISPLAY` is set.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::data_device_manager::data_device::{DataDevice, DataDeviceHandler};
use smithay_client_toolkit::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use smithay_client_toolkit::data_device_manager::data_source::{
    CopyPasteSource, DataSourceHandler,
};
use smithay_client_toolkit::data_device_manager::DataDeviceManagerState;
use smithay_client_toolkit::data_device_manager::WritePipe;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::ping::make_ping;
use smithay_client_toolkit::reexports::calloop::{EventLoop, LoopHandle, PostAction};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::{
    wl_data_device, wl_data_device_manager::DndAction, wl_data_source, wl_keyboard, wl_output,
    wl_pointer, wl_seat, wl_shm, wl_surface,
};
use smithay_client_toolkit::reexports::client::{Connection, Dispatch, QueueHandle, WEnum};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::pointer::{
    PointerEvent, PointerEventKind, PointerHandler, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT,
};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::xdg::window::{
    Window, WindowConfigure, WindowDecorations, WindowHandler,
};
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_dispatch2, delegate_registry, registry_handlers};
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageData, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _,
    CreateGCAux, CreateWindowAux, EventMask, ImageFormat, KeyButMask, PropMode, StackMode,
    WindowClass, CLIENT_MESSAGE_EVENT,
};
use x11rb::protocol::Event as XEvent;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::gfx::{GfxError, GfxErrorKind};
use zeroize::Zeroizing;

use crate::gfx_egui::runner::{FrameHost, NativeWindowSpec};

use super::gfx_clipboard::{
    paste_mime_type, read_pipe_chunk, utf8_text, write_selection, PipeRead, X11Clipboard,
    COPY_MIME_TYPES,
};
use super::gfx_dock::{key_repeats, next_repeat, Repeat, REPEAT};
use super::gfx_keymap::{evdev_to_egui_key, x11_keysym_to_egui, Keymap};

fn backend_error(error: impl std::fmt::Display) -> GfxError {
    GfxError::new(GfxErrorKind::Backend, error.to_string())
}

/// Convert premultiplied RGBA8 pixels into little-endian BGRA8 (`Argb8888` / X11 `ZPixmap`).
pub(crate) fn rgba_to_bgra(rgba: &[u8], out: &mut Vec<u8>) {
    out.resize(rgba.len(), 0);
    swizzle_into(rgba, out);
}

fn swizzle_into(rgba: &[u8], out: &mut [u8]) {
    for (src, dst) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<4>().0)
    {
        // Express the exchange as word operations so LLVM can process
        // several pixels per vector, even without a byte-shuffle instruction.
        let pixel = u32::from_le_bytes(*src);
        *dst = ((pixel & 0xff00_ff00) | (pixel & 0x00ff_00ff).rotate_left(16)).to_le_bytes();
    }
}

/// Run a top-level Linux window on Wayland (`WAYLAND_DISPLAY`) or X11 (`DISPLAY`).
pub(crate) fn run(spec: NativeWindowSpec, host: FrameHost) -> Result<(), GfxError> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        run_wayland(spec, host)
    } else if std::env::var_os("DISPLAY").is_some() {
        run_x11(spec, host)
    } else {
        Err(backend_error("neither WAYLAND_DISPLAY nor DISPLAY is set"))
    }
}

struct X11WakePipe {
    read_fd: OwnedFd,
    write_fd: Arc<OwnedFd>,
}

impl X11WakePipe {
    fn new() -> Result<Self, GfxError> {
        let mut fds = [0 as libc::c_int; 2];
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return Err(backend_error(std::io::Error::last_os_error()));
        }
        // SAFETY: `pipe2` returned two valid owned file descriptors.
        Ok(Self {
            read_fd: unsafe { OwnedFd::from_raw_fd(fds[0]) },
            write_fd: Arc::new(unsafe { OwnedFd::from_raw_fd(fds[1]) }),
        })
    }

    fn drain(&self) {
        let mut buf = [0u8; 64];
        loop {
            let n =
                unsafe { libc::read(self.read_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }
}

#[path = "gfx_window/shm.rs"]
mod shm;

struct Region<'a> {
    rgba: &'a [u8],
    stride: usize,
    left: usize,
    top: usize,
    row_bytes: usize,
}

impl Region<'_> {
    fn pack(&self, skip: usize, out: &mut [u8]) {
        for (i, dst) in out.chunks_exact_mut(self.row_bytes).enumerate() {
            let start = (self.top + skip + i) * self.stride + self.left * 4;
            swizzle_into(&self.rgba[start..start + self.row_bytes], dst);
        }
    }
}

#[derive(Default)]
struct X11Upload<'a> {
    size: [u32; 2],
    shared: shm::Transfer<'a>,
    packed: Vec<u8>,
}

impl<'a> X11Upload<'a> {
    fn changes(&mut self, size: [u32; 2], damage: Option<[usize; 4]>) -> Option<[usize; 4]> {
        let [width, height] = size.map(|n| n as usize);
        let full = [0, 0, width, height];
        if self.size != size {
            self.size = size;
            return Some(full);
        }
        let [left, top, right, bottom] = damage.unwrap_or(full);
        let right = right.min(width);
        let bottom = bottom.min(height);
        (left < right && top < bottom).then_some([left, top, right, bottom])
    }

    /// The live host and benchmark share this path. Return the time at
    /// which painting finished, immediately before issuing any uploads.
    fn render(
        &mut self,
        conn: &'a RustConnection,
        (win, gc, depth): (u32, u32, u8),
        host: &mut FrameHost,
        size: [u32; 2],
        scale: f32,
    ) -> Result<Instant, GfxError> {
        if size.contains(&0) {
            return Ok(Instant::now());
        }
        let [w, h] = size;
        if !self.shared.ready() {
            self.size = [0, 0];
        }
        if let Some((output, allocated)) = self.shared.frame(conn, size) {
            let fresh = allocated || self.size != size;
            let damage = host.render_bgra(w, h, scale, output, fresh);
            let painted = Instant::now();
            if let Some(bounds) = self.changes(size, if fresh { None } else { damage }) {
                self.shared.send(win, gc, depth, size, bounds)?;
            }
            conn.flush().map_err(backend_error)?;
            return Ok(painted);
        }

        let (rgba, damage) = host.render_damaged(w, h, scale);
        let painted = Instant::now();
        let Some([left, top, right, bottom]) = self.changes(size, damage) else {
            conn.flush().map_err(backend_error)?;
            return Ok(painted);
        };
        let row_bytes = (right - left) * 4;
        let region = Region {
            rgba,
            stride: size[0] as usize * 4,
            left,
            top,
            row_bytes,
        };
        // Allow for the PutImage header and the extended length word.
        // Bound the scratch buffer even on servers supporting BIG-REQUESTS.
        let limit = conn
            .maximum_request_bytes()
            .saturating_sub(28)
            .min(256 * 1024);
        let max_rows = (limit / row_bytes).max(1);
        let width = u16::try_from(right - left).map_err(backend_error)?;
        let x = i16::try_from(left).map_err(backend_error)?;
        for y in (top..bottom).step_by(max_rows) {
            let rows = max_rows.min(bottom - y);
            self.packed.resize(rows * row_bytes, 0);
            region.pack(y - top, &mut self.packed);
            conn.put_image(
                ImageFormat::Z_PIXMAP,
                win,
                gc,
                width,
                u16::try_from(rows).map_err(backend_error)?,
                x,
                i16::try_from(y).map_err(backend_error)?,
                0,
                depth,
                &self.packed,
            )
            .map_err(backend_error)?;
        }
        conn.flush().map_err(backend_error)?;
        Ok(painted)
    }
}

struct X11Atoms {
    wm_delete: u32,
    net_active_window: u32,
    wm_hints: u32,
}

struct X11Keymap {
    min_keycode: u8,
    keysyms_per_keycode: usize,
    keysyms: Vec<u32>,
}

impl X11Keymap {
    fn fetch(conn: &RustConnection) -> Option<Self> {
        let setup = conn.setup();
        let min = setup.min_keycode;
        let count = setup.max_keycode.saturating_sub(min).saturating_add(1);
        let reply = conn.get_keyboard_mapping(min, count).ok()?.reply().ok()?;
        Some(Self {
            min_keycode: min,
            keysyms_per_keycode: usize::from(reply.keysyms_per_keycode),
            keysyms: reply.keysyms,
        })
    }

    fn keysym(&self, keycode: u8, shift: bool, caps_lock: bool) -> u32 {
        if self.keysyms_per_keycode == 0 || keycode < self.min_keycode {
            return 0;
        }
        let base = usize::from(keycode - self.min_keycode) * self.keysyms_per_keycode;
        let unshifted = self.keysyms.get(base).copied().unwrap_or(0);
        let shifted = if self.keysyms_per_keycode > 1 {
            self.keysyms.get(base + 1).copied().unwrap_or(0)
        } else {
            0
        };
        let effective_shift = if (0x0061..=0x007a).contains(&unshifted) {
            shift ^ caps_lock
        } else {
            shift
        };
        if effective_shift && shifted != 0 {
            shifted
        } else {
            unshifted
        }
    }
}

fn intern_atom(conn: &RustConnection, name: &[u8]) -> Result<u32, GfxError> {
    Ok(conn
        .intern_atom(false, name)
        .map_err(backend_error)?
        .reply()
        .map_err(backend_error)?
        .atom)
}

fn configure_x11_window_hints(
    conn: &RustConnection,
    win: u32,
    spec: &NativeWindowSpec,
    width: u16,
    height: u16,
) -> Result<X11Atoms, GfxError> {
    if let (Ok(net_wm_name), Ok(utf8)) = (
        intern_atom(conn, b"_NET_WM_NAME"),
        intern_atom(conn, b"UTF8_STRING"),
    ) {
        let _ = conn.change_property8(
            PropMode::REPLACE,
            win,
            net_wm_name,
            utf8,
            spec.title.as_bytes(),
        );
    }
    if spec.always_on_top {
        if let (Ok(net_wm_state), Ok(above)) = (
            intern_atom(conn, b"_NET_WM_STATE"),
            intern_atom(conn, b"_NET_WM_STATE_ABOVE"),
        ) {
            let _ = conn.change_property32(
                PropMode::REPLACE,
                win,
                net_wm_state,
                AtomEnum::ATOM,
                &[above],
            );
        }
    }
    if !spec.resizable {
        let mut hints = [0u32; 18];
        hints[0] = (1 << 4) | (1 << 5);
        hints[5] = u32::from(width);
        hints[6] = u32::from(height);
        hints[7] = u32::from(width);
        hints[8] = u32::from(height);
        let _ = conn.change_property32(
            PropMode::REPLACE,
            win,
            AtomEnum::WM_NORMAL_HINTS,
            AtomEnum::WM_SIZE_HINTS,
            &hints,
        );
    }
    let wm_protocols = intern_atom(conn, b"WM_PROTOCOLS")?;
    let wm_delete = intern_atom(conn, b"WM_DELETE_WINDOW")?;
    let net_active_window = intern_atom(conn, b"_NET_ACTIVE_WINDOW")?;
    let wm_hints = intern_atom(conn, b"WM_HINTS")?;
    let _ = conn.change_property32(
        PropMode::REPLACE,
        win,
        wm_protocols,
        AtomEnum::ATOM,
        &[wm_delete],
    );
    Ok(X11Atoms {
        wm_delete,
        net_active_window,
        wm_hints,
    })
}

struct X11Window {
    root: u32,
    win: u32,
    gc: u32,
    atoms: X11Atoms,
    root_depth: u8,
    width: u16,
    height: u16,
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "bounded X11 window coordinates"
)]
fn create_x11_window(
    conn: &RustConnection,
    screen_num: usize,
    spec: &NativeWindowSpec,
) -> Result<X11Window, GfxError> {
    let screen = &conn.setup().roots[screen_num];
    let win = conn.generate_id().map_err(backend_error)?;
    let width = (spec.size.0.round().clamp(1.0, 16384.0) as u16).max(1);
    let height = (spec.size.1.round().clamp(1.0, 16384.0) as u16).max(1);
    let (x, y) = if let Some((px, py)) = spec.position {
        (px.round() as i16, py.round() as i16)
    } else if spec.centered {
        (
            ((i32::from(screen.width_in_pixels) - i32::from(width)).max(0) / 2) as i16,
            ((i32::from(screen.height_in_pixels) - i32::from(height)).max(0) / 2) as i16,
        )
    } else {
        (0, 0)
    };
    let mask = EventMask::EXPOSURE
        | EventMask::STRUCTURE_NOTIFY
        | EventMask::BUTTON_PRESS
        | EventMask::BUTTON_RELEASE
        | EventMask::POINTER_MOTION
        | EventMask::KEY_PRESS
        | EventMask::KEY_RELEASE
        | EventMask::FOCUS_CHANGE;
    conn.create_window(
        screen.root_depth,
        win,
        screen.root,
        x,
        y,
        width,
        height,
        0,
        WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &CreateWindowAux::new().event_mask(mask),
    )
    .map_err(backend_error)?;
    let _ = conn.change_property8(
        PropMode::REPLACE,
        win,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        spec.title.as_bytes(),
    );
    let atoms = configure_x11_window_hints(conn, win, spec, width, height)?;
    let gc = conn.generate_id().map_err(backend_error)?;
    conn.create_gc(gc, win, &CreateGCAux::new())
        .map_err(backend_error)?;
    #[cfg(feature = "gfx-bench")]
    if std::env::var_os("KERNAL_FRAME_BENCH").is_some() {
        conn.change_window_attributes(
            win,
            &x11rb::protocol::xproto::ChangeWindowAttributesAux::new().override_redirect(1u32),
        )
        .map_err(backend_error)?;
    }
    conn.map_window(win).map_err(backend_error)?;
    conn.flush().map_err(backend_error)?;
    Ok(X11Window {
        root: screen.root,
        win,
        gc,
        atoms,
        root_depth: screen.root_depth,
        width,
        height,
    })
}

fn x11_request_focus(conn: &RustConnection, root: u32, win: u32, net_active_window: u32) {
    let ev = ClientMessageEvent {
        response_type: CLIENT_MESSAGE_EVENT,
        format: 32,
        sequence: 0,
        window: win,
        type_: net_active_window,
        data: ClientMessageData::from([1u32, 0, 0, 0, 0]),
    };
    let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
    let _ = conn.send_event(false, root, mask, ev);
    let _ = conn.configure_window(win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
    let _ = conn.flush();
}

fn x11_request_attention(conn: &RustConnection, win: u32, wm_hints: u32) {
    let mut hints = [0u32; 9];
    // Preserve InputHint = True (bit 0, hints[1] = 1) alongside XUrgencyHint (bit 8).
    hints[0] = (1 << 0) | (1 << 8);
    hints[1] = 1;
    let _ = conn.change_property32(PropMode::REPLACE, win, wm_hints, AtomEnum::WM_HINTS, &hints);
    let _ = conn.flush();
}

#[cfg(feature = "gfx-bench")]
#[path = "gfx_window/bench.rs"]
mod bench;

#[cfg(feature = "gfx-gl")]
#[path = "gfx_window/damage.rs"]
mod damage;
#[cfg(feature = "gfx-gl")]
#[path = "gfx_window/gl.rs"]
mod gl;

fn clipboard_event(
    conn: &RustConnection,
    ev: &XEvent,
    clipboard: &mut Option<X11Clipboard>,
    host: &mut FrameHost,
) -> bool {
    match (&mut *clipboard, ev) {
        (Some(clipboard), XEvent::SelectionRequest(request)) => {
            clipboard.serve(conn, request);
            return true;
        }
        (Some(clipboard), XEvent::SelectionClear(cleared)) => {
            clipboard.clear(cleared);
            return true;
        }
        _ => {}
    }
    if let (Some(clipboard), XEvent::SelectionNotify(notify)) = (&*clipboard, ev) {
        if clipboard.answers(notify) {
            if let Some(text) = clipboard.receive(conn, notify) {
                host.paste(text);
            } else if clipboard.should_fallback(notify) {
                clipboard.request_string(conn);
            }
            return true;
        }
    }
    false
}

struct X11Target<'a> {
    conn: &'a RustConnection,
    win: u32,
    gc: u32,
    depth: u8,
    upload: X11Upload<'a>,
    #[cfg(feature = "gfx-gl")]
    gpu: Option<gl::Gl>,
}

impl X11Target<'_> {
    fn render(&mut self, host: &mut FrameHost, w: u32, h: u32, scale: f32) -> Result<(), GfxError> {
        #[cfg(feature = "gfx-gl")]
        if let Some(gl) = &mut self.gpu {
            gl.draw_x11(self.conn, host, w, h, scale)?;
            return gl.present();
        }
        self.upload.render(
            self.conn,
            (self.win, self.gc, self.depth),
            host,
            [w, h],
            scale,
        )?;
        self.upload.shared.finish_upload()
    }
}

fn install_x11_wake(host: &mut FrameHost) -> Result<X11WakePipe, GfxError> {
    let wake = X11WakePipe::new()?;
    // The callback owns its end of the pipe: a `gfx::Waker` on another
    // thread may still be inside it while this function returns.
    let write_end = Arc::clone(&wake.write_fd);
    host.set_wake_callback(move || {
        let byte = 1u8;
        let _ = unsafe { libc::write(write_end.as_raw_fd(), (&byte as *const u8).cast(), 1) };
    });

    Ok(wake)
}

fn run_x11(spec: NativeWindowSpec, mut host: FrameHost) -> Result<(), GfxError> {
    let (conn, screen_num) = RustConnection::connect(None).map_err(backend_error)?;
    let X11Window {
        root,
        win,
        gc,
        atoms,
        root_depth,
        mut width,
        mut height,
    } = create_x11_window(&conn, screen_num, &spec)?;
    #[cfg(feature = "gfx-gl")]
    let gpu = gl::Gl::x11(&conn, screen_num, win, width, height)?;
    #[cfg(feature = "gfx-bench")]
    if let Ok(case) = std::env::var("KERNAL_FRAME_BENCH") {
        return bench::run(
            &conn,
            win,
            gc,
            root_depth,
            host,
            &case,
            #[cfg(feature = "gfx-gl")]
            gpu,
        );
    }
    let keymap = X11Keymap::fetch(&conn);
    let mut clipboard = X11Clipboard::new(&conn, win);

    let wake = install_x11_wake(&mut host)?;
    let x11_fd = conn.stream().as_raw_fd();
    let mut target = X11Target {
        conn: &conn,
        win,
        gc,
        depth: root_depth,
        upload: X11Upload::default(),
        #[cfg(feature = "gfx-gl")]
        gpu,
    };
    let mut pointer = egui::Pos2::ZERO;
    host.schedule_repaint(Duration::ZERO);

    while !host.should_close() {
        while let Some(ev) = conn.poll_for_event().map_err(backend_error)? {
            if matches!(ev, XEvent::Expose(_)) {
                target.upload.size = [0, 0];
                #[cfg(feature = "gfx-gl")]
                if let Some(gl) = &mut target.gpu {
                    gl.invalidate();
                }
            }
            if clipboard_event(&conn, &ev, &mut clipboard, &mut host) {
                continue;
            }
            handle_x11_event(
                ev,
                atoms.wm_delete,
                keymap.as_ref(),
                &mut width,
                &mut height,
                &mut pointer,
                &mut host,
            );
            if host.take_paste_request() {
                if let Some(clipboard) = &clipboard {
                    clipboard.request(&conn);
                }
            }
        }
        if host.should_close() {
            break;
        }
        if host.repaint_due() {
            target.render(&mut host, width.into(), height.into(), 1.0)?;
            if host.take_focus_request() {
                x11_request_focus(&conn, root, win, atoms.net_active_window);
            }
            if host.take_attention_request() {
                x11_request_attention(&conn, win, atoms.wm_hints);
            }
            if host.take_paste_request() {
                if let Some(clipboard) = &clipboard {
                    clipboard.request(&conn);
                }
            }
            if let (Some(text), Some(clipboard)) = (host.take_copy_request(), &mut clipboard) {
                clipboard.set_text(&conn, text);
            }
            if host.should_close() {
                break;
            }
        }
        wait_x11_or_wake(x11_fd, &wake, host.next_repaint_delay());
    }
    host.detach_dock();
    drop(target);
    let _ = conn.destroy_window(win);
    let _ = conn.flush();
    Ok(())
}

fn wait_x11_or_wake(x11_fd: i32, wake: &X11WakePipe, next_delay: Option<Duration>) {
    let timeout_ms = next_delay.map_or(1000, |d| {
        i32::try_from(d.as_millis().min(1000)).unwrap_or(1000)
    });
    let mut pfds = [
        libc::pollfd {
            fd: x11_fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wake.read_fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let _ = unsafe { libc::poll(pfds.as_mut_ptr(), 2, timeout_ms) };
    if pfds[1].revents & libc::POLLIN != 0 {
        wake.drain();
    }
}

fn x11_modifiers(state: KeyButMask) -> (egui::Modifiers, bool) {
    let shift = state.contains(KeyButMask::SHIFT);
    let caps_lock = state.contains(KeyButMask::LOCK);
    let ctrl = state.contains(KeyButMask::CONTROL);
    let alt = state.contains(KeyButMask::MOD1);
    (
        egui::Modifiers {
            alt,
            ctrl,
            shift,
            mac_cmd: false,
            command: ctrl,
        },
        caps_lock,
    )
}

fn handle_x11_event(
    event: XEvent,
    wm_delete: u32,
    keymap: Option<&X11Keymap>,
    width: &mut u16,
    height: &mut u16,
    pointer: &mut egui::Pos2,
    host: &mut FrameHost,
) {
    match event {
        XEvent::Expose(_) => host.schedule_repaint(Duration::ZERO),
        XEvent::ConfigureNotify(ev) => {
            *width = ev.width.max(1);
            *height = ev.height.max(1);
            host.schedule_repaint(Duration::ZERO);
        }
        XEvent::MotionNotify(ev) => {
            *pointer = egui::pos2(f32::from(ev.event_x), f32::from(ev.event_y));
            host.push_event(egui::Event::PointerMoved(*pointer));
        }
        XEvent::ButtonPress(ev) => {
            *pointer = egui::pos2(f32::from(ev.event_x), f32::from(ev.event_y));
            match ev.detail {
                1..=3 => {
                    let button = match ev.detail {
                        1 => egui::PointerButton::Primary,
                        2 => egui::PointerButton::Middle,
                        _ => egui::PointerButton::Secondary,
                    };
                    host.push_event(egui::Event::PointerButton {
                        pos: *pointer,
                        button,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                4 | 5 => {
                    let dy = if ev.detail == 4 { 24.0 } else { -24.0 };
                    host.push_event(egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, dy),
                        phase: egui::TouchPhase::Move,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                _ => {}
            }
        }
        XEvent::ButtonRelease(ev) => {
            *pointer = egui::pos2(f32::from(ev.event_x), f32::from(ev.event_y));
            if let 1..=3 = ev.detail {
                let button = match ev.detail {
                    1 => egui::PointerButton::Primary,
                    2 => egui::PointerButton::Middle,
                    _ => egui::PointerButton::Secondary,
                };
                host.push_event(egui::Event::PointerButton {
                    pos: *pointer,
                    button,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
        }
        XEvent::KeyPress(ev) | XEvent::KeyRelease(ev) => {
            let pressed = matches!(event, XEvent::KeyPress(_));
            let (modifiers, caps_lock) = x11_modifiers(ev.state);
            let sym = keymap.map_or(0, |km| km.keysym(ev.detail, modifiers.shift, caps_lock));
            let (sym_key, ch) = x11_keysym_to_egui(sym);
            let key = sym_key.or_else(|| evdev_to_egui_key(u32::from(ev.detail.saturating_sub(8))));
            if let Some(key) = key {
                host.push_event(egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: false,
                    modifiers,
                });
            }
            if pressed && !modifiers.ctrl && !modifiers.alt {
                if let Some(ch) = ch {
                    host.push_event(egui::Event::Text(ch.to_string()));
                }
            }
        }
        XEvent::FocusIn(_) => host.set_focused(true),
        XEvent::FocusOut(_) => host.set_focused(false),
        XEvent::ClientMessage(ev) if ev.data.as_data32()[0] == wm_delete => host.request_close(),
        _ => {}
    }
}

struct WaylandApp {
    #[cfg(feature = "gfx-gl")]
    gpu: Option<gl::Gl>,
    registry: RegistryState,
    outputs: OutputState,
    seats: SeatState,
    shm: Shm,
    pool: SlotPool,
    #[allow(dead_code, reason = "keeps the xdg_toplevel window alive for the loop")]
    window: Window,
    surface: wl_surface::WlSurface,
    format: wl_shm::Format,
    width: u32,
    height: u32,
    scale: i32,
    configured: bool,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    keymap: Keymap,
    data_devices: Option<DataDeviceManagerState>,
    data_device: Option<DataDevice>,
    /// The selection this window owns after a copy, and the text it serves.
    copy: Option<(CopyPasteSource, Arc<str>)>,
    /// Serial of the latest key or button press: what a compositor checks
    /// before it lets a client set the selection.
    input_serial: u32,
    /// The desktop's key repeat setting. Wayland leaves repeating a held
    /// key to the client, unlike X11, where the server sends the presses.
    repeat: Repeat,
    /// The evdev code of the held key and when it next repeats.
    held: Option<(u32, Instant)>,
    pointer_pos: egui::Pos2,
    host: FrameHost,
}

impl WaylandApp {
    fn maybe_draw(&mut self) -> Result<(), GfxError> {
        if !self.configured || !self.host.repaint_due() {
            return Ok(());
        }
        let scale = u32::try_from(self.scale.max(1)).unwrap_or(1);
        let px_w = self.width.max(1).saturating_mul(scale);
        let px_h = self.height.max(1).saturating_mul(scale);
        #[allow(clippy::cast_precision_loss, reason = "small integer scale factor")]
        let ppp = scale as f32;
        #[cfg(feature = "gfx-gl")]
        if let Some(gl) = &mut self.gpu {
            self.surface.set_buffer_scale(self.scale.max(1));
            gl.draw(&mut self.host, px_w, px_h, ppp);
            return gl.present();
        }
        let rgba = self.host.render(px_w, px_h, ppp);
        let w = i32::try_from(px_w).map_err(backend_error)?;
        let h = i32::try_from(px_h).map_err(backend_error)?;
        let stride = w
            .checked_mul(4)
            .ok_or_else(|| backend_error("stride overflow"))?;
        let (buffer, canvas) = self
            .pool
            .create_buffer(w, h, stride, self.format)
            .map_err(backend_error)?;
        swizzle_into(rgba, canvas);
        self.surface.set_buffer_scale(self.scale.max(1));
        buffer.attach_to(&self.surface).map_err(backend_error)?;
        self.surface.damage_buffer(0, 0, w, h);
        self.surface.commit();
        Ok(())
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "bounded logical window dimensions"
)]
fn run_wayland(spec: NativeWindowSpec, host: FrameHost) -> Result<(), GfxError> {
    let conn = Connection::connect_to_env().map_err(backend_error)?;
    let (globals, queue) = registry_queue_init::<WaylandApp>(&conn).map_err(backend_error)?;
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).map_err(backend_error)?;
    let shm = Shm::bind(&globals, &qh).map_err(backend_error)?;
    let xdg_shell = XdgShell::bind(&globals, &qh).map_err(backend_error)?;
    let surface = compositor.create_surface(&qh);
    let dec = if spec.decorations {
        WindowDecorations::RequestServer
    } else {
        WindowDecorations::None
    };
    let window = xdg_shell.create_window(surface.clone(), dec, &qh);
    window.set_title(spec.title);
    let init_w = (spec.size.0.round().clamp(1.0, 16384.0) as u32).max(1);
    let init_h = (spec.size.1.round().clamp(1.0, 16384.0) as u32).max(1);
    if !spec.resizable {
        window.set_min_size(Some((init_w, init_h)));
        window.set_max_size(Some((init_w, init_h)));
    }
    window.commit();
    let pool = SlotPool::new(4096, &shm).map_err(backend_error)?;
    let format = if spec.transparent {
        wl_shm::Format::Argb8888
    } else {
        wl_shm::Format::Xrgb8888
    };
    // Keep conn alive through EGL teardown, including on dispatch errors.
    let mut state = WaylandApp {
        #[cfg(feature = "gfx-gl")]
        gpu: gl::Gl::wayland(&conn, &surface),
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        seats: SeatState::new(&globals, &qh),
        shm,
        pool,
        window,
        surface,
        format,
        width: init_w,
        height: init_h,
        scale: 1,
        configured: false,
        pointer: None,
        keyboard: None,
        keymap: Keymap::fallback(),
        data_devices: DataDeviceManagerState::bind(&globals, &qh).ok(),
        data_device: None,
        copy: None,
        input_serial: 0,
        repeat: REPEAT,
        held: None,
        pointer_pos: egui::Pos2::ZERO,
        host,
    };
    let mut event_loop: EventLoop<'_, WaylandApp> = EventLoop::try_new().map_err(backend_error)?;
    WaylandSource::new(conn.clone(), queue)
        .insert(event_loop.handle())
        .map_err(|error| backend_error(error.error))?;
    // Interrupts `dispatch` when another thread asks for a frame (a
    // `gfx::Waker`, or egui's own repaint requests).
    let (ping, ping_source) = make_ping().map_err(backend_error)?;
    event_loop
        .handle()
        .insert_source(ping_source, |(), &mut (), _| {})
        .map_err(|error| backend_error(error.error))?;
    state.host.set_wake_callback(move || ping.ping());
    while !state.host.should_close() {
        let until_repeat = state
            .held
            .map(|(_, at)| at.saturating_duration_since(Instant::now()));
        let timeout = [state.host.next_repaint_delay(), until_repeat]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(Duration::from_millis(250))
            .min(Duration::from_millis(250));
        event_loop
            .dispatch(Some(timeout), &mut state)
            .map_err(backend_error)?;
        state.repeat_held();
        state.maybe_draw()?;
        if state.host.take_paste_request() {
            start_wayland_paste(&state, &event_loop.handle());
        }
        if let Some(text) = state.host.take_copy_request() {
            state.set_selection(&qh, text);
        }
    }
    state.host.detach_dock();
    Ok(())
}

/// Read the current selection offer as text through a non-blocking pipe
/// source; the owner writes the clipboard and closes its end, then the text
/// becomes one `egui::Event::Paste`. No offer or no text type is a no-op.
fn start_wayland_paste(state: &WaylandApp, handle: &LoopHandle<'_, WaylandApp>) {
    let Some(offer) = state
        .data_device
        .as_ref()
        .and_then(|device| device.data().selection_offer())
    else {
        return;
    };
    let Some(mime) = offer.with_mime_types(paste_mime_type) else {
        return;
    };
    let Ok(pipe) = offer.receive(mime) else {
        return;
    };
    let mut buffer = Zeroizing::new(Vec::new());
    let _ = handle.insert_source(pipe, move |(), file, app| {
        match read_pipe_chunk(&**file, &mut buffer) {
            PipeRead::More => PostAction::Continue,
            PipeRead::Done => {
                if let Some(text) = utf8_text(std::mem::take(&mut buffer)) {
                    app.host.paste(text);
                }
                PostAction::Remove
            }
            PipeRead::Abort => PostAction::Remove,
        }
    });
}

impl WaylandApp {
    /// Queue one key press, release or repeat and the text it types.
    /// Returns whether the key types text.
    fn push_key(&mut self, code: u32, pressed: bool, repeat: bool) -> bool {
        let mods = self.keymap.mods();
        let modifiers = egui::Modifiers {
            alt: mods.alt,
            ctrl: mods.ctrl,
            shift: mods.shift,
            mac_cmd: false,
            command: mods.ctrl,
        };
        if let Some(key) = evdev_to_egui_key(code) {
            self.host.push_event(egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                repeat,
                modifiers,
            });
        }
        let text = pressed.then(|| self.keymap.text(code)).flatten();
        let types_text = text.is_some();
        if let Some(text) = text {
            self.host.push_event(egui::Event::Text(text));
        }
        types_text
    }

    /// Repeat the held key once its time has come.
    fn repeat_held(&mut self) {
        let Some((code, at)) = self.held else {
            return;
        };
        let now = Instant::now();
        if at > now {
            return;
        }
        let Some(interval) = self.repeat.interval else {
            self.held = None;
            return;
        };
        self.push_key(code, true, true);
        self.held = Some((code, next_repeat(at, interval, now)));
    }

    /// Own the selection and serve `text` to whoever pastes. Without a data
    /// device (no seat yet) the copy is dropped.
    fn set_selection(&mut self, qh: &QueueHandle<Self>, text: String) {
        let (Some(manager), Some(device)) = (&self.data_devices, &self.data_device) else {
            return;
        };
        let source = manager.create_copy_paste_source(qh, COPY_MIME_TYPES);
        source.set_selection(device, self.input_serial);
        // Replacing the previous source destroys it.
        self.copy = Some((source, text.into()));
    }
}

impl DataSourceHandler for WaylandApp {
    fn accept_mime(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_source::WlDataSource,
        _: Option<String>,
    ) {
    }
    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &wl_data_source::WlDataSource,
        _: String,
        pipe: WritePipe,
    ) {
        let Some((_, text)) = self.copy.as_ref().filter(|(own, _)| own.inner() == source) else {
            return;
        };
        let text = Arc::clone(text);
        // The reader drains the pipe at its own pace (and may be this
        // window's own paste), so the write must not hold the event loop.
        let pipe = std::fs::File::from(OwnedFd::from(pipe));
        let _ = std::thread::Builder::new()
            .name("gfx-clipboard".to_owned())
            .spawn(move || write_selection(pipe, text.as_bytes()));
    }
    fn cancelled(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &wl_data_source::WlDataSource,
    ) {
        if self
            .copy
            .as_ref()
            .is_some_and(|(own, _)| own.inner() == source)
        {
            self.copy = None;
        }
    }
    fn dnd_dropped(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_source::WlDataSource,
    ) {
    }
    fn dnd_finished(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_source::WlDataSource,
    ) {
    }
    fn action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_source::WlDataSource,
        _: DndAction,
    ) {
    }
}

impl DataDeviceHandler for WaylandApp {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_device::WlDataDevice,
        _: f64,
        _: f64,
        _: &wl_surface::WlSurface,
    ) {
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice) {}
    fn motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_device::WlDataDevice,
        _: f64,
        _: f64,
    ) {
    }
    fn selection(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_device::WlDataDevice,
    ) {
    }
    fn drop_performed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_device::WlDataDevice,
    ) {
    }
}

impl DataOfferHandler for WaylandApp {
    fn source_actions(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }
    fn selected_action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }
}

impl CompositorHandler for WaylandApp {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        factor: i32,
    ) {
        self.scale = factor.max(1);
        self.host.schedule_repaint(Duration::ZERO);
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.host.schedule_repaint(Duration::ZERO);
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for WaylandApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ShmHandler for WaylandApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl WindowHandler for WaylandApp {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.host.request_close();
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        if let (Some(w), Some(h)) = configure.new_size {
            self.width = w.get();
            self.height = h.get();
        }
        self.configured = true;
        self.host.schedule_repaint(Duration::ZERO);
    }
}

impl SeatHandler for WaylandApp {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        if let (None, Some(manager)) = (&self.data_device, &self.data_devices) {
            self.data_device = Some(manager.get_data_device(qh, &seat));
        }
    }
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seats.get_pointer(qh, &seat).ok();
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = Some(seat.get_keyboard(qh, ()));
            if let (None, Some(manager)) = (&self.data_device, &self.data_devices) {
                self.data_device = Some(manager.get_data_device(qh, &seat));
            }
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer {
            self.pointer = None;
        }
        if capability == Capability::Keyboard {
            self.keyboard = None;
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for WaylandApp {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for ev in events {
            let pos = egui::pos2(ev.position.0 as f32, ev.position.1 as f32);
            self.pointer_pos = pos;
            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.host.push_event(egui::Event::PointerMoved(pos));
                }
                PointerEventKind::Leave { .. } => {
                    self.host.push_event(egui::Event::PointerGone);
                }
                PointerEventKind::Press { button, serial, .. }
                | PointerEventKind::Release { button, serial, .. } => {
                    let pressed = matches!(ev.kind, PointerEventKind::Press { .. });
                    if pressed {
                        self.input_serial = serial;
                    }
                    let btn = match button {
                        BTN_LEFT => egui::PointerButton::Primary,
                        BTN_RIGHT => egui::PointerButton::Secondary,
                        BTN_MIDDLE => egui::PointerButton::Middle,
                        _ => continue,
                    };
                    self.host.push_event(egui::Event::PointerButton {
                        pos,
                        button: btn,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    ..
                } => {
                    self.host.push_event(egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(-horizontal.absolute as f32, -vertical.absolute as f32),
                        phase: egui::TouchPhase::Move,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WaylandApp {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap { format, fd, size } => {
                let next = match format {
                    WEnum::Value(wl_keyboard::KeymapFormat::XkbV1) => Keymap::from_fd(fd, size),
                    _ => Keymap::fallback(),
                };
                state.keymap.replace(next);
            }
            wl_keyboard::Event::Enter { .. } => state.host.set_focused(true),
            wl_keyboard::Event::Leave { .. } => {
                // The release goes to whoever has focus next.
                state.held = None;
                state.host.set_focused(false);
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                state.repeat = Repeat::from_info(rate, delay);
                if state.repeat.interval.is_none() {
                    state.held = None;
                }
            }
            wl_keyboard::Event::Key {
                key,
                state: key_state,
                serial,
                ..
            } => {
                let pressed = match key_state {
                    WEnum::Value(wl_keyboard::KeyState::Pressed) => true,
                    WEnum::Value(wl_keyboard::KeyState::Released) => false,
                    _ => return,
                };
                if pressed {
                    state.input_serial = serial;
                }
                let types_text = state.push_key(key, pressed, false);
                if pressed {
                    // A new press takes over the repeat, as on every desktop.
                    let repeats = state.repeat.interval.is_some()
                        && key_repeats(evdev_to_egui_key(key), types_text);
                    state.held = repeats.then(|| (key, Instant::now() + state.repeat.delay));
                } else if state.held.is_some_and(|(held, _)| held == key) {
                    state.held = None;
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state
                    .keymap
                    .set_modifiers(mods_depressed, mods_latched, mods_locked, group);
            }
            _ => {}
        }
    }
}

impl ProvidesRegistryState for WaylandApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_dispatch2!(WaylandApp);
delegate_registry!(WaylandApp);

#[cfg(test)]
mod upload_tests {
    use super::{Region, X11Upload};

    #[test]
    fn damage_restarts_after_exposure_or_reshape() {
        let mut upload = X11Upload::default();
        let empty = Some([0; 4]);
        assert_eq!(upload.changes([5, 4], empty), Some([0, 0, 5, 4]));
        assert_eq!(upload.changes([5, 4], empty), None);
        let rect = Some([1, 1, 4, 3]);
        assert_eq!(upload.changes([5, 4], rect), rect);
        assert_eq!(upload.changes([5, 4], None), Some([0, 0, 5, 4]));
        upload.size = [0, 0];
        assert_eq!(upload.changes([5, 4], empty), Some([0, 0, 5, 4]));
        assert_eq!(upload.changes([4, 5], rect), Some([0, 0, 4, 5]));
    }

    #[test]
    fn cropped_bgra_rows_match_chunked_upload() {
        let rgba: Vec<u8> = (0..48).collect();
        let region = Region {
            rgba: &rgba,
            stride: 16,
            left: 1,
            top: 1,
            row_bytes: 8,
        };
        let mut full = [0; 16];
        region.pack(0, &mut full);
        assert_eq!(
            full,
            [22, 21, 20, 23, 26, 25, 24, 27, 38, 37, 36, 39, 42, 41, 40, 43]
        );
        let mut chunk = [0; 8];
        region.pack(1, &mut chunk);
        assert_eq!(chunk, full[8..]);
    }
}
