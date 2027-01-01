//! Neutral `egui` frame host driving platform-native `gfx-egui` windows.
//!
//! Replaces `eframe`, `egui-winit`, `egui-wgpu`, `wgpu`, and `winit` with a
//! thin neutral state machine paired with each platform's concrete native
//! window host (`src/platform_{linux,macos,win}/gfx_window.rs`).

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use raw_window_handle::RawWindowHandle;
use zeroize::Zeroizing;

use crate::gfx::{App, DockLength, Event, GfxError, Monitor, Theme, WindowOptions};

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
    #[cfg(feature = "gfx-bench")]
    pub(crate) bench_layout: Duration,
    app: Box<dyn App>,
    dock: Option<window_dock::WindowDock>,
    /// The last frame's `set_monitor` / `set_dock_length` requests.
    dock_monitor: Option<Monitor>,
    dock_length: Option<DockLength>,
    theme: Theme,
    pending_theme: Option<Theme>,
    transparent: bool,
    ctx: egui::Context,
    renderer: SoftwareRenderer,
    history: super::damage::History,
    size: [u32; 2],
    damage: Option<[usize; 4]>,
    external: bool,
    cached_shapes: usize,
    background: Vec<u8>,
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
    pending_paste: bool,
    pending_copy: Option<String>,
}

/// Most clipboard bytes a host reads for one paste. The secret field keeps at
/// most 65536 bytes; the slack lets a host drop an oversized clipboard
/// instead of reading it without bound.
pub(crate) const CLIPBOARD_TEXT_LIMIT: usize = 1 << 20;

/// Whether a frame asked for the clipboard through egui's
/// `ViewportCommand::RequestPaste` (a field's right-click Paste item, #773).
pub(crate) fn requests_paste(full: &egui::FullOutput) -> bool {
    full.viewport_output
        .get(&egui::ViewportId::ROOT)
        .is_some_and(|viewport| {
            viewport
                .commands
                .contains(&egui::ViewportCommand::RequestPaste)
        })
}

/// Whether a key press is the platform paste shortcut: Command+V (`command`
/// is Ctrl on Linux and Windows, Cmd on macOS) or Shift+Insert. The native
/// hosts do not run `egui-winit`, which is what normally turns this key
/// into `egui::Event::Paste`, so [`FrameHost::push_event`] does it here.
pub(crate) fn is_paste_shortcut(event: &egui::Event) -> bool {
    let egui::Event::Key {
        key,
        pressed: true,
        modifiers,
        ..
    } = event
    else {
        return false;
    };
    match key {
        egui::Key::V => modifiers.command && !modifiers.alt,
        egui::Key::Insert => {
            modifiers.shift && !modifiers.ctrl && !modifiers.alt && !modifiers.command
        }
        _ => false,
    }
}

/// The clipboard event a key press stands for: Command+C or Ctrl+Insert
/// copies, Command+X or Shift+Delete cuts. As with [`is_paste_shortcut`],
/// `egui-winit` normally does this translation; text fields and selectable
/// labels act on `egui::Event::Copy` / `Cut`, never on the key itself.
pub(crate) fn clipboard_shortcut(event: &egui::Event) -> Option<egui::Event> {
    let egui::Event::Key {
        key,
        pressed: true,
        modifiers,
        ..
    } = event
    else {
        return None;
    };
    let command_only = modifiers.command && !modifiers.alt;
    let lone = |held: bool, others: [bool; 3]| held && others.iter().all(|other| !other);
    match key {
        egui::Key::C if command_only => Some(egui::Event::Copy),
        egui::Key::X if command_only => Some(egui::Event::Cut),
        egui::Key::Insert
            if lone(
                modifiers.ctrl,
                [modifiers.shift, modifiers.alt, modifiers.mac_cmd],
            ) =>
        {
            Some(egui::Event::Copy)
        }
        egui::Key::Delete
            if lone(
                modifiers.shift,
                [modifiers.ctrl, modifiers.alt, modifiers.command],
            ) =>
        {
            Some(egui::Event::Cut)
        }
        _ => None,
    }
}

/// The text a frame asked to put on the system clipboard: a field's or
/// label's answer to Copy / Cut, or `Frame::copy_text`. The last one wins.
pub(crate) fn copied_text(output: &mut egui::PlatformOutput) -> Option<String> {
    let mut copied = None;
    output.commands.retain_mut(|command| match command {
        egui::OutputCommand::CopyText(text) => {
            copied = Some(std::mem::take(text));
            false
        }
        _ => true,
    });
    copied
}

