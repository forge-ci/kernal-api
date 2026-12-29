//! Direct EGL rendering on the host event-loop thread.
use super::*;
use egui_glow::{
    glow::{self, HasContext},
    Painter,
};
use glutin::{
    api::egl::{context::PossiblyCurrentContext, display::Display, surface::Surface},
    config::{Api, ConfigTemplateBuilder},
    context::{ContextApi, ContextAttributesBuilder, Version},
    prelude::*,
    surface::{SurfaceAttributesBuilder, SwapInterval, WindowSurface},
};
use raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
    XlibDisplayHandle, XlibWindowHandle,
};
use std::{ffi::CString, num::NonZeroU32, ptr::NonNull};

pub(super) struct Gl {
    painter: Painter,
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
    size: [u32; 2],
    history: damage::History,
    dirty: Option<glutin::surface::Rect>,
}

impl Gl {
    pub(super) fn x11(screen: usize, win: u32, visual: u32) -> Option<Self> {
        let display = XlibDisplayHandle::new(None, screen.try_into().ok()?);
        let mut window = XlibWindowHandle::new(win.into());
        window.visual_id = visual.into();
        Self::new(display.into(), window.into(), Some(visual))
    }

    pub(super) fn wayland(conn: &Connection, surface: &wl_surface::WlSurface) -> Option<Self> {
        use smithay_client_toolkit::reexports::client::Proxy;
        let display = WaylandDisplayHandle::new(NonNull::new(conn.backend().display_ptr().cast())?);
        let window = WaylandWindowHandle::new(NonNull::new(surface.id().as_ptr().cast())?);
        Self::new(display.into(), window.into(), None)
    }

    fn new(
        display: RawDisplayHandle,
        window: RawWindowHandle,
        visual: Option<u32>,
    ) -> Option<Self> {
        if std::env::var_os("LIBGL_ALWAYS_SOFTWARE").is_some() {
            return None;
        }
        // SAFETY: the host owns the display and window until after Gl drops.
        // The context stays current on this event-loop thread for its lifetime.
        unsafe {
            let display = Display::new(display).ok()?;
            let template = ConfigTemplateBuilder::new()
                .with_api(Api::OPENGL)
                .with_alpha_size(if visual.is_some() { 0 } else { 8 })
                .build();
            let config = display
                .find_configs(template)
                .ok()?
                .find(|c| visual.is_none_or(|v| v == c.native_visual()))?;
            let attrs = ContextAttributesBuilder::new()
                .with_context_api(ContextApi::OpenGl(Some(Version::new(3, 3))))
                .build(Some(window));
            let context = display.create_context(&config, &attrs).ok()?;
            let attrs = SurfaceAttributesBuilder::<WindowSurface>::new().build(
                window,
                NonZeroU32::MIN,
                NonZeroU32::MIN,
            );
            let surface = display.create_window_surface(&config, &attrs).ok()?;
            let context = context.make_current(&surface).ok()?;
            let gl = glow::Context::from_loader_function(|name| {
                display.get_proc_address(&CString::new(name).unwrap())
            });
            let renderer = gl.get_parameter_string(glow::RENDERER);
            if ["llvmpipe", "softpipe", "Software Rasterizer"]
                .iter()
                .any(|s| renderer.contains(s))
            {
                let _ = context.make_not_current_in_place();
                return None;
            }
            #[cfg(feature = "gfx-bench")]
            eprintln!("OpenGL: {renderer}");
            let _ = surface.set_swap_interval(&context, SwapInterval::DontWait);
            let painter = Painter::new(Arc::new(gl), "", None, false).ok()?;
            Some(Self {
                painter,
                surface,
                context,
                size: [1, 1],
                history: damage::History::default(),
                dirty: None,
            })
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.history.invalidate();
    }

    pub(super) fn draw(&mut self, host: &mut FrameHost, w: u32, h: u32, scale: f32) {
        if self.size != [w, h] {
            self.surface.resize(
                &self.context,
                NonZeroU32::new(w).unwrap_or(NonZeroU32::MIN),
                NonZeroU32::new(h).unwrap_or(NonZeroU32::MIN),
            );
            self.size = [w, h];
            self.invalidate();
        }
        // egui subtracts the predicted frame time from timers. At the default
        // 16 ms, an uncapped host spins for 16 ms before every caret transition.
        host.render_with(w, h, scale, 0.001, |ppp, jobs, delta, clear| {
            let dirty = self.history.compare(&jobs, ppp, clear, !delta.is_empty());
            self.dirty = damage_rect(dirty, ppp, self.size);
            if self.dirty.is_some() {
                self.painter.clear(self.size, clear);
                self.painter
                    .paint_and_update_textures(self.size, ppp, &jobs, delta);
            }
            self.history.retain(jobs);
            None
        });
    }

    pub(super) fn present(&self) -> Result<(), GfxError> {
        if let Some(rect) = &self.dirty {
            self.surface
                .swap_buffers_with_damage(&self.context, std::slice::from_ref(rect))
                .map_err(backend_error)?;
        }
        Ok(())
    }

    #[cfg(feature = "gfx-bench")]
    pub(super) fn finish(&self) {
        // SAFETY: the benchmark runs on the current context thread.
        unsafe {
            self.painter.gl().finish();
        }
    }
}

impl Drop for Gl {
    fn drop(&mut self) {
        self.painter.destroy();
        let _ = self.context.make_not_current_in_place();
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "damage coordinates are rounded to physical pixel edges"
)]
fn damage_rect(rect: egui::Rect, scale: f32, [w, h]: [u32; 2]) -> Option<glutin::surface::Rect> {
    if rect.is_negative() {
        return None;
    }
    let (w, h) = (i32::try_from(w).ok()?, i32::try_from(h).ok()?);
    // Include clip rounding on both sides and flip to EGL's lower-left origin.
    let lo = |p: f32, max| ((p * scale - 1.).floor() as i32).clamp(0, max);
    let hi = |p: f32, max| ((p * scale + 1.).ceil() as i32).clamp(0, max);
    let (x, y) = (lo(rect.left(), w), lo(rect.top(), h));
    let (r, b) = (hi(rect.right(), w), hi(rect.bottom(), h));
    (r > x && b > y).then(|| glutin::surface::Rect::new(x, h - b, r - x, b - y))
}
