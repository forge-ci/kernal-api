//! Neutral `egui` frame host driving platform-native `gfx-egui` windows.
//!
//! Replaces `eframe`, `egui-winit`, `egui-wgpu`, `wgpu`, and `winit` with a
//! thin neutral state machine paired with each platform's concrete native
//! window host (`src/platform_{linux,macos,win}/gfx_window.rs`).

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use raw_window_handle::RawWindowHandle;

use crate::gfx::{App, Event, GfxError, Theme, WindowOptions};

use super::rasterizer::SoftwareRenderer;
use super::{
    apply_theme, clear_color, draw, input, screenshot_event, widgets, window_dock, Shared,
};

/// Native window specification passed to [`run_window`].
#[allow(dead_code, reason = "some hints are platform-specific")]
pub(crate) struct NativeWindowSpec {
    pub(crate) title: String,
    pub(crate) size: (f32, f32),
    pub(crate) position: Option<(f32, f32)>,
    pub(crate) centered: bool,
    pub(crate) resizable: bool,
    pub(crate) decorations: bool,
    pub(crate) transparent: bool,
    pub(crate) click_through: bool,
    pub(crate) always_on_top: bool,
    pub(crate) active: bool,
}

/// Neutral per-window `egui` + software rasterizer state driven by a concrete
/// platform window loop.
pub(crate) struct FrameHost {
    app: Box<dyn App>,
    dock: Option<window_dock::WindowDock>,
    theme: Theme,
    pending_theme: Option<Theme>,
    transparent: bool,
    ctx: egui::Context,
    renderer: SoftwareRenderer,
    start: Instant,
    raw_events: Vec<egui::Event>,
    events: Vec<Event>,
    screenshots: Vec<Event>,
    focused: bool,
    system_theme: Option<egui::Theme>,
    repaint_at: Arc<Mutex<Option<Instant>>>,
    closed: bool,
    pending_focus: bool,
    pending_attention: bool,
}

impl FrameHost {
    pub(crate) fn new(
        options: &WindowOptions,
        app: Box<dyn App>,
        dock: Option<window_dock::WindowDock>,
    ) -> Self {
        let ctx = egui::Context::default();
        widgets::observe_system_theme(&ctx);
        apply_theme(&ctx, options.theme);
        Self {
            app,
            dock,
            theme: options.theme,
            pending_theme: None,
            transparent: options.transparent,
            ctx,
            renderer: SoftwareRenderer::new(),
            start: Instant::now(),
            raw_events: Vec::new(),
            events: Vec::new(),
            screenshots: Vec::new(),
            focused: true,
            system_theme: None,
            repaint_at: Arc::new(Mutex::new(Some(Instant::now()))),
            closed: false,
            pending_focus: false,
            pending_attention: false,
        }
    }

    pub(crate) fn set_wake_callback(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        let repaint_at = Arc::clone(&self.repaint_at);
        self.ctx.set_request_repaint_callback(move |info| {
            let target = Instant::now()
                .checked_add(info.delay)
                .unwrap_or_else(Instant::now);
            let mut slot = repaint_at.lock().unwrap_or_else(PoisonError::into_inner);
            *slot = Some(slot.map_or(target, |existing| existing.min(target)));
            wake();
        });
    }

    #[allow(dead_code, reason = "used by Windows and macOS window-dock hosts")]
    pub(crate) fn attach_dock(&mut self, handle: RawWindowHandle) -> Result<(), GfxError> {
        if let Some(dock) = self.dock.as_mut() {
            dock.attach(handle)?;
        }
        Ok(())
    }

    pub(crate) fn detach_dock(&mut self) {
        if let Some(dock) = self.dock.as_mut() {
            dock.detach();
        }
    }

    pub(crate) fn push_event(&mut self, event: egui::Event) {
        self.raw_events.push(event);
        self.schedule_repaint(Duration::ZERO);
    }