impl Drop for FrameHost {
    fn drop(&mut self) {
        // A `gfx::Waker` keeps the context alive past the window; from here
        // on its wakes must not reach a host loop that no longer exists.
        self.ctx.set_request_repaint_callback(|_| {});
    }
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
            dock_monitor: None,
            dock_length: None,
            theme: options.theme,
            pending_theme: None,
            transparent: options.transparent,
            ctx,
            renderer: SoftwareRenderer::new(),
            history: super::damage::History::default(),
            size: [0; 2],
            damage: None,
            external: false,
            cached_shapes: 0,
            background: Vec::new(),
            #[cfg(feature = "gfx-bench")]
            bench_layout: Duration::ZERO,
            start: Instant::now(),
            raw_events: Vec::new(),
            events: Vec::new(),
            screenshots: Vec::new(),
            focused: false,
            system_theme: None,
            repaint_at: Arc::new(Mutex::new(Some(Instant::now()))),
            closed: false,
            pending_focus: false,
            pending_attention: false,
            pending_paste: false,
            pending_copy: None,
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

    /// The dock and the move the last frame asked for, if any. The platform
    /// host applies the update after the frame, with no borrow its message
    /// handler needs, then calls [`Self::restore_dock`].
    #[allow(dead_code, reason = "used by Windows and macOS window-dock hosts")]
    pub(crate) fn take_dock_update(&mut self) -> Option<window_dock::DockUpdate> {
        let monitor = self.dock_monitor.take();
        let length = self.dock_length.take();
        if monitor.is_none() && length.is_none() {
            return None;
        }
        let dock = self.dock.take()?;
        if monitor.is_some() {
            // Deliver `Event::Monitor` promptly.
            self.schedule_repaint(Duration::ZERO);
        }
        Some(window_dock::DockUpdate {
            dock,
            monitor,
            length,
        })
    }

    #[allow(dead_code, reason = "used by Windows and macOS window-dock hosts")]
    pub(crate) fn restore_dock(&mut self, dock: window_dock::WindowDock) {
        self.dock = Some(dock);
    }

    pub(crate) fn push_event(&mut self, event: egui::Event) {
        if !self.focused
            && matches!(
                event,
                egui::Event::Key { pressed: true, .. }
                    | egui::Event::Text(_)
                    | egui::Event::Paste(_)
            )
        {
            // Receiving keyboard or paste input proves the OS routed input to
            // this window (e.g. X11 PointerRoot focus without FocusIn, or key
            // batched ahead of focus); activate focus before processing the key
            // so egui's `has_focus()` never drops the first character.
            self.focused = true;
            self.raw_events.push(egui::Event::WindowFocused(true));
        }
        self.pending_paste |= is_paste_shortcut(&event);
        let clipboard = clipboard_shortcut(&event);
        self.raw_events.push(event);
        self.raw_events.extend(clipboard);
        self.schedule_repaint(Duration::ZERO);
    }

    /// The user pressed the paste shortcut since the last call. The native
    /// host answers by reading the system clipboard (now or when the
    /// selection arrives) and calling [`Self::paste`].
    pub(crate) fn take_paste_request(&mut self) -> bool {
        std::mem::take(&mut self.pending_paste)
    }

    /// Deliver clipboard text read for a paste request as one
    /// `egui::Event::Paste`. The buffer moves into the event without a copy;
    /// the secret field scrubs it after the frame. Empty text is ignored.
    pub(crate) fn paste(&mut self, mut text: Zeroizing<String>) {
        if text.is_empty() {
            return;
        }
        self.push_event(egui::Event::Paste(std::mem::take(&mut *text)));
    }

    /// Text the app copied since the last call (Ctrl+C / Ctrl+X in a field
    /// or over selected label text, a context-menu Copy, `Frame::copy_text`).
    /// The native host answers by taking ownership of the system clipboard.
    pub(crate) fn take_copy_request(&mut self) -> Option<String> {
        self.pending_copy.take()
    }

