//! Linux framebuffer presentation for `gfx-egui` (X11 and Wayland SHM).
//!
//! Presents premultiplied RGBA8 frames rendered by
//! [`crate::gfx_egui::rasterizer::SoftwareRenderer`] directly to a live
//! X11 window (`x11rb` `put_image`) or Wayland surface (`wl_shm` `SlotPool`),
//! with no GPU or `wgpu` dependency.

use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use smithay_client_toolkit::reexports::client::backend::{Backend, ObjectId};
use smithay_client_toolkit::reexports::client::globals::{
    registry_queue_init, GlobalListContents,
};
use smithay_client_toolkit::reexports::client::protocol::{wl_registry, wl_shm, wl_surface};
use smithay_client_toolkit::reexports::client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::delegate_dispatch2;
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{ConnectionExt as _, CreateGCAux, ImageFormat, Window as XWindow};
use x11rb::rust_connection::RustConnection;

use crate::gfx::{GfxError, GfxErrorKind};

fn backend_error(error: impl std::fmt::Display) -> GfxError {
    GfxError::new(GfxErrorKind::Backend, error.to_string())
}

/// Platform framebuffer presenter attached to a `winit` window.
pub(crate) struct SurfacePresenter {
    inner: PresenterInner,
    scratch: Vec<u8>,
}

enum PresenterInner {
    X11(Box<X11Presenter>),
    Wayland(Box<WaylandPresenter>),
}

struct X11Presenter {
    conn: RustConnection,
    window: XWindow,
    gc: u32,
    depth: u8,
}

struct WaylandShmState {
    shm: Shm,
}

impl ShmHandler for WaylandShmState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for WaylandShmState {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_dispatch2!(WaylandShmState);

struct WaylandPresenter {
    _conn: Connection,
    queue: EventQueue<WaylandShmState>,
    state: WaylandShmState,
    surface: wl_surface::WlSurface,
    pool: SlotPool,
    format: wl_shm::Format,
}

impl SurfacePresenter {
    pub(crate) fn new(
        display: RawDisplayHandle,
        window: RawWindowHandle,
        transparent: bool,
    ) -> Result<Self, GfxError> {
        let inner = match (display, window) {
            (_, RawWindowHandle::Xlib(x)) => {
                let win = u32::try_from(x.window).map_err(backend_error)?;
                PresenterInner::X11(Box::new(X11Presenter::new(win)?))
            }
            (_, RawWindowHandle::Xcb(x)) => {
                PresenterInner::X11(Box::new(X11Presenter::new(x.window.get())?))
            }
            (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) => {
                PresenterInner::Wayland(Box::new(WaylandPresenter::new(
                    d.display.as_ptr(),
                    w.surface.as_ptr(),
                    transparent,
                )?))
            }
            _ => {
                return Err(backend_error(
                    "unsupported Linux window handle for software presentation",
                ));
            }
        };
        Ok(Self {
            inner,
            scratch: Vec::new(),
        })
    }

    pub(crate) fn present(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<(), GfxError> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        rgba_to_bgra(rgba, &mut self.scratch);
        match &mut self.inner {
            PresenterInner::X11(x11) => x11.present(width, height, &self.scratch),
            PresenterInner::Wayland(wl) => wl.present(width, height, &self.scratch),
        }
    }
}

impl X11Presenter {
    fn new(window: XWindow) -> Result<Self, GfxError> {
        let (conn, _screen) = RustConnection::connect(None).map_err(backend_error)?;
        let geom = conn
            .get_geometry(window)
            .map_err(backend_error)?
            .reply()
            .map_err(backend_error)?;
        let gc = conn.generate_id().map_err(backend_error)?;
        conn.create_gc(gc, window, &CreateGCAux::new())
            .map_err(backend_error)?;
        Ok(Self {
            conn,
            window,
            gc,
            depth: geom.depth,
        })
    }

    fn present(&mut self, width: u32, height: u32, bgra: &[u8]) -> Result<(), GfxError> {
        let row_bytes = (width as usize).saturating_mul(4);
        if row_bytes == 0 {
            return Ok(());
        }
        // Keep each PutImage request well below X11's max request length.
        let max_rows = (65_536 / row_bytes).max(1);
        let w16 = u16::try_from(width).map_err(backend_error)?;
        let mut y = 0usize;
        let total_h = height as usize;
        while y < total_h {
            let chunk_rows = max_rows.min(total_h - y);
            let h16 = u16::try_from(chunk_rows).map_err(backend_error)?;
            let y16 = i16::try_from(y).map_err(backend_error)?;
            let start = y * row_bytes;
            let end = start + chunk_rows * row_bytes;
            self.conn
                .put_image(
                    ImageFormat::Z_PIXMAP,
                    self.window,
                    self.gc,
                    w16,
                    h16,
                    0,
                    y16,
                    0,
                    self.depth,
                    &bgra[start..end],
                )
                .map_err(backend_error)?;
            y += chunk_rows;
        }
        self.conn.flush().map_err(backend_error)?;
        Ok(())
    }
}

impl WaylandPresenter {
    fn new(
        display_ptr: *mut std::ffi::c_void,
        surface_ptr: *mut std::ffi::c_void,
        transparent: bool,
    ) -> Result<Self, GfxError> {
        // SAFETY: `display_ptr` and `surface_ptr` belong to the live `winit`
        // window, which outlives `SurfacePresenter`.
        let backend = unsafe { Backend::from_foreign_display(display_ptr.cast()) };
        let conn = Connection::from_backend(backend);
        let (globals, queue) =
            registry_queue_init::<WaylandShmState>(&conn).map_err(backend_error)?;
        let qh = queue.handle();
        let shm = Shm::bind(&globals, &qh).map_err(backend_error)?;
        let pool = SlotPool::new(4096, &shm).map_err(backend_error)?;
        // SAFETY: `surface_ptr` is a live `wl_surface` proxy on `display_ptr`.
        let surface_id = unsafe {
            ObjectId::from_ptr(wl_surface::WlSurface::interface(), surface_ptr.cast())
                .map_err(backend_error)?
        };
        let surface = wl_surface::WlSurface::from_id(&conn, surface_id).map_err(backend_error)?;
        let format = if transparent {
            wl_shm::Format::Argb8888
        } else {
            wl_shm::Format::Xrgb8888
        };
        Ok(Self {
            _conn: conn,
            queue,
            state: WaylandShmState { shm },
            surface,
            pool,
            format,
        })
    }

    fn present(&mut self, width: u32, height: u32, bgra: &[u8]) -> Result<(), GfxError> {
        let w = i32::try_from(width).map_err(backend_error)?;
        let h = i32::try_from(height).map_err(backend_error)?;
        let stride = w.checked_mul(4).ok_or_else(|| backend_error("stride overflow"))?;
        let (buffer, canvas) = self
            .pool
            .create_buffer(w, h, stride, self.format)
            .map_err(backend_error)?;
        let len = canvas.len().min(bgra.len());
        canvas[..len].copy_from_slice(&bgra[..len]);
        buffer
            .attach_to(&self.surface)
            .map_err(backend_error)?;
        self.surface.damage_buffer(0, 0, w, h);
        self.surface.commit();
        let _ = self.queue.dispatch_pending(&mut self.state);
        Ok(())
    }
}

/// Convert premultiplied RGBA8 pixels into little-endian BGRA8 (`Argb8888` / X11 `ZPixmap`).
pub(crate) fn rgba_to_bgra(rgba: &[u8], out: &mut Vec<u8>) {
    out.resize(rgba.len(), 0);
    for (src, dst) in rgba.as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<4>().0) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = src[3];
    }
}