    pub(crate) fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
        self.push_event(egui::Event::WindowFocused(focused));
    }

    #[allow(dead_code, reason = "used on platforms with live theme notifications")]
    pub(crate) fn set_system_theme(&mut self, theme: Option<egui::Theme>) {
        self.system_theme = theme;
        self.schedule_repaint(Duration::ZERO);
    }

    pub(crate) fn schedule_repaint(&self, delay: Duration) {
        let target = Instant::now()
            .checked_add(delay)
            .unwrap_or_else(Instant::now);
        let mut slot = self
            .repaint_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some(slot.map_or(target, |existing| existing.min(target)));
    }

    pub(crate) fn next_repaint_delay(&self) -> Option<Duration> {
        let slot = self
            .repaint_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        slot.map(|at| at.saturating_duration_since(Instant::now()))
    }

    pub(crate) fn repaint_due(&self) -> bool {
        let mut slot = self
            .repaint_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if slot.is_some_and(|at| at <= Instant::now()) {
            *slot = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn should_close(&self) -> bool {
        self.closed
    }

    #[allow(dead_code, reason = "used by Linux and Windows window hosts")]
    pub(crate) fn request_close(&mut self) {
        if self.app.close_requested() {
            self.closed = true;
        }
    }

    pub(crate) fn take_focus_request(&mut self) -> bool {
        std::mem::take(&mut self.pending_focus)
    }

    pub(crate) fn take_attention_request(&mut self) -> bool {
        std::mem::take(&mut self.pending_attention)
    }

    /// Run one `egui` layout/paint pass and rasterize it into an internal
    /// premultiplied RGBA8 framebuffer of size `width x height`.
    #[allow(
        clippy::cast_precision_loss,
        reason = "window sizes are well below 2^24"
    )]
    pub(crate) fn render(&mut self, width: u32, height: u32, ppp: f32) -> &[u8] {
        let (w, h) = (width.max(1), height.max(1));
        let ppp = if ppp.is_finite() && ppp > 0.0 {
            ppp
        } else {
            1.0
        };
        let logical = egui::vec2(w as f32 / ppp, h as f32 / ppp);
        let mut raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, logical)),
            time: Some(self.start.elapsed().as_secs_f64()),
            events: std::mem::take(&mut self.raw_events),
            focused: self.focused,
            system_theme: self.system_theme,
            ..egui::RawInput::default()
        };
        raw_input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(ppp);

        if let Some(theme) = self.pending_theme.take() {
            self.theme = theme;
            apply_theme(&self.ctx, theme);
        }
        let mut requested_close = false;
        let mut requested_screenshot = false;
        let mut requested_theme = None;
        let mut requested_focus = false;
        let mut requested_attention = false;
        let mut request_repaint_now = false;

        let full = self.ctx.run_ui(raw_input, |ui| {
            let ctx = ui.ctx().clone();
            widgets::observe_system_theme(&ctx);
            self.events.clear();
            ctx.input(|inp| input::translate(&inp.events, &mut self.events));
            self.events.append(&mut self.screenshots);
            if let Some(event) = self
                .dock
                .as_mut()
                .and_then(window_dock::WindowDock::take_event)
            {
                self.events.insert(0, event);
            }
            let mut shared = Shared::new(std::mem::take(&mut self.events));
            if let Some(dock) = self.dock.as_mut() {
                shared.dock = true;
                shared.monitors = dock.monitors();
            }
            let app = &mut *self.app;
            draw(ui, self.transparent, &mut shared, &mut |frame| {
                app.frame(frame)
            });
            if let Some(dock) = self.dock.as_mut() {
                let moved = shared.monitor.is_some();
                dock.update(shared.monitor.take(), shared.dock_length.take());
                if moved {
                    request_repaint_now = true;
                }
            }
            self.events = shared.events;
            requested_theme = shared.theme;
            requested_screenshot = shared.screenshot;
            requested_close = shared.close;
            requested_focus = shared.request_focus;
            requested_attention = shared.request_attention;
        });

        self.pending_focus |= requested_focus;
        self.pending_attention |= requested_attention;

        self.pending_theme = requested_theme;
        if self.pending_theme.is_some() || request_repaint_now {
            self.schedule_repaint(Duration::ZERO);
        }
        if let Some(viewport) = full.viewport_output.get(&egui::ViewportId::ROOT) {
            if viewport.repaint_delay < Duration::MAX {
                self.schedule_repaint(viewport.repaint_delay);
            }
        }
        if requested_close {
            self.closed = true;
        }
        let clear = clear_color(&self.ctx, self.theme, self.transparent);
        let jobs = self.ctx.tessellate(full.shapes, full.pixels_per_point);
        for (id, delta) in &full.textures_delta.set {
            self.renderer.update_texture(*id, delta);
        }
        let _ = self
            .renderer
            .paint(w, h, full.pixels_per_point, &jobs, clear);
        if requested_screenshot {
            let image = self.renderer.snapshot_image(w, h);
            self.screenshots.push(screenshot_event(&image));
            self.schedule_repaint(Duration::ZERO);
        }
        for id in &full.textures_delta.free {
            self.renderer.free_texture(id);
        }
        self.renderer.rgba()
    }
}

/// Run `app` in a native platform window driven by `egui` + software rasterizer.
pub(crate) fn run_window(
    options: &WindowOptions,
    spec: NativeWindowSpec,
    app: Box<dyn App>,
    dock: Option<window_dock::WindowDock>,
) -> Result<(), GfxError> {
    let host = FrameHost::new(options, app, dock);
    crate::native_gfx_window::run(spec, host)
}