    #[allow(dead_code, reason = "used by platform window hosts")]
    pub(crate) fn is_focused(&self) -> bool {
        self.focused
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
    pub(crate) fn render(&mut self, width: u32, height: u32, ppp: f32) -> &[u8] {
        self.render_damaged(width, height, ppp).0
    }

    /// Render into a retained, native-order pixel buffer supplied by the host.
    #[allow(dead_code, reason = "used by hosts with writable presentation buffers")]
    pub(crate) fn render_bgra(
        &mut self,
        width: u32,
        height: u32,
        ppp: f32,
        output: &mut [u8],
        fresh: bool,
    ) -> Option<[usize; 4]> {
        if fresh {
            self.history.invalidate();
        }
        self.render_with(
            width,
            height,
            ppp,
            1.0 / 60.,
            Some(output),
            |_, _, shapes, _, _| Some(shapes),
        );
        self.damage
    }

    pub(crate) fn render_damaged(
        &mut self,
        width: u32,
        height: u32,
        ppp: f32,
    ) -> (&[u8], Option<[usize; 4]>) {
        self.render_with(
            width,
            height,
            ppp,
            1.0 / 60.0,
            None,
            |_, _, shapes, _, _| Some(shapes),
        );
        (self.renderer.rgba(), self.damage)
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "window sizes are well below 2^24"
    )]
    pub(crate) fn render_with(
        &mut self,
        width: u32,
        height: u32,
        ppp: f32,
        predicted_dt: f32,
        target: Option<&mut [u8]>,
        paint: impl FnOnce(
            &egui::Context,
            f32,
            Vec<egui::epaint::ClippedShape>,
            &egui::TexturesDelta,
            [f32; 4],
        ) -> Option<Vec<egui::epaint::ClippedShape>>,
    ) -> &[u8] {
        #[cfg(feature = "gfx-bench")]
        let started = Instant::now();
        let (w, h) = (width.max(1), height.max(1));
        let ppp = if ppp.is_finite() && ppp > 0.0 {
            ppp
        } else {
            1.0
        };
        let logical = egui::vec2(w as f32 / ppp, h as f32 / ppp);
        let mut raw_input = egui::RawInput {
            predicted_dt,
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

        let mut full = self.ctx.run_ui(raw_input, |ui| {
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
            if self.dock.is_some() {
                self.dock_monitor = shared.monitor.take().or(self.dock_monitor.take());
                self.dock_length = shared.dock_length.take().or(self.dock_length.take());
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
        if self.pending_theme.is_some() {
            self.schedule_repaint(Duration::ZERO);
        }
        if let Some(viewport) = full.viewport_output.get(&egui::ViewportId::ROOT) {
            if viewport.repaint_delay < Duration::MAX {
                self.schedule_repaint(viewport.repaint_delay);
            }
        }
        if let Some(text) = copied_text(&mut full.platform_output) {
            self.pending_copy = Some(text);
        }
        if requests_paste(&full) {
            // A field's Paste menu item: answered like the shortcut.
            self.pending_paste = true;
            self.schedule_repaint(Duration::ZERO);
        }
        if requested_close {
            self.closed = true;
        }
        #[cfg(feature = "gfx-bench")]
        {
            self.bench_layout = started.elapsed();
        }
        self.rasterize(w, h, full, requested_screenshot, target, paint)
    }

    fn rasterize(
        &mut self,
        w: u32,
        h: u32,
        full: egui::FullOutput,
        requested_screenshot: bool,
        target: Option<&mut [u8]>,
        paint: impl FnOnce(
            &egui::Context,
            f32,
            Vec<egui::epaint::ClippedShape>,
            &egui::TexturesDelta,
            [f32; 4],
        ) -> Option<Vec<egui::epaint::ClippedShape>>,
    ) -> &[u8] {
        // A replacement atlas can move the glyphs used by a retained label.
        if full
            .textures_delta
            .set
            .iter()
            .any(|(id, delta)| *id == egui::TextureId::Managed(0) && delta.pos.is_none())
        {
            super::invalidate_retained(&self.ctx);
        }
        let clear = clear_color(&self.ctx, self.theme, self.transparent);

        for (id, delta) in &full.textures_delta.set {
            self.renderer.update_texture(*id, delta);
        }
        // Mirror atlas deltas so an on-demand capture always uses the reference renderer.
        if requested_screenshot {
            let jobs = self
                .ctx
                .tessellate(full.shapes.clone(), full.pixels_per_point);
            let _ = self
                .renderer
                .paint(w, h, full.pixels_per_point, &jobs, clear);
            let image = self.renderer.snapshot_image(w, h);
            self.screenshots.push(screenshot_event(&image));
            self.schedule_repaint(Duration::ZERO);
        }
        self.damage = None;
        if self.external != target.is_some() {
            self.history.invalidate();
            self.external = target.is_some();
        }
        let shapes = paint(
            &self.ctx,
            full.pixels_per_point,
            full.shapes,
            &full.textures_delta,
            clear,
        );
        if requested_screenshot {
            self.history.invalidate();
            if let Some(output) = target {
                for (src, dst) in self
                    .renderer
                    .rgba()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(output.as_chunks_mut::<4>().0)
                {
                    *dst = [src[2], src[1], src[0], src[3]];
                }
            }
        } else if let Some(shapes) = shapes {
            self.paint_software(
                [w, h],
                full.pixels_per_point,
                shapes,
                &full.textures_delta,
                clear,
                target,
            );
        } else {
            // A capture or GL draw can replace the software framebuffer or skip updates.
            self.history.invalidate();
        }
        if !full.textures_delta.free.is_empty() {
            self.history.invalidate();
        }
        for id in &full.textures_delta.free {
            self.renderer.free_texture(id);
        }
        self.renderer.rgba()
    }
    fn paint_software(
        &mut self,
        [w, h]: [u32; 2],
        ppp: f32,
        shapes: Vec<egui::epaint::ClippedShape>,
        delta: &egui::TexturesDelta,
        clear: [f32; 4],
        target: Option<&mut [u8]>,
    ) {
        let full_rect = [0, 0, w as usize, h as usize];
        if self.size != [w, h] {
            // Avoid cloning a whole scene on each step of a resize.
            self.size = [w, h];
            self.history.invalidate();
            let jobs = self.ctx.tessellate(shapes, ppp);
            self.renderer
                .paint_region(w, h, ppp, &jobs, clear, full_rect, None, target);
            return;
        }
        // A partial Managed(0) patch only appends to the font atlas.
        let invalidate = !delta.free.is_empty()
            || delta
                .set
                .iter()
                .any(|(id, patch)| *id != egui::TextureId::Managed(0) || patch.pos.is_none());
        let dirty = self.history.update(shapes, ppp, clear, invalidate);
        self.damage = super::damage::physical(dirty, ppp, [w, h]);
        if self.history.common < self.cached_shapes {
            self.cached_shapes = 0;
        }
        // Only verification needs to read the destination after painting.
        #[cfg(feature = "gfx-bench")]
        let mut verification_target = target;
        #[cfg(feature = "gfx-bench")]
        let target = verification_target.as_deref_mut();
        match self.damage {
            None => {
                let jobs = self.ctx.tessellate(self.history.all(), ppp);
                self.renderer
                    .paint_region(w, h, ppp, &jobs, clear, full_rect, None, target);
            }
            Some([0, 0, 0, 0]) => {}
            Some(rect) => {
                // A scrolling viewport often overlays a large static scene. Save
                // that prefix once and restore only the rows being repaired.
                let [x, y, r, b] = rect;
                if self.cached_shapes == 0
                    && self.history.common > 0
                    && (r - x) * (b - y) >= 64 * 1024
                    && u64::from(w) * u64::from(h) <= 8 * 1024 * 1024
                {
                    let bg = self.ctx.tessellate(self.history.prefix(), ppp);
                    self.renderer.save_background(
                        [w, h],
                        ppp,
                        &bg,
                        clear,
                        &mut self.background,
                        self.external,
                    );
                    self.cached_shapes = self.history.common;
                }
                let jobs = self
                    .ctx
                    .tessellate(self.history.repair(self.cached_shapes, rect, ppp), ppp);
                let under = (self.cached_shapes != 0).then_some(self.background.as_slice());
                self.renderer
                    .paint_region(w, h, ppp, &jobs, clear, rect, under, target);
            }
        }
        #[cfg(feature = "gfx-bench")]
        if self.damage.is_some() && crate::env::EnvKey::KernalVerifyDamage.flag() {
            let partial = if let Some(target) = verification_target {
                let mut bytes = target[..w as usize * h as usize * 4].to_vec();
                for pixel in bytes.as_chunks_mut::<4>().0 {
                    pixel.swap(0, 2);
                }
                bytes
            } else {
                self.renderer.rgba().to_vec()
            };
            let jobs = self.ctx.tessellate(self.history.all(), ppp);
            let full = self.renderer.paint(w, h, ppp, &jobs, clear);
            assert!(
                partial == full,
                "software damage {:?} differed at byte {:?}",
                self.damage,
                partial.iter().zip(full).position(|(x, y)| x != y)
            );
            eprintln!("verified software redraw {:?}", self.damage);
        }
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use zeroize::Zeroizing;

    use super::{clipboard_shortcut, is_paste_shortcut, requests_paste, FrameHost};
    use crate::gfx::{App, Frame, WindowOptions};

    fn key(key: egui::Key, pressed: bool, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        }
    }

    const CTRL: egui::Modifiers = egui::Modifiers {
        alt: false,
        ctrl: true,
        shift: false,
        mac_cmd: false,
        command: true,
    };
    const MAC_CMD: egui::Modifiers = egui::Modifiers {
        alt: false,
        ctrl: false,
        shift: false,
        mac_cmd: true,
        command: true,
    };

    #[test]
    fn paste_shortcut_matches_command_v_and_shift_insert_only() {
        use egui::{Key, Modifiers};
        assert!(is_paste_shortcut(&key(Key::V, true, CTRL)));
        assert!(is_paste_shortcut(&key(Key::V, true, MAC_CMD)));
        assert!(is_paste_shortcut(&key(
            Key::V,
            true,
            CTRL | Modifiers::SHIFT
        )));
        assert!(is_paste_shortcut(&key(Key::Insert, true, Modifiers::SHIFT)));

        assert!(!is_paste_shortcut(&key(Key::V, false, CTRL)), "release");
        assert!(!is_paste_shortcut(&key(Key::V, true, Modifiers::NONE)));
        assert!(!is_paste_shortcut(&key(
            Key::V,
            true,
            CTRL | Modifiers::ALT
        )));
        assert!(!is_paste_shortcut(&key(Key::Insert, true, Modifiers::NONE)));
        assert!(!is_paste_shortcut(&key(Key::Insert, true, CTRL)));
        assert!(!is_paste_shortcut(&key(Key::C, true, CTRL)));
        assert!(!is_paste_shortcut(&egui::Event::Text("v".into())));
    }

    #[test]
    fn request_paste_viewport_command_is_a_paste_request() {
        let ctx = egui::Context::default();
        let frame = |command: Option<egui::ViewportCommand>| {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                if let Some(command) = command.clone() {
                    ui.ctx().send_viewport_cmd(command);
                }
            })
        };
        assert!(!requests_paste(&frame(None)));
        assert!(!requests_paste(&frame(Some(egui::ViewportCommand::Focus))));
        assert!(requests_paste(&frame(Some(
            egui::ViewportCommand::RequestPaste
        ))));
    }

    #[test]
    fn clipboard_shortcuts_become_copy_and_cut_events() {
        use egui::{Event, Key, Modifiers};
        let copy = |event: &Event| matches!(clipboard_shortcut(event), Some(Event::Copy));
        let cut = |event: &Event| matches!(clipboard_shortcut(event), Some(Event::Cut));
        assert!(copy(&key(Key::C, true, CTRL)));
        assert!(copy(&key(Key::C, true, MAC_CMD)));
        assert!(copy(&key(Key::Insert, true, Modifiers::CTRL)));
        assert!(cut(&key(Key::X, true, CTRL)));
        assert!(cut(&key(Key::Delete, true, Modifiers::SHIFT)));

        assert!(
            clipboard_shortcut(&key(Key::C, false, CTRL)).is_none(),
            "release"
        );
        assert!(clipboard_shortcut(&key(Key::C, true, Modifiers::NONE)).is_none());
        assert!(clipboard_shortcut(&key(Key::C, true, CTRL | Modifiers::ALT)).is_none());
        assert!(clipboard_shortcut(&key(Key::Delete, true, Modifiers::NONE)).is_none());
        assert!(clipboard_shortcut(&key(Key::V, true, CTRL)).is_none());
    }

    struct CopyApp {
        text: Rc<RefCell<String>>,
        copy_button: Option<&'static str>,
    }
    impl App for CopyApp {
        fn frame(&mut self, frame: &mut Frame<'_>) {
            frame.text_field(&mut self.text.borrow_mut());
            if let Some(text) = self.copy_button.take() {
                frame.copy_text(text);
            }
        }
    }

    #[test]
    fn copy_and_cut_in_a_text_field_reach_the_host_clipboard() {
        let text = Rc::new(RefCell::new(String::from("copy me")));
        let options = WindowOptions::new("copy").size(260.0, 80.0);
        let app = CopyApp {
            text: Rc::clone(&text),
            copy_button: None,
        };
        let mut host = FrameHost::new(&options, Box::new(app), None);
        host.render(260, 80, 1.0);
        assert_eq!(host.take_copy_request(), None, "nothing copied yet");

        host.push_event(key(egui::Key::A, true, CTRL));
        host.render(260, 80, 1.0);
        host.push_event(key(egui::Key::C, true, CTRL));
        host.render(260, 80, 1.0);
        assert_eq!(host.take_copy_request().as_deref(), Some("copy me"));
        assert_eq!(host.take_copy_request(), None, "a request is taken once");
        assert_eq!(*text.borrow(), "copy me", "copy leaves the text");

        host.push_event(key(egui::Key::X, true, CTRL));
        host.render(260, 80, 1.0);
        assert_eq!(host.take_copy_request().as_deref(), Some("copy me"));
        assert_eq!(*text.borrow(), "", "cut removes the selection");
    }

    #[test]
    fn copy_text_reaches_the_host_clipboard() {
        let options = WindowOptions::new("copy").size(260.0, 80.0);
        let app = CopyApp {
            text: Rc::new(RefCell::new(String::new())),
            copy_button: Some("from a button"),
        };
        let mut host = FrameHost::new(&options, Box::new(app), None);
        host.render(260, 80, 1.0);
        assert_eq!(host.take_copy_request().as_deref(), Some("from a button"));
    }

    #[test]
    fn retained_label_updates_match_full_pixels_and_resize_invalidates() {
        struct Label(Rc<RefCell<String>>);
        impl App for Label {
            fn frame(&mut self, frame: &mut Frame<'_>) {
                frame.label(&self.0.borrow());
            }
        }
        let text = Rc::new(RefCell::new(String::from("Wide text")));
        let options = WindowOptions::new("damage").size(320., 120.);
        let mut host = FrameHost::new(&options, Box::new(Label(Rc::clone(&text))), None);
        for _ in 0..4 {
            host.render(480, 180, 1.5);
        }
        let (before, dirty) = host.render_damaged(480, 180, 1.5);
        assert_eq!(dirty, Some([0; 4]));
        let before = before.to_vec();
        *text.borrow_mut() = String::from("i");
        let (after, dirty) = host.render_damaged(480, 180, 1.5);
        let [x, y, r, b] = dirty.expect("only the changed text should need repaint");
        assert!(x < r && y < b);
        assert_ne!(after, before);
        let after = after.to_vec();
        host.history.invalidate();
        assert_eq!(host.render(480, 180, 1.5), after);
        let mut native = vec![0; after.len()];
        assert_eq!(host.render_bgra(480, 180, 1.5, &mut native, true), None);
        for (&bgr, rgb) in native
            .as_chunks::<4>()
            .0
            .iter()
            .zip(after.as_chunks::<4>().0)
        {
            assert_eq!(bgr, [rgb[2], rgb[1], rgb[0], rgb[3]]);
        }
        assert_eq!(
            host.render_bgra(480, 180, 1.5, &mut native, false),
            Some([0; 4])
        );
        // Simulate an exposure with a new mapping and then loss of SHM.
        let mut replacement = vec![0; native.len()];
        assert_eq!(
            host.render_bgra(480, 180, 1.5, &mut replacement, true),
            None
        );
        assert_eq!(native, replacement);
        let (fallback, damage) = host.render_damaged(480, 180, 1.5);
        assert_eq!(damage, None);
        assert_eq!(fallback, after);
        assert_eq!(host.render_damaged(481, 180, 1.5).1, None);
    }

    struct WakerApp(std::sync::mpsc::Sender<crate::gfx::Waker>);
    impl App for WakerApp {
        fn frame(&mut self, frame: &mut Frame<'_>) {
            let _ = self.0.send(frame.waker());
        }
    }

    #[test]
    fn a_waker_schedules_a_frame_from_another_thread_until_the_window_closes() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let (sender, receiver) = std::sync::mpsc::channel();
        let options = WindowOptions::new("waker").size(120.0, 60.0);
        let mut host = FrameHost::new(&options, Box::new(WakerApp(sender)), None);
        let woken = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&woken);
        host.set_wake_callback(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        host.render(120, 60, 1.0);
        let waker = receiver.recv().expect("the app took a waker");
        // Run the frames egui asks for itself until the window is idle:
        // a wake while a frame is already due is coalesced into it.
        for _ in 0..8 {
            if host.repaint_due() {
                host.render(120, 60, 1.0);
            }
        }
        assert!(!host.repaint_due(), "the window settled");
        let before = woken.load(Ordering::SeqCst);

        let remote = waker.clone();
        std::thread::spawn(move || remote.wake())
            .join()
            .expect("the worker woke the window");
        assert!(
            woken.load(Ordering::SeqCst) > before,
            "host loop interrupted"
        );
        assert!(host.repaint_due(), "a frame is due at once");

        drop(host);
        let after_close = woken.load(Ordering::SeqCst);
        waker.wake();
        assert_eq!(
            woken.load(Ordering::SeqCst),
            after_close,
            "a closed window is not woken"
        );
    }

    struct SecretApp(Rc<RefCell<String>>);
    impl App for SecretApp {
        fn frame(&mut self, frame: &mut Frame<'_>) {
            frame.secret_input_labelled("Password", &mut self.0.borrow_mut(), false);
        }
    }

    fn secret_host() -> (FrameHost, Rc<RefCell<String>>) {
        let value = Rc::new(RefCell::new(String::new()));
        let options = WindowOptions::new("paste").size(260.0, 80.0);
        let host = FrameHost::new(&options, Box::new(SecretApp(Rc::clone(&value))), None);
        (host, value)
    }

    #[test]
    fn command_v_requests_one_paste_and_plain_keys_do_not() {
        let (mut host, _) = secret_host();
        host.push_event(key(egui::Key::V, true, egui::Modifiers::NONE));
        host.push_event(egui::Event::Text("v".into()));
        assert!(!host.take_paste_request());

        host.push_event(key(egui::Key::V, true, CTRL));
        host.push_event(key(egui::Key::V, false, CTRL));
        assert!(host.take_paste_request());
        assert!(!host.take_paste_request(), "a request is taken once");
    }

    #[test]
    fn pasted_clipboard_text_reaches_the_secret_field() {
        let (mut host, value) = secret_host();
        host.render(260, 80, 1.0);
        host.push_event(key(egui::Key::V, true, CTRL));
        assert!(host.take_paste_request());
        host.paste(Zeroizing::new("hunter2-from-clipboard".to_owned()));
        host.render(260, 80, 1.0);
        assert_eq!(*value.borrow(), "hunter2-from-clipboard");

        host.paste(Zeroizing::new(String::new()));
        host.render(260, 80, 1.0);
        assert_eq!(
            *value.borrow(),
            "hunter2-from-clipboard",
            "empty paste is a no-op"
        );
    }

    #[test]
    fn unfocused_host_reports_secret_field_unfocused_until_os_focus_arrives() {
        struct FocusProbe(Rc<RefCell<Option<bool>>>, String);
        impl App for FocusProbe {
            fn frame(&mut self, frame: &mut Frame<'_>) {
                let input = frame.secret_input_labelled("Password", &mut self.1, false);
                *self.0.borrow_mut() = Some(input.focused);
            }
        }

        let observed = Rc::new(RefCell::new(None));
        let options = WindowOptions::new("focus").size(260.0, 80.0);
        let mut host = FrameHost::new(
            &options,
            Box::new(FocusProbe(Rc::clone(&observed), String::new())),
            None,
        );
        assert!(!host.is_focused());
        host.render(260, 80, 1.0);
        assert_eq!(
            *observed.borrow(),
            Some(false),
            "unfocused host must not draw active focus ring or blinking caret"
        );

        host.set_focused(true);
        assert!(host.is_focused());
        host.render(260, 80, 1.0);
        assert_eq!(*observed.borrow(), Some(true));

        host.set_focused(false);
        assert!(!host.is_focused());
        host.render(260, 80, 1.0);
        assert_eq!(*observed.borrow(), Some(false));
    }
}
