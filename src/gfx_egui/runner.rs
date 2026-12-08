//! Direct `winit 0.31` + `egui` + `egui-wgpu` window runner.
//!
//! Replaces `eframe` and `egui-winit` with a minimal event-loop and swapchain
//! host so `gfx-egui` stays on `winit 0.31` / `objc2 0.6` / `rustix 1.1` /
//! `thiserror 2` without dragging clipboard, OpenGL, or legacy `objc2 0.5`
//! crates into the graph.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalSize};
use winit::event::{
    ElementState, KeyEvent, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopBuilder};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Theme as WinitTheme, Window, WindowAttributes, WindowId, WindowLevel};

use crate::gfx::{App, Event, GfxError, GfxErrorKind, Theme, WindowOptions};

use super::offscreen::{block_on, read_back};
use super::{
    apply_theme, clear_color, draw, input, screenshot_event, widgets, window_dock, Shared,
};

pub(crate) type EventLoopCustomizer = Box<dyn FnOnce(&mut EventLoopBuilder)>;

/// Native window specification passed to [`run_window`].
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
    pub(crate) event_loop_builder: Option<EventLoopCustomizer>,
}

struct GpuSurface {
    state: egui_wgpu::RenderState,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    renderer: egui_wgpu::Renderer,
}

impl GpuSurface {
    fn new(window: &dyn Window, transparent: bool) -> Result<Self, GfxError> {
        let wgpu_config = egui_wgpu::WgpuConfiguration::default();
        let instance = block_on(wgpu_config.wgpu_setup.new_instance());
        let raw_display_handle = window
            .rwh_06_display_handle()
            .display_handle()
            .map_err(|error| GfxError::new(GfxErrorKind::Backend, error.to_string()))?
            .as_raw();
        let raw_window_handle = window
            .rwh_06_window_handle()
            .window_handle()
            .map_err(|error| GfxError::new(GfxErrorKind::Backend, error.to_string()))?
            .as_raw();
        let target = wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(raw_display_handle),
            raw_window_handle,
        };
        // SAFETY: `window` is owned by `ActiveWindow` and dropped strictly
        // after `GpuSurface` (`gpu` field precedes `window`).
        let surface = unsafe { instance.create_surface_unsafe(target) }
            .map_err(|error| GfxError::new(GfxErrorKind::Backend, error.to_string()))?;
        let state = block_on(egui_wgpu::RenderState::create(
            &wgpu_config,
            &instance,
            Some(&surface),
            egui_wgpu::RendererOptions::default(),
        ))
        .map_err(|error| GfxError::new(GfxErrorKind::Backend, error.to_string()))?;
        let caps = surface.get_capabilities(&state.adapter);
        let alpha_mode = if transparent
            && caps
                .alpha_modes
                .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
        {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else {
            caps.alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Auto)
        };
        let mut usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
        if caps.usages.contains(wgpu::TextureUsages::COPY_SRC) {
            usage |= wgpu::TextureUsages::COPY_SRC;
        }
        let size = window.surface_size();
        let format = state.target_format;
        let config = wgpu::SurfaceConfiguration {
            usage,
            format,
            alpha_mode,
            view_formats: vec![format],
            ..surface
                .get_default_config(&state.adapter, size.width.max(1), size.height.max(1))
                .ok_or_else(|| {
                    GfxError::new(
                        GfxErrorKind::Backend,
                        "the GPU cannot present to this surface",
                    )
                })?
        };
        surface.configure(&state.device, &config);
        let renderer = egui_wgpu::Renderer::new(
            &state.device,
            config.format,
            egui_wgpu::RendererOptions::default(),
        );
        Ok(Self {
            state,
            surface,
            config,
            renderer,
        })
    }

    fn resize(&mut self, width: u32, height: u32) {
        let (width, height) = (width.max(1), height.max(1));
        if self.config.width != width || self.config.height != height {
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&self.state.device, &self.config);
        }
    }

    fn paint(
        &mut self,
        window: &dyn Window,
        full: egui::FullOutput,
        jobs: &[egui::ClippedPrimitive],
        clear: [f32; 4],
        capture: bool,
    ) -> Result<Option<egui::ColorImage>, GfxError> {
        let device = &self.state.device;
        let queue = &self.state.queue;
        for (id, deltas) in &full.textures_delta.set {
            for delta in deltas {
                self.renderer.update_texture(device, queue, *id, delta);
            }
        }
        let output = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(device, &self.config);
                return Ok(None);
            }
            wgpu::CurrentSurfaceTexture::Timeout
            | wgpu::CurrentSurfaceTexture::Occluded
            | wgpu::CurrentSurfaceTexture::Validation => return Ok(None),
        };
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point: full.pixels_per_point,
        };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let user_buffers = self
            .renderer
            .update_buffers(device, queue, &mut encoder, jobs, &screen);
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gfx egui pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: f64::from(clear[0]),
                            g: f64::from(clear[1]),
                            b: f64::from(clear[2]),
                            a: f64::from(clear[3]),
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..wgpu::RenderPassDescriptor::default()
            });
            let mut pass = pass.forget_lifetime();
            self.renderer.render(&mut pass, jobs, &screen);
        }
        let readable = self.config.usage.contains(wgpu::TextureUsages::COPY_SRC);
        let captured = if capture && readable {
            let image = read_back(device, queue, &output.texture, encoder, user_buffers)?;
            Some(to_rgba(image, self.config.format))
        } else {
            queue.submit(user_buffers.into_iter().chain([encoder.finish()]));
            None
        };
        window.pre_present_notify();
        queue.present(output);
        for id in &full.textures_delta.free {
            self.renderer.free_texture(id);
        }
        Ok(captured)
    }
}

