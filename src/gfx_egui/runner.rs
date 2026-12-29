//! Neutral `egui` frame host driving platform-native `gfx-egui` windows.
//!
//! Replaces `eframe`, `egui-winit`, `egui-wgpu`, `wgpu`, and `winit` with a
//! thin neutral state machine paired with each platform's concrete native
//! window host (`src/platform_{linux,macos,win}/gfx_window.rs`).

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use raw_window_handle::RawWindowHandle;
use zeroize::Zeroizing;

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
    pending_paste: bool,
}

/// Most clipboard bytes a host reads for one paste. The secret field keeps at
/// most 65536 bytes; the slack lets a host drop an oversized clipboard
/// instead of reading it without bound.
pub(crate) const CLIPBOARD_TEXT_LIMIT: usize = 1 << 20;

/// Whether a frame asked for the clipboard through egui's
/// `ViewportCommand::RequestPaste` (a field's right-click Paste item, #773).
fn requests_paste(full: &egui::FullOutput) -> bool {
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
            focused: false,
            system_theme: None,
            repaint_at: Arc::new(Mutex::new(Some(Instant::now()))),
            closed: false,
            pending_focus: false,
            pending_attention: false,
            pending_paste: false,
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
        self.raw_events.push(event);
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
        if requests_paste(&full) {
            // A field's Paste menu item: answered like the shortcut.
            self.pending_paste = true;
            self.schedule_repaint(Duration::ZERO);
        }
        if requested_close {
            self.closed = true;
        }
        self.rasterize(w, h, full, requested_screenshot)
    }

    fn rasterize(
        &mut self,
        w: u32,
        h: u32,
        full: egui::FullOutput,
        requested_screenshot: bool,
    ) -> &[u8] {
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use zeroize::Zeroizing;

    use super::{is_paste_shortcut, requests_paste, FrameHost};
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
