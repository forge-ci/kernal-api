//! Direct EGL rendering on the host event-loop thread.
use super::*;

use egui_glow::{
    glow::{self, HasContext},
    Painter,
};
use glutin::surface::Rect as Pixels;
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
    #[cfg(feature = "gfx-bench")]
    pub(super) metrics: Metrics,
    painter: Painter,
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
    child: Option<u32>,
    size: [u32; 2],
    history: damage::History,
    dirty: Option<Pixels>,
    repair: Repair,
    retained: Option<Retained>,
}

fn glyph_append(delta: &egui::TexturesDelta) -> bool {
    delta.free.is_empty()
        && !delta.set.is_empty()
        && delta
            .set
            .iter()
            .all(|(id, patch)| *id == egui::TextureId::Managed(0) && patch.pos.is_some())
}

// Grow in small steps and release oversized storage after a large shrink.
// The application still lays out at the exact parent dimensions.
fn capacity(previous: u32, needed: u32) -> u32 {
    if needed > previous || needed * 2 < previous {
        (needed + needed / 8).min(u16::MAX.into())
    } else {
        previous
    }
}

impl Gl {
    // A resizable top-level window clips its child at the parent edges.
    // The driver can keep the same swapchain across small size changes.
    pub(super) fn x11(
        conn: &RustConnection,
        screen: usize,
        parent: u32,
        w: u16,
        h: u16,
    ) -> Result<Option<Self>, GfxError> {
        let root = &conn.setup().roots[screen];
        let win = conn.generate_id().map_err(backend_error)?;
        conn.create_window(
            root.root_depth,
            win,
            parent,
            0,
            0,
            w,
            h,
            0,
            WindowClass::INPUT_OUTPUT,
            root.root_visual,
            &CreateWindowAux::new().event_mask(EventMask::EXPOSURE),
        )
        .map_err(backend_error)?
        .check()
        .map_err(backend_error)?;
        if let Some(mut gl) = Self::attach(screen, win, root.root_visual) {
            gl.child = Some(win);
            gl.size = [w.into(), h.into()];
            conn.map_window(win)
                .map_err(backend_error)?
                .check()
                .map_err(backend_error)?;
            Ok(Some(gl))
        } else {
            conn.destroy_window(win).map_err(backend_error)?;
            Ok(None)
        }
    }