fn to_rgba(mut image: egui::ColorImage, format: wgpu::TextureFormat) -> egui::ColorImage {
    if matches!(
        format,
        wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
    ) {
        for pixel in image.pixels_mut() {
            let [b, g, r, a] = pixel.to_array();
            *pixel = egui::Color32::from_rgba_premultiplied(r, g, b, a);
        }
    }
    image
}

struct ActiveWindow {
    // Dropped before `window` so the wgpu surface never outlives its window handle.
    gpu: GpuSurface,
    window: Box<dyn Window>,
}

struct Runner {
    spec: NativeWindowSpec,
    app: Box<dyn App>,
    dock: Option<window_dock::WindowDock>,
    theme: Theme,
    pending_theme: Option<Theme>,
    transparent: bool,
    ctx: egui::Context,
    active: Option<ActiveWindow>,
    start: Instant,
    raw_events: Vec<egui::Event>,
    events: Vec<Event>,
    screenshots: Vec<Event>,
    modifiers: egui::Modifiers,
    pointer_pos: egui::Pos2,
    focused: bool,
    system_theme: Option<egui::Theme>,
    repaint_at: Arc<Mutex<Option<Instant>>>,
    error: Option<GfxError>,
}

impl Runner {
    fn schedule_repaint(&self, delay: Duration) {
        let target = Instant::now()
            .checked_add(delay)
            .unwrap_or_else(Instant::now);
        let mut slot = self
            .repaint_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some(slot.map_or(target, |existing| existing.min(target)));
    }

    fn init_window(&mut self, event_loop: &dyn ActiveEventLoop) -> Result<(), GfxError> {
        let mut attrs = WindowAttributes::default()
            .with_title(self.spec.title.clone())
            .with_surface_size(LogicalSize::new(
                f64::from(self.spec.size.0),
                f64::from(self.spec.size.1),
            ))
            .with_resizable(self.spec.resizable)
            .with_decorations(self.spec.decorations)
            .with_transparent(self.spec.transparent)
            .with_active(self.spec.active);
        if self.spec.always_on_top {
            attrs = attrs.with_window_level(WindowLevel::AlwaysOnTop);
        }
        if let Some((x, y)) = self.spec.position {
            attrs = attrs.with_position(LogicalPosition::new(f64::from(x), f64::from(y)));
        } else if self.spec.centered {
            if let Some(monitor) = event_loop.primary_monitor() {
                if let Some(pos) = monitor.position() {
                    if let Some(mode) = monitor.current_video_mode() {
                        let scale = monitor.scale_factor();
                        let mon_w = f64::from(mode.size().width) / scale;
                        let mon_h = f64::from(mode.size().height) / scale;
                        let x =
                            f64::from(pos.x) / scale + (mon_w - f64::from(self.spec.size.0)) / 2.0;
                        let y =
                            f64::from(pos.y) / scale + (mon_h - f64::from(self.spec.size.1)) / 2.0;
                        attrs = attrs.with_position(LogicalPosition::new(x, y));
                    }
                }
            }
        }
        let window = event_loop
            .create_window(attrs)
            .map_err(|error| GfxError::new(GfxErrorKind::Backend, error.to_string()))?;
        if self.spec.click_through {
            let _ = window.set_cursor_hittest(false);
        }
        if let Some(dock) = self.dock.as_mut() {
            let handle = window
                .rwh_06_window_handle()
                .window_handle()
                .map_err(|error| GfxError::new(GfxErrorKind::Backend, error.to_string()))?;
            dock.attach(handle.as_raw())?;
        }
        self.system_theme = window.theme().map(map_winit_theme);
        let gpu = GpuSurface::new(&*window, self.transparent)?;
        let proxy = event_loop.create_proxy();
        let repaint_at = Arc::clone(&self.repaint_at);
        self.ctx.set_request_repaint_callback(move |info| {
            let target = Instant::now()
                .checked_add(info.delay)
                .unwrap_or_else(Instant::now);
            let mut slot = repaint_at.lock().unwrap_or_else(PoisonError::into_inner);
            *slot = Some(slot.map_or(target, |existing| existing.min(target)));
            proxy.wake_up();
        });
        widgets::observe_system_theme(&self.ctx);
        apply_theme(&self.ctx, self.theme);
        window.request_redraw();
        self.active = Some(ActiveWindow { gpu, window });
        Ok(())
    }

    fn detach_dock(&mut self) {
        if let Some(dock) = self.dock.as_mut() {
            dock.detach();
        }
    }

    fn build_raw_input(&mut self, ppp: f32, size: PhysicalSize<u32>) -> egui::RawInput {
        let logical = egui::vec2(size.width as f32 / ppp, size.height as f32 / ppp);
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
        raw_input
    }

    fn render_frame(&mut self, event_loop: &dyn ActiveEventLoop) {
        let (ppp, size) = {
            let Some(active) = self.active.as_mut() else {
                return;
            };
            let scale = active.window.scale_factor() as f32;
            let ppp = if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            };
            let size: PhysicalSize<u32> = active.window.surface_size();
            active.gpu.resize(size.width, size.height);
            (ppp, size)
        };
        let raw_input = self.build_raw_input(ppp, size);

        if let Some(theme) = self.pending_theme.take() {
            self.theme = theme;
            apply_theme(&self.ctx, theme);
        }
        let mut requested_close = false;
        let mut requested_screenshot = false;
        let mut requested_theme = None;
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
        });

        self.pending_theme = requested_theme;
        if self.pending_theme.is_some() || request_repaint_now {
            self.schedule_repaint(Duration::ZERO);
        }
        if let Some(viewport) = full.viewport_output.get(&egui::ViewportId::ROOT) {
            if viewport.repaint_delay < Duration::MAX {
                self.schedule_repaint(viewport.repaint_delay);
            }
        }
        let clear = clear_color(&self.ctx, self.theme, self.transparent);
        let jobs = self
            .ctx
            .tessellate(full.shapes.clone(), full.pixels_per_point);
        let paint_result = {
            let Some(active) = self.active.as_mut() else {
                return;
            };
            active
                .gpu
                .paint(&*active.window, full, &jobs, clear, requested_screenshot)
        };
        match paint_result {
            Ok(Some(image)) => {
                self.screenshots.push(screenshot_event(&image));
                self.schedule_repaint(Duration::ZERO);
            }
            Ok(None) => {}
            Err(error) => {
                self.error = Some(error);
                self.detach_dock();
                event_loop.exit();
                return;
            }
        }
        if requested_close {
            self.detach_dock();
            event_loop.exit();
        }
    }

    fn handle_key_event(&mut self, event: &KeyEvent) {
        let pressed = event.state == ElementState::Pressed;
        if let Some(key) = map_winit_key(&event.logical_key) {
            self.raw_events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: event.repeat,
                modifiers: self.modifiers,
            });
        }
        if pressed && !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.mac_cmd {
            if let Some(text) = &event.text {
                let text = text.as_str();
                if !text.is_empty() && !text.chars().all(is_control_char) {
                    self.raw_events.push(egui::Event::Text(text.to_owned()));
                }
            }
        }
    }

    fn handle_wheel_event(&mut self, delta: MouseScrollDelta, phase: TouchPhase, ppp: f32) -> bool {
        let (unit, delta) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (egui::MouseWheelUnit::Line, egui::vec2(x, y)),
            MouseScrollDelta::PixelDelta(pos) => (
                egui::MouseWheelUnit::Point,
                egui::vec2(pos.x as f32 / ppp, pos.y as f32 / ppp),
            ),
            _ => return false,
        };
        self.raw_events.push(egui::Event::MouseWheel {
            unit,
            delta,
            phase: map_touch_phase(phase),
            modifiers: self.modifiers,
            source: egui::MouseWheelSource::Unknown,
        });
        true
    }
}