    fn attach(screen: usize, win: u32, visual: u32) -> Option<Self> {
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
                #[cfg(feature = "gfx-bench")]
                metrics: Metrics::new(painter.gl()),
                painter,
                surface,
                context,
                child: None,
                size: [1, 1],
                history: damage::History::default(),
                dirty: None,
                repair: Repair::default(),
                retained: None,
            })
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.release_buffer();
        self.history.invalidate();
        self.repair.previous.fill(None);
    }

    pub(super) fn draw_x11(
        &mut self,
        conn: &RustConnection,
        host: &mut FrameHost,
        w: u32,
        h: u32,
        scale: f32,
    ) -> Result<(), GfxError> {
        if let Some(child) = self.child {
            let next = [capacity(self.size[0], w), capacity(self.size[1], h)];
            if next != self.size {
                conn.configure_window(
                    child,
                    &ConfigureWindowAux::new().width(next[0]).height(next[1]),
                )
                .map_err(backend_error)?
                .check()
                .map_err(backend_error)?;
                self.size = next;
                self.invalidate();
            }
        }
        self.draw(host, w, h, scale);
        Ok(())
    }

    pub(super) fn draw(&mut self, host: &mut FrameHost, w: u32, h: u32, scale: f32) {
        #[cfg(feature = "gfx-bench")]
        self.metrics.reset();
        if self.child.is_none() && self.size != [w, h] {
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
        host.render_with(
            w,
            h,
            scale,
            0.001,
            None,
            |ctx, ppp, shapes, delta, clear| {
                // A partial Managed(0) patch appends glyphs in epaint's atlas.
                // Existing UVs keep their texels. Atlas growth, replacement and
                // non-font texture changes still invalidate the complete scene.
                let append = glyph_append(delta);
                let dirty = self
                    .history
                    .update(shapes, ppp, clear, !delta.is_empty() && !append);
                self.dirty = damage_rect(dirty, ppp, self.size);
                if let Some(rect) = self.dirty {
                    let area = self.begin_frame(rect);
                    if let Some(area) = area {
                        let clip = self.clear_area(area, ppp, clear);
                        #[cfg(feature = "gfx-bench")]
                        let before = Instant::now();
                        let jobs = ctx.tessellate(self.history.visible(clip, ppp), ppp);
                        #[cfg(feature = "gfx-bench")]
                        self.metrics.start(self.painter.gl(), before.elapsed());
                        self.painter
                            .paint_and_update_textures(self.size, ppp, &jobs, delta);
                        #[cfg(feature = "gfx-bench")]
                        if std::env::var_os("KERNAL_VERIFY_DAMAGE").is_some() {
                            let partial = self.read_back();
                            self.painter.clear(self.size, clear);
                            let all = ctx.tessellate(self.history.all(), ppp);
                            self.painter.paint_primitives(self.size, ppp, &all);
                            let full = self.read_back();
                            assert!(
                                partial == full,
                                "partial redraw differed at byte {:?}",
                                partial.iter().zip(full).position(|(a, b)| *a != b)
                            );
                            eprintln!("verified partial redraw");
                        }
                    } else {
                        #[cfg(feature = "gfx-bench")]
                        let before = Instant::now();
                        let jobs = ctx.tessellate(self.history.all(), ppp);
                        #[cfg(feature = "gfx-bench")]
                        self.metrics.start(self.painter.gl(), before.elapsed());
                        self.painter.clear(self.size, clear);
                        self.painter
                            .paint_and_update_textures(self.size, ppp, &jobs, delta);
                    }
                    if let Some(buffer) = &self.retained {
                        buffer.present(self.painter.gl());
                    }
                    #[cfg(feature = "gfx-bench")]
                    self.metrics.end(self.painter.gl());
                } else if append {
                    // A clipped row may have introduced glyphs used on a later frame.
                    for (id, image) in &delta.set {
                        self.painter.set_texture(*id, image);
                    }
                }

                None
            },
        );
    }

    #[cfg(feature = "gfx-bench")]
    fn read_back(&self) -> Vec<u8> {
        let [w, h] = self.size.map(|v| i32::try_from(v).unwrap());
        let mut data = vec![0; usize::try_from(w).unwrap() * usize::try_from(h).unwrap() * 4];
        // SAFETY: the current context owns this RGBA back buffer. The slice
        // covers all four channels for each physical pixel.
        unsafe {
            self.painter.gl().read_pixels(
                0,
                0,
                w,
                h,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut data)),
            );
        }
        data
    }

    fn release_buffer(&mut self) {
        if let Some(buffer) = self.retained.take() {
            buffer.destroy(self.painter.gl());
        }
    }

    fn begin_frame(&mut self, rect: Pixels) -> Option<Pixels> {
        let gl = self.painter.gl();
        if let Some(buffer) = &self.retained {
            buffer.bind(gl);
            return self.repair.area(rect, self.size, || 1);
        }
        if [rect.width as u32, rect.height as u32] == self.size {
            return None;
        }
        let age = self.surface.buffer_age();
        if age == 0 {
            // Seed from a complete draw. Avoid allocating on resize or when
            // the window system already supplies reusable back buffers.
            self.retained = Retained::new(gl, self.size);
        }
        self.repair.area(rect, self.size, || age)
    }

    pub(super) fn present(&mut self) -> Result<(), GfxError> {
        if let Some(rect) = &self.dirty {
            self.surface
                .swap_buffers_with_damage(&self.context, std::slice::from_ref(rect))
                .map_err(backend_error)?;
            self.repair.record(*rect);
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

#[cfg(feature = "gfx-bench")]
pub(super) struct Metrics {
    pub(super) tessellation: Duration,
    pub(super) submission: Duration,
    pub(super) gpu: Duration,
    query: Option<glow::Query>,
    start: Option<Instant>,
}

#[cfg(feature = "gfx-bench")]
impl Metrics {
    fn new(gl: &glow::Context) -> Self {
        // SAFETY: TIME_ELAPSED is core in our current GL 3.3 context.
        let query = unsafe { gl.create_query().ok() };
        if query.is_none() {
            eprintln!("OpenGL timer unavailable");
        }
        Self {
            tessellation: Duration::ZERO,
            submission: Duration::ZERO,
            gpu: Duration::ZERO,
            query,
            start: None,
        }
    }

    fn reset(&mut self) {
        self.tessellation = Duration::ZERO;
        self.submission = Duration::ZERO;
        self.gpu = Duration::ZERO;
        self.start = None;
    }

    fn start(&mut self, gl: &glow::Context, tessellation: Duration) {
        self.tessellation = tessellation;
        self.start = Some(Instant::now());
        if let Some(query) = self.query {
            // SAFETY: a single paired query runs per painted frame.
            unsafe {
                gl.begin_query(glow::TIME_ELAPSED, query);
            }
        }
    }

    fn end(&mut self, gl: &glow::Context) {
        if self.query.is_some() {
            // SAFETY: paired with start on the same current context.
            unsafe {
                gl.end_query(glow::TIME_ELAPSED);
            }
        }
        self.submission = self.start.unwrap().elapsed();
    }

    fn destroy(&self, gl: &glow::Context) {
        if let Some(query) = self.query {
            // SAFETY: destroy before releasing the current context.
            unsafe {
                gl.delete_query(query);
            }
        }
    }
}

#[cfg(feature = "gfx-bench")]
impl Gl {
    pub(super) fn collect(&mut self) {
        if let (Some(query), Some(_)) = (self.metrics.query, self.metrics.start) {
            // SAFETY: glFinish has completed the query. The benchmark reports
            // sub-second frame timings, well within a 32-bit nanosecond count.
            let ns = unsafe {
                self.painter
                    .gl()
                    .get_query_parameter_u32(query, glow::QUERY_RESULT)
            };
            self.metrics.gpu = Duration::from_nanos(ns.into());
        }
    }
}

impl Drop for Gl {
    fn drop(&mut self) {
        self.release_buffer();
        #[cfg(feature = "gfx-bench")]
        self.metrics.destroy(self.painter.gl());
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

// Buffer age counts successful swaps including the frame in the back buffer.
// Damage submitted to the compositor remains the delta from the last front buffer.
#[derive(Default)]
struct Repair {
    previous: [Option<Pixels>; 3],
}

impl Repair {
    fn record(&mut self, rect: Pixels) {
        self.previous.rotate_right(1);
        self.previous[0] = Some(rect);
    }

    fn area(&self, mut rect: Pixels, size: [u32; 2], age: impl FnOnce() -> u32) -> Option<Pixels> {
        let partial = |r: Pixels| [r.width as u32, r.height as u32] != size;
        if !partial(rect) {
            return None;
        }
        let count = usize::try_from(age().checked_sub(1)?).ok()?;
        for &entry in self.previous.get(..count)? {
            let prev = entry?;
            let x = rect.x.min(prev.x);
            let y = rect.y.min(prev.y);
            let right = (rect.x + rect.width).max(prev.x + prev.width);
            let top = (rect.y + rect.height).max(prev.y + prev.height);
            rect = Pixels::new(x, y, right - x, top - y);
        }
        partial(rect).then_some(rect)
    }
}

impl Gl {
    fn clear_area(&self, area: Pixels, ppp: f32, clear: [f32; 4]) -> egui::Rect {
        let size = self.size;
        // SAFETY: our context is current. Painter::clear disables scissoring,
        // so clear here and give egui_glow the same pixel edges for its clips.
        unsafe {
            let gl = self.painter.gl();
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(area.x, area.y, area.width, area.height);
            gl.clear_color(clear[0], clear[1], clear[2], clear[3]);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
        let top = size[1] as f32 - (area.y + area.height) as f32;
        egui::Rect::from_min_max(
            egui::pos2(area.x as f32, top) / ppp,
            egui::pos2((area.x + area.width) as f32, top + area.height as f32) / ppp,
        )
    }
}
/// GPU-local history for drivers that do not expose EGL buffer age.
struct Retained {
    framebuffer: glow::Framebuffer,
    color: glow::Renderbuffer,
    width: i32,
    height: i32,
}

impl Retained {
    fn new(gl: &glow::Context, size: [u32; 2]) -> Option<Self> {
        let [width, height] = size.map(|v| i32::try_from(v).unwrap());
        // SAFETY: the window context is current. Only return a complete target,
        // restoring the default framebuffer on any allocation failure.
        unsafe {
            let framebuffer = gl.create_framebuffer().ok()?;
            let Ok(color) = gl.create_renderbuffer() else {
                gl.delete_framebuffer(framebuffer);
                return None;
            };
            let buffer = Self {
                framebuffer,
                color,
                width,
                height,
            };
            buffer.bind(gl);
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(color));
            gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, width, height);
            gl.bind_renderbuffer(glow::RENDERBUFFER, None);
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::RENDERBUFFER,
                Some(color),
            );
            if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                buffer.destroy(gl);
                return None;
            }
            Some(buffer)
        }
    }

    fn bind(&self, gl: &glow::Context) {
        // SAFETY: owned by this current window context.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
        }
    }

    fn present(&self, gl: &glow::Context) {
        // SAFETY: both framebuffer extents are identical until invalidation.
        unsafe {
            gl.disable(glow::SCISSOR_TEST);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.framebuffer));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
            gl.blit_framebuffer(
                0,
                0,
                self.width,
                self.height,
                0,
                0,
                self.width,
                self.height,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
        }
    }

    fn destroy(self, gl: &glow::Context) {
        // SAFETY: consuming the target while its context is still current.
        unsafe {
            gl.delete_framebuffer(self.framebuffer);
            gl.delete_renderbuffer(self.color);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backing_size_contains_every_resize_without_reallocating_on_small_shrinks() {
        assert_eq!(capacity(1200, 1100), 1200);
        assert_eq!(capacity(1200, 1300), 1462);
        assert_eq!(capacity(4096, 1024), 1152);
        assert_eq!(capacity(48000, 65535), 65535);
    }

    #[test]
    fn only_incremental_font_atlas_updates_preserve_other_shapes() {
        let image = egui::ColorImage::filled([2, 2], egui::Color32::WHITE);
        let patch = egui::epaint::ImageDelta::partial([1, 1], image.clone(), Default::default());
        let mut delta = egui::TexturesDelta::default();
        delta.set.push((egui::TextureId::Managed(0), patch));
        assert!(glyph_append(&delta));
        delta.set[0].0 = egui::TextureId::Managed(1);
        assert!(!glyph_append(&delta));
        delta.set[0] = (
            egui::TextureId::Managed(0),
            egui::epaint::ImageDelta::full(image, Default::default()),
        );
        assert!(!glyph_append(&delta));
    }

    #[test]
    fn repair_only_unseen_swaps_or_fall_back_to_full_redraw() {
        let mut repair = Repair::default();
        let size = [100, 80];
        let now = Pixels::new(10, 10, 2, 4);
        assert_eq!(repair.area(now, size, || 0), None);
        assert_eq!(repair.area(now, size, || 1), Some(now));
        assert_eq!(repair.area(now, size, || 2), None);
        repair.record(Pixels::new(1, 2, 4, 6));
        repair.record(Pixels::new(12, 8, 5, 2));
        assert_eq!(repair.area(now, size, || 2), Some(Pixels::new(10, 8, 7, 6)));
        assert_eq!(
            repair.area(now, size, || 3),
            Some(Pixels::new(1, 2, 16, 12))
        );
        repair.record(now);
        assert_eq!(repair.area(now, size, || 5), None);
        repair.record(Pixels::new(0, 0, 100, 80));
        assert_eq!(repair.area(now, size, || 2), None);
    }
}