impl ApplicationHandler for Runner {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.active.is_none() {
            if let Err(error) = self.init_window(event_loop) {
                self.error = Some(error);
                event_loop.exit();
            }
        }
    }

    fn proxy_wake_up(&mut self, event_loop: &dyn ActiveEventLoop) {
        let _ = event_loop;
        self.about_to_wait(event_loop);
    }

    fn window_event(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        let ppp = self
            .active
            .as_ref()
            .map_or(1.0, |active| active.window.scale_factor() as f32)
            .max(f32::EPSILON);
        let mut needs_redraw = false;
        match event {
            WindowEvent::CloseRequested => {
                if self.app.close_requested() {
                    self.detach_dock();
                    event_loop.exit();
                }
            }
            WindowEvent::Destroyed => {
                self.detach_dock();
                event_loop.exit();
            }
            WindowEvent::SurfaceResized(size) => {
                if let Some(active) = self.active.as_mut() {
                    active.gpu.resize(size.width, size.height);
                }
                needs_redraw = true;
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                needs_redraw = true;
            }
            WindowEvent::ThemeChanged(theme) => {
                self.system_theme = Some(map_winit_theme(theme));
                needs_redraw = true;
            }
            WindowEvent::Focused(focused) => {
                self.focused = focused;
                self.raw_events.push(egui::Event::WindowFocused(focused));
                needs_redraw = true;
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = map_modifiers(mods.state());
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } => {
                self.handle_key_event(&event);
                needs_redraw = true;
            }
            WindowEvent::PointerMoved { position, .. } => {
                self.pointer_pos = egui::pos2(position.x as f32 / ppp, position.y as f32 / ppp);
                self.raw_events
                    .push(egui::Event::PointerMoved(self.pointer_pos));
                needs_redraw = true;
            }
            WindowEvent::PointerLeft { .. } => {
                self.raw_events.push(egui::Event::PointerGone);
                needs_redraw = true;
            }
            WindowEvent::PointerButton {
                state,
                position,
                button,
                ..
            } => {
                self.pointer_pos = egui::pos2(position.x as f32 / ppp, position.y as f32 / ppp);
                if let Some(button) = button.mouse_button().and_then(map_mouse_button) {
                    self.raw_events.push(egui::Event::PointerButton {
                        pos: self.pointer_pos,
                        button,
                        pressed: state == ElementState::Pressed,
                        modifiers: self.modifiers,
                    });
                    needs_redraw = true;
                }
            }
            WindowEvent::MouseWheel { delta, phase, .. } => {
                needs_redraw = self.handle_wheel_event(delta, phase, ppp);
            }
            WindowEvent::RedrawRequested => {
                self.render_frame(event_loop);
            }
            _ => {}
        }
        if needs_redraw {
            if let Some(active) = self.active.as_ref() {
                active.window.request_redraw();
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        if event_loop.exiting() {
            return;
        }
        let deadline = *self
            .repaint_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match deadline {
            Some(at) if at <= Instant::now() => {
                *self
                    .repaint_at
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = None;
                if let Some(active) = self.active.as_ref() {
                    active.window.request_redraw();
                }
                event_loop.set_control_flow(ControlFlow::Wait);
            }
            Some(at) => {
                event_loop.set_control_flow(ControlFlow::WaitUntil(at));
            }
            None => {
                event_loop.set_control_flow(ControlFlow::Wait);
            }
        }
    }
}

pub(crate) fn run_window(
    options: &WindowOptions,
    mut spec: NativeWindowSpec,
    app: Box<dyn App>,
    dock: Option<window_dock::WindowDock>,
) -> Result<(), GfxError> {
    use winit::event_loop::run_on_demand::EventLoopExtRunOnDemand as _;

    let mut builder = EventLoop::builder();
    if let Some(customize) = spec.event_loop_builder.take() {
        customize(&mut builder);
    }
    let mut event_loop = builder
        .build()
        .map_err(|error| GfxError::new(GfxErrorKind::Backend, error.to_string()))?;
    let mut runner = Runner {
        spec,
        app,
        dock,
        theme: options.theme,
        pending_theme: None,
        transparent: options.transparent,
        ctx: egui::Context::default(),
        active: None,
        start: Instant::now(),
        raw_events: Vec::new(),
        events: Vec::new(),
        screenshots: Vec::new(),
        modifiers: egui::Modifiers::NONE,
        pointer_pos: egui::Pos2::ZERO,
        focused: true,
        system_theme: None,
        repaint_at: Arc::new(Mutex::new(None)),
        error: None,
    };
    event_loop
        .run_app_on_demand(&mut runner)
        .map_err(|error| GfxError::new(GfxErrorKind::Backend, error.to_string()))?;
    runner.detach_dock();
    if let Some(error) = runner.error {
        return Err(error);
    }
    Ok(())
}

fn map_winit_theme(theme: WinitTheme) -> egui::Theme {
    match theme {
        WinitTheme::Light => egui::Theme::Light,
        WinitTheme::Dark => egui::Theme::Dark,
    }
}

fn map_modifiers(state: ModifiersState) -> egui::Modifiers {
    let ctrl = state.control_key();
    let mac_cmd = state.meta_key();
    egui::Modifiers {
        alt: state.alt_key(),
        ctrl,
        shift: state.shift_key(),
        mac_cmd,
        command: ctrl || mac_cmd,
    }
}

fn map_mouse_button(button: MouseButton) -> Option<egui::PointerButton> {
    match button {
        MouseButton::Left => Some(egui::PointerButton::Primary),
        MouseButton::Right => Some(egui::PointerButton::Secondary),
        MouseButton::Middle => Some(egui::PointerButton::Middle),
        MouseButton::Back => Some(egui::PointerButton::Extra1),
        MouseButton::Forward => Some(egui::PointerButton::Extra2),
        _ => None,
    }
}

fn map_touch_phase(phase: TouchPhase) -> egui::TouchPhase {
    match phase {
        TouchPhase::Started => egui::TouchPhase::Start,
        TouchPhase::Moved => egui::TouchPhase::Move,
        TouchPhase::Ended => egui::TouchPhase::End,
        TouchPhase::Cancelled => egui::TouchPhase::Cancel,
    }
}

fn is_control_char(ch: char) -> bool {
    ch.is_control() || ('\u{e000}'..='\u{f8ff}').contains(&ch)
}

fn map_winit_key(key: &Key) -> Option<egui::Key> {
    match key {
        Key::Named(named) => map_named_key(*named),
        Key::Character(text) if text.as_str() == " " => Some(egui::Key::Space),
        Key::Character(text) => egui::Key::from_name(text.as_str()),
        _ => None,
    }
}

fn map_named_key(named: NamedKey) -> Option<egui::Key> {
    use egui::Key as E;
    use NamedKey as N;
    Some(match named {
        N::Enter => E::Enter,
        N::Escape => E::Escape,
        N::Tab => E::Tab,
        N::Backspace => E::Backspace,
        N::Delete => E::Delete,
        N::ArrowUp => E::ArrowUp,
        N::ArrowDown => E::ArrowDown,
        N::ArrowLeft => E::ArrowLeft,
        N::ArrowRight => E::ArrowRight,
        N::Home => E::Home,
        N::End => E::End,
        N::PageUp => E::PageUp,
        N::PageDown => E::PageDown,
        N::Insert => E::Insert,
        N::F1 => E::F1,
        N::F2 => E::F2,
        N::F3 => E::F3,
        N::F4 => E::F4,
        N::F5 => E::F5,
        N::F6 => E::F6,
        N::F7 => E::F7,
        N::F8 => E::F8,
        N::F9 => E::F9,
        N::F10 => E::F10,
        N::F11 => E::F11,
        N::F12 => E::F12,
        _ => return None,
    })
}
