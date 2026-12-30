//! Private egui backend for [`crate::gfx`]. Every egui and winit name stays
//! inside this module tree.

pub(crate) mod damage;
pub(crate) mod harness;
pub(crate) mod input;
mod layout;
mod retained;
pub(crate) use retained::invalidate_retained;
mod markdown;
mod markdown_view;
pub(crate) mod offscreen;
pub(crate) mod rasterizer;
pub(crate) mod runner;
mod secret;
mod widgets;
pub(crate) mod window_dock;

pub(crate) use harness::HarnessImp;
pub(crate) use offscreen::snapshot;
pub(crate) use widgets::system_theme;

use std::ops::RangeInclusive;

use crate::gfx::{
    App, BackendKind, Capabilities, Color, DockLength, Event, GfxError, GfxErrorKind, Monitor,
    MonitorInfo, PanelOptions, Placement, PointerButton, Support, Theme, ThemeMode, WindowOptions,
};

pub(crate) fn capabilities() -> Capabilities {
    Capabilities {
        backend: BackendKind::Egui,
        // Each depends on the compositor / window manager; winit forwards
        // the request and a host may ignore it (see docs/gfx-backend.md).
        transparent: Support::BestEffort,
        click_through: Support::BestEffort,
        always_on_top: Support::BestEffort,
        undecorated: Support::Supported,
        absolute_placement: Support::BestEffort,
        // eframe creates the window before monitors can be enumerated.
        monitor_placement: Support::Unsupported,
        // Per host: a layer-shell surface on Linux Wayland (probed once per
        // process), an AppBar on Windows, a status-level window on macOS
        // (best effort: nothing is reserved); see docs/gfx-backend.md, "Docks".
        dock: crate::native_gfx_dock::support(),
        // Panels are extra layer surfaces of a running layer-shell dock;
        // a window dock (Windows, macOS) has none.
        panels: crate::native_gfx_dock::panel_support(),
        // A dock's output is chosen when its layer surface is created.
        dock_monitor: crate::native_gfx_dock::support(),
        // A running dock is re-created on the new output.
        dock_relocation: crate::native_gfx_dock::support(),
    }
}

pub(crate) fn run(options: WindowOptions, app: Box<dyn App>) -> Result<(), GfxError> {
    if let Placement::Dock { edge, thickness } = options.placement {
        // winit creates every Wayland window as an xdg_toplevel, a role a
        // surface can never trade for the layer-shell role a dock needs, so
        // a dock is a separate surface path that does not go through eframe.
        return crate::native_gfx_dock::run(&options, edge, thickness, app);
    }
    let native = native_options(&options);
    run_eframe_with(&options, native, app, None)
}

/// Drive `app` in a native winit + egui-wgpu window; `dock` turns the window
/// into a dock through its host once the window exists.
pub(crate) fn run_eframe_with(
    options: &WindowOptions,
    native: runner::NativeWindowSpec,
    app: Box<dyn App>,
    dock: Option<window_dock::WindowDock>,
) -> Result<(), GfxError> {
    runner::run_window(options, native, app, dock)
}

pub(crate) fn native_options(options: &WindowOptions) -> runner::NativeWindowSpec {
    let mut position = None;
    let mut centered = false;
    match options.placement {
        Placement::At { x, y } => position = Some((x, y)),
        Placement::Centered => centered = true,
        // Rejected by `WindowOptions::validate` before reaching here.
        Placement::Default | Placement::Monitor { .. } | Placement::Dock { .. } => {}
    }
    runner::NativeWindowSpec {
        title: options.title.clone(),
        size: options.size,
        position,
        centered,
        resizable: options.resizable,
        decorations: options.decorations,
        transparent: options.transparent,
        click_through: options.click_through,
        always_on_top: options.always_on_top,
        active: true,
    }
}

pub(crate) fn color32(color: Color) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(color.r, color.g, color.b, color.a)
}

pub(crate) fn apply_theme(ctx: &egui::Context, theme: Theme) {
    invalidate_retained(ctx);
    let mode = match theme.mode {
        ThemeMode::FollowSystem => match ctx.system_theme() {
            Some(egui::Theme::Light) => ThemeMode::Light,
            _ => ThemeMode::Dark,
        },
        mode => mode,
    };
    // Keep the native window subscribed to system changes. A concrete theme
    // here would pin its appearance and suppress notifications on some hosts.
    ctx.set_theme(match theme.mode {
        ThemeMode::FollowSystem => egui::ThemePreference::System,
        ThemeMode::Light => egui::ThemePreference::Light,
        ThemeMode::Dark => egui::ThemePreference::Dark,
    });
    ctx.data_mut(|data| data.insert_temp(egui::Id::new("kernal-theme"), theme));
    let mut visuals = match mode {
        ThemeMode::Light => egui::Visuals::light(),
        ThemeMode::Dark | ThemeMode::FollowSystem => egui::Visuals::dark(),
    };
    let accent = color32(theme.accent);
    visuals.selection.bg_fill = theme.selection.map_or(accent, color32);
    visuals.widgets.active.bg_fill = accent;
    visuals.hyperlink_color = accent;
    if let Some(background) = theme.background {
        visuals.panel_fill = color32(background);
        visuals.window_fill = color32(background);
    }
    if let Some(foreground) = theme.foreground {
        visuals.override_text_color = Some(color32(foreground));
    }
    let radius = egui::CornerRadius::same(corner(theme.corner_radius));
    for widget in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.corner_radius = radius;
    }
    ctx.set_visuals(visuals);
    ctx.global_style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(theme.spacing, theme.spacing);
        for (text_style, font) in &mut style.text_styles {
            font.size = match text_style {
                egui::TextStyle::Heading => theme.text_size * 1.5,
                egui::TextStyle::Small => theme.text_size * 0.75,
                _ => theme.text_size,
            };
        }
    });
}

/// The scroll area behind `scroll_with` and `scroll_rows`.
fn steered_scroll_area(ui: &egui::Ui, options: crate::gfx::ScrollOptions<'_>) -> egui::ScrollArea {
    // `ScrollOptions::fill`: whatever height this layout has left.
    let height = if options.height.is_finite() {
        options.height.max(0.0)
    } else {
        ui.available_height().max(0.0)
    };
    egui::ScrollArea::vertical()
        .id_salt(options.id)
        .max_height(height)
        .min_scrolled_height(height)
        .auto_shrink([false, false])
        .stick_to_bottom(options.stick_to_bottom)
        // Dragging selects text; it must not also scroll the content.
        .scroll_source(egui::scroll_area::ScrollSource {
            drag: false,
            ..egui::scroll_area::ScrollSource::ALL
        })
}

fn scroll_metrics<R>(output: &egui::scroll_area::ScrollAreaOutput<R>) -> crate::gfx::ScrollMetrics {
    crate::gfx::ScrollMetrics {
        offset: output.state.offset.y,
        content_height: output.content_size.y,
        viewport_height: output.inner_rect.height(),
    }
}

/// Vertical gap between list rows: half the theme spacing.
fn list_spacing(spacing: f32) -> f32 {
    (spacing / 2.0).max(0.0)
}

/// Clamp a token radius into egui's `u8` corner radius.
fn corner(radius: f32) -> u8 {
    if radius.is_nan() || radius <= 0.0 {
        0
    } else if radius >= f32::from(u8::MAX) {
        u8::MAX
    } else {
        // In range and non-negative after the checks above.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "range checked"
        )]
        let value = radius.round() as u8;
        value
    }
}

/// The colour a surface is cleared to, premultiplied, in the components
/// egui paints with. Opaque windows clear to the panel fill (alpha is
/// ignored by an opaque swapchain). Transparent ones clear to the theme's
/// background including its alpha, or fully clear without one; the central
/// panel draws no fill of its own then (see `draw`), so the alpha is not
/// applied twice.
pub(crate) fn clear_color(ctx: &egui::Context, theme: Theme, transparent: bool) -> [f32; 4] {
    if !transparent {
        return ctx
            .global_style()
            .visuals
            .panel_fill
            .to_normalized_gamma_f32();
    }
    theme.background.map_or([0.0; 4], |background| {
        color32(background).to_normalized_gamma_f32()
    })
}

/// Lay out one frame of `body` (an app's `frame` or `panel`) in a central panel.
pub(crate) fn draw(
    ui: &mut egui::Ui,
    transparent: bool,
    shared: &mut Shared,
    body: &mut dyn FnMut(&mut crate::gfx::Frame<'_>),
) {
    widgets::refresh_system_theme(ui);
    shared.current_theme = ui
        .ctx()
        .data(|data| data.get_temp::<Theme>(egui::Id::new("kernal-theme")));
    let margin = shared.current_theme.and_then(|theme| theme.window_margin);
    let panel = egui::CentralPanel::default();
    let panel = match (transparent, margin) {
        (true, None) => panel.frame(egui::Frame::NONE),
        (true, Some(margin)) => panel.frame(egui::Frame::NONE.inner_margin(margin.max(0.0))),
        (false, None) => panel,
        (false, Some(margin)) => {
            panel.frame(egui::Frame::central_panel(ui.style()).inner_margin(margin.max(0.0)))
        }
    };
    panel.show_inside(ui, |ui| {
        let mut frame = crate::gfx::Frame {
            imp: FrameImp { ui, shared },
        };
        body(&mut frame);
    });
}

/// What one frame of app code asked of the backend.
pub(crate) struct Shared {
    pub(crate) events: Vec<Event>,
    current_theme: Option<Theme>,
    recording: Option<Vec<retained::Target>>,
    pub(crate) theme: Option<Theme>,
    pub(crate) close: bool,
    pub(crate) screenshot: bool,
    pub(crate) request_focus: bool,
    pub(crate) request_attention: bool,
    /// Whether this surface may open a panel (a layer-shell dock's frame).
    pub(crate) panels: bool,
    /// Whether this surface is a dock (may change its length or monitor).
    pub(crate) dock: bool,
    /// The panel asked for this frame, if any.
    pub(crate) panel: Option<PanelOptions>,
    /// A new dock length asked for this frame, if any.
    pub(crate) dock_length: Option<DockLength>,
    /// The outputs a dock can move to (empty off a dock's own frame).
    pub(crate) monitors: Vec<MonitorInfo>,
    /// A move asked for this frame, if any.
    pub(crate) monitor: Option<Monitor>,
}

impl Shared {
    pub(crate) fn new(events: Vec<Event>) -> Self {
        Self {
            events,
            current_theme: None,
            recording: None,
            theme: None,
            close: false,
            screenshot: false,
            request_focus: false,
            request_attention: false,
            panels: false,
            dock: false,
            panel: None,
            dock_length: None,
            monitors: Vec::new(),
            monitor: None,
        }
    }
}

/// A captured frame as a neutral event: straight-alpha sRGB bytes.
pub(crate) fn screenshot_event(image: &egui::ColorImage) -> Event {
    let [width, height] = image.size;
    let rgba: Vec<u8> = image
        .pixels
        .iter()
        .flat_map(egui::Color32::to_srgba_unmultiplied)
        .collect();
    Event::Screenshot {
        width: u32::try_from(width).unwrap_or(u32::MAX),
        height: u32::try_from(height).unwrap_or(u32::MAX),
        rgba: rgba.into(),
    }
}

pub(crate) struct FrameImp<'a> {
    ui: &'a mut egui::Ui,
    shared: &'a mut Shared,
}

impl FrameImp<'_> {
    pub(crate) fn events(&self) -> &[Event] {
        &self.shared.events
    }

    pub(crate) fn label(&mut self, text: &str) {
        self.ui.label(text);
    }

    pub(crate) fn heading(&mut self, text: &str) {
        self.ui.heading(text);
    }

    pub(crate) fn button(&mut self, text: &str) -> bool {
        self.ui.button(text).clicked()
    }

    pub(crate) fn button_click(&mut self, text: &str) -> Option<PointerButton> {
        let response = self.ui.button(text);
        if response.clicked() {
            Some(PointerButton::Primary)
        } else if response.secondary_clicked() {
            Some(PointerButton::Secondary)
        } else if response.middle_clicked() {
            Some(PointerButton::Middle)
        } else {
            None
        }
    }

    pub(crate) fn toggle(&mut self, value: &mut bool, text: &str) -> bool {
        self.ui.checkbox(value, text).changed()
    }

    pub(crate) fn text_field(&mut self, value: &mut String) -> bool {
        let response = self.ui.text_edit_singleline(value);
        if layout::wants_focus(self.ui) {
            response.request_focus();
        }
        if self.ui.is_enabled() {
            widgets::paste_menu(&response);
        }
        response.changed()
    }

    pub(crate) fn clear_keyboard_focus(&mut self) {
        self.ui.ctx().memory_mut(|memory| {
            if let Some(id) = memory.focused() {
                memory.surrender_focus(id);
            }
        });
    }

    pub(crate) fn secret_field(&mut self, value: &mut String, multiline: bool) -> bool {
        self.secret_input(value, multiline).changed
    }

    pub(crate) fn secret_input(
        &mut self,
        value: &mut String,
        multiline: bool,
    ) -> crate::gfx::SecretInput {
        secret::field(self.ui, &mut self.shared.events, value, multiline, None)
    }

    pub(crate) fn secret_input_labelled(
        &mut self,
        label: &str,
        value: &mut String,
        multiline: bool,
    ) -> crate::gfx::SecretInput {
        secret::field(
            self.ui,
            &mut self.shared.events,
            value,
            multiline,
            Some(label),
        )
    }

    pub(crate) fn request_focus(&mut self) {
        self.shared.request_focus = true;
    }

    pub(crate) fn request_attention(&mut self) {
        self.shared.request_attention = true;
    }

    pub(crate) fn text_area(&mut self, value: &mut String, rows: usize) -> bool {
        let edit = egui::TextEdit::multiline(value)
            .code_editor()
            .desired_rows(rows.max(1))
            .desired_width(f32::INFINITY);
        let response = self.ui.add(edit);
        if layout::wants_focus(self.ui) {
            response.request_focus();
        }
        response.changed()
    }

    /// Returns `(changed, submitted)`.
    pub(crate) fn text_area_with(
        &mut self,
        value: &mut String,
        options: &crate::gfx::TextAreaOptions<'_>,
    ) -> (bool, bool) {
        let style = if options.monospace {
            egui::TextStyle::Monospace
        } else {
            egui::TextStyle::Body
        };
        let mut edit = egui::TextEdit::multiline(value)
            .font(style.clone())
            .lock_focus(options.monospace)
            .hint_text(options.placeholder.to_owned())
            .desired_rows(options.min_rows)
            .desired_width(options.desired_width.unwrap_or(f32::INFINITY));
        if options.frameless {
            edit = edit.frame(egui::Frame::NONE);
        }
        if options.submit_on_enter {
            let newline = egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Enter);
            edit = edit.return_key(Some(newline));
        }
        let response = match options.max_rows {
            // The field grows with its text; past the cap it scrolls inside
            // a region of that height, which follows the caret.
            Some(max_rows) => {
                #[allow(clippy::cast_precision_loss, reason = "a row count")]
                let height = self.ui.text_style_height(&style) * max_rows as f32
                    + 2.0 * self.ui.spacing().button_padding.y;
                egui::ScrollArea::vertical()
                    .id_salt("kernal-text-area")
                    .max_height(height)
                    .show(self.ui, |ui| ui.add(edit))
                    .inner
            }
            None => self.ui.add(edit),
        };
        if layout::wants_focus(self.ui) {
            response.request_focus();
        }
        // Read from the key event: the hosts report modifiers per event and
        // leave egui's frame-wide modifier state unset.
        let plain_enter = |event: &egui::Event| {
            matches!(
                event,
                egui::Event::Key { key: egui::Key::Enter, pressed: true, modifiers, .. }
                    if !modifiers.shift
            )
        };
        let submitted = options.submit_on_enter
            && response.has_focus()
            && self.ui.input(|input| input.events.iter().any(plain_enter));
        (response.changed(), submitted)
    }

    pub(crate) fn slider(
        &mut self,
        value: &mut f64,
        range: RangeInclusive<f64>,
        text: &str,
    ) -> bool {
        self.ui
            .add(egui::Slider::new(value, range).text(text))
            .changed()
    }

    pub(crate) fn separator(&mut self) {
        self.ui.separator();
    }

    pub(crate) fn space(&mut self, amount: f32) {
        self.ui.add_space(amount);
    }

    pub(crate) fn horizontal(&mut self, body: &mut dyn FnMut(FrameImp<'_>)) {
        let shared = &mut *self.shared;
        self.ui.horizontal(|ui| body(FrameImp { ui, shared }));
    }

    pub(crate) fn horizontal_centered(
        &mut self,
        min_height: f32,
        body: &mut dyn FnMut(FrameImp<'_>),
    ) {
        let shared = &mut *self.shared;
        let width = self.ui.available_width();
        let h = min_height.max(0.0);
        self.ui.allocate_ui_with_layout(
            egui::vec2(width, h),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_min_height(h);
                body(FrameImp { ui, shared });
            },
        );
    }

    pub(crate) fn vertical(&mut self, body: &mut dyn FnMut(FrameImp<'_>)) {
        let shared = &mut *self.shared;
        self.ui.vertical(|ui| body(FrameImp { ui, shared }));
    }

    pub(crate) fn right_aligned(&mut self, body: &mut dyn FnMut(FrameImp<'_>)) {
        let shared = &mut *self.shared;
        self.ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                body(FrameImp { ui, shared });
            });
        });
    }

    pub(crate) fn scroll(&mut self, height: f32, body: &mut dyn FnMut(FrameImp<'_>)) {
        let shared = &mut *self.shared;
        egui::ScrollArea::vertical()
            .max_height(height.max(0.0))
            .min_scrolled_height(height.max(0.0))
            .auto_shrink([false, false])
            .show(self.ui, |ui| body(FrameImp { ui, shared }));
    }

    pub(crate) fn scroll_with(
        &mut self,
        options: crate::gfx::ScrollOptions<'_>,
        body: &mut dyn FnMut(FrameImp<'_>),
    ) -> crate::gfx::ScrollMetrics {
        let shared = &mut *self.shared;
        let output = steered_scroll_area(self.ui, options).show(self.ui, |ui| {
            body(FrameImp { ui, shared });
            if options.scroll_to_bottom {
                ui.scroll_to_cursor_animation(
                    Some(egui::Align::BOTTOM),
                    egui::style::ScrollAnimation::none(),
                );
            }
        });
        scroll_metrics(&output)
    }

    pub(crate) fn list(&mut self, body: &mut dyn FnMut(FrameImp<'_>)) {
        let shared = &mut *self.shared;
        self.ui.vertical(|ui| {
            let spacing = ui.spacing().item_spacing.y;
            ui.spacing_mut().item_spacing.y = list_spacing(spacing);
            body(FrameImp { ui, shared });
        });
    }

    pub(crate) fn selectable_row(&mut self, text: &str, selected: bool) -> bool {
        let width = self.ui.available_width();
        let row = egui::Button::selectable(selected, text)
            .min_size(egui::vec2(width, 0.0))
            .frame_when_inactive(selected);
        let response = self.ui.add(row);
        // Scroll into view only on the transition to selected, so a wheel
        // scroll away from a still-selected row is not undone next frame.
        let was_selected = self.ui.ctx().data_mut(|data| {
            let was = data.get_temp::<bool>(response.id).unwrap_or(false);
            data.insert_temp(response.id, selected);
            was
        });
        if selected && !was_selected {
            response.scroll_to_me(None);
        }
        response.clicked()
    }

    pub(crate) fn set_theme(&mut self, theme: Theme) {
        self.shared.theme = Some(theme);
    }

    pub(crate) fn close(&mut self) {
        self.shared.close = true;
    }

    pub(crate) fn request_repaint(&mut self) {
        self.ui.ctx().request_repaint();
    }

    pub(crate) fn markdown(
        &mut self,
        text: &str,
        options: crate::gfx::MarkdownOptions,
    ) -> Option<String> {
        markdown_view::show(self.ui, text, options.streaming)
    }

    pub(crate) fn copy_text(&mut self, text: &str) {
        self.ui.ctx().copy_text(text.to_owned());
    }

    pub(crate) fn waker(&self) -> crate::gfx::Waker {
        // `Context` is a shared handle: `request_repaint` runs the host's
        // wake callback on the calling thread, which interrupts its loop.
        let ctx = self.ui.ctx().clone();
        crate::gfx::Waker::new(move || ctx.request_repaint())
    }

    pub(crate) fn request_screenshot(&mut self) {
        self.shared.screenshot = true;
    }

    pub(crate) fn request_repaint_after(&mut self, after: std::time::Duration) {
        self.ui.ctx().request_repaint_after(after);
    }

    /// The body font family at `size`, as `label` draws it.
    fn font(&self, size: f32) -> egui::FontId {
        let family = self
            .ui
            .style()
            .text_styles
            .get(&egui::TextStyle::Body)
            .map_or(egui::FontFamily::Proportional, |font| font.family.clone());
        egui::FontId::new(size.max(0.0), family)
    }

    pub(crate) fn text_width(&self, text: &str, size: f32) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let font = self.font(size);
        let galley = self.ui.fonts_mut(|fonts| {
            fonts.layout_no_wrap(text.to_owned(), font, egui::Color32::PLACEHOLDER)
        });
        galley.size().x
    }

    pub(crate) fn line_height(&self, size: f32) -> f32 {
        let font = self.font(size);
        self.ui.fonts_mut(|fonts| fonts.row_height(&font))
    }

    /// Pixel density used to shape text in this frame.
    pub(crate) fn pixels_per_point(&self) -> f32 {
        self.ui.ctx().pixels_per_point()
    }

    pub(crate) fn available_width(&self) -> f32 {
        self.ui.available_width()
    }

    pub(crate) fn available_height(&self) -> f32 {
        self.ui.available_height()
    }

    pub(crate) fn show_panel(&mut self, panel: PanelOptions) -> Result<(), GfxError> {
        if !self.shared.panels {
            return Err(GfxError::new(
                GfxErrorKind::Unsupported,
                "show_panel needs an app run with Placement::Dock on a host whose docks have panels (Capabilities::panels)",
            ));
        }
        self.shared.panel = Some(panel);
        Ok(())
    }

    pub(crate) fn set_dock_length(&mut self, length: DockLength) -> Result<(), GfxError> {
        if !self.shared.dock {
            return Err(GfxError::new(
                GfxErrorKind::Unsupported,
                "set_dock_length needs an app run with Placement::Dock on a host that supports docks",
            ));
        }
        self.shared.dock_length = Some(length);
        Ok(())
    }

    pub(crate) fn monitors(&self) -> &[MonitorInfo] {
        &self.shared.monitors
    }

    pub(crate) fn set_monitor(&mut self, monitor: Monitor) -> Result<(), GfxError> {
        if !self.shared.dock {
            return Err(GfxError::new(
                GfxErrorKind::Unsupported,
                "set_monitor needs an app run with Placement::Dock on a host that supports docks",
            ));
        }
        if let Monitor::Named(name) = &monitor {
            if !self.shared.monitors.iter().any(|info| &info.name == name) {
                let present: Vec<&str> = self
                    .shared
                    .monitors
                    .iter()
                    .map(|info| info.name.as_str())
                    .collect();
                return Err(GfxError::new(
                    GfxErrorKind::UnknownMonitor,
                    format!("set_monitor: {name:?} is not connected (monitors: {present:?})"),
                ));
            }
        }
        self.shared.monitor = Some(monitor);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transparent_surface_clears_to_the_theme_background_alpha() {
        let ctx = egui::Context::default();
        let theme = Theme::default().with_background(Color::rgba(200, 100, 0, 179));
        apply_theme(&ctx, theme);
        let [r, g, b, a] = clear_color(&ctx, theme, true);
        // Premultiplied: each channel scaled by alpha 179/255.
        let alpha = 179.0 / 255.0;
        assert!((a - alpha).abs() < 1e-3, "{a}");
        assert!((r - 200.0 / 255.0 * alpha).abs() < 2e-3, "{r}");
        assert!((g - 100.0 / 255.0 * alpha).abs() < 2e-3, "{g}");
        assert!(b.abs() < 1e-3);
        assert_eq!(
            clear_color(&ctx, Theme::default(), true),
            [0.0; 4],
            "no background: clear"
        );
        let [.., opaque] = clear_color(&ctx, theme, false);
        assert!(
            opaque < 1.0,
            "opaque swapchains ignore it, but it is the panel fill"
        );
    }

    /// Run one headless frame (no window, no GPU) over `events`.
    pub(super) fn frame(
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        mut body: impl FnMut(&mut crate::gfx::Frame<'_>),
    ) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            events,
            ..egui::RawInput::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let mut events = Vec::new();
            ctx.input(|input| input::translate(&input.events, &mut events));
            let mut shared = Shared::new(events);
            let mut frame = crate::gfx::Frame {
                imp: FrameImp {
                    ui,
                    shared: &mut shared,
                },
            };
            body(&mut frame);
        });
        // Headless: there is no renderer to upload font textures to.
        output.textures_delta.clear();
    }

    pub(super) fn click(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn screenshot_is_straight_alpha_rgba() {
        let image = egui::ColorImage::new(
            [2, 1],
            vec![
                egui::Color32::from_rgba_unmultiplied(255, 0, 0, 255),
                egui::Color32::from_rgba_unmultiplied(0, 0, 255, 128),
            ],
        );
        let Event::Screenshot {
            width,
            height,
            rgba,
        } = screenshot_event(&image)
        else {
            panic!("not a screenshot event");
        };
        assert_eq!((width, height), (2, 1));
        assert_eq!(rgba.len(), 8);
        assert_eq!(&rgba[..4], &[255, 0, 0, 255]);
        assert_eq!(rgba[7], 128);
        assert!(rgba[6] > 240, "blue un-premultiplied: {rgba:?}");
    }

    #[test]
    fn show_panel_is_unsupported_off_a_dock_and_recorded_on_one() {
        let ctx = egui::Context::default();
        let panel = crate::gfx::PanelOptions::new(200.0, 100.0).offset(10.0);
        let mut kind = None;
        frame(&ctx, Vec::new(), |frame| {
            kind = frame.show_panel(&panel).err().map(|err| err.kind());
        });
        assert_eq!(kind, Some(GfxErrorKind::Unsupported));

        let mut asked = None;
        let input = egui::RawInput::default();
        let mut output = ctx.run_ui(input, |ui| {
            let mut shared = Shared::new(Vec::new());
            shared.panels = true;
            shared.dock = true;
            let mut frame = crate::gfx::Frame {
                imp: FrameImp {
                    ui,
                    shared: &mut shared,
                },
            };
            assert!(frame.show_panel(&panel).is_ok());
            let bad = crate::gfx::PanelOptions::new(0.0, 1.0);
            assert_eq!(
                frame.show_panel(&bad).err().map(|err| err.kind()),
                Some(GfxErrorKind::InvalidOptions)
            );
            asked = shared.panel;
        });
        output.textures_delta.clear();
        assert_eq!(asked, Some(panel));
    }

    #[test]
    fn set_dock_length_is_unsupported_off_a_dock_and_recorded_on_one() {
        use crate::gfx::DockLength;
        let ctx = egui::Context::default();
        let mut kind = None;
        frame(&ctx, Vec::new(), |frame| {
            kind = frame
                .set_dock_length(DockLength::Fixed(900.0))
                .err()
                .map(|err| err.kind());
        });
        assert_eq!(kind, Some(GfxErrorKind::Unsupported));

        let mut asked = None;
        ctx.input(|input| {
            assert!(input.events.iter().chain(&input.raw.events).all(|e| {
                !matches!(e, egui::Event::Text(t) | egui::Event::Paste(t) if !t.is_empty())
            }));
        });
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut shared = Shared::new(Vec::new());
            shared.panels = true;
            shared.dock = true;
            let mut frame = crate::gfx::Frame {
                imp: FrameImp {
                    ui,
                    shared: &mut shared,
                },
            };
            assert!(frame.set_dock_length(DockLength::Fixed(900.0)).is_ok());
            assert_eq!(
                frame
                    .set_dock_length(DockLength::Fixed(0.0))
                    .err()
                    .map(|err| err.kind()),
                Some(GfxErrorKind::InvalidOptions)
            );
            asked = shared.dock_length;
        });
        output.textures_delta.clear();
        assert_eq!(asked, Some(DockLength::Fixed(900.0)));
    }

    #[test]
    fn button_click_tells_primary_from_secondary() {
        let ctx = egui::Context::default();
        let at = egui::pos2(12.0, 8.0);
        let press = |button, pressed| egui::Event::PointerButton {
            pos: at,
            button,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let mut clicks = Vec::new();
        for button in [egui::PointerButton::Secondary, egui::PointerButton::Primary] {
            frame(&ctx, vec![egui::Event::PointerMoved(at)], |frame| {
                clicks.push(frame.button_click("Menu"));
            });
            frame(&ctx, vec![press(button, true)], |frame| {
                clicks.push(frame.button_click("Menu"));
            });
            frame(&ctx, vec![press(button, false)], |frame| {
                clicks.push(frame.button_click("Menu"));
            });
        }
        assert_eq!(
            clicks,
            [
                None,
                None,
                Some(PointerButton::Secondary),
                None,
                None,
                Some(PointerButton::Primary)
            ]
        );
    }

    #[test]
    fn list_spacing_is_half_the_theme_spacing() {
        assert!((list_spacing(8.0) - 4.0).abs() < f32::EPSILON);
        assert!(list_spacing(-2.0).abs() < f32::EPSILON);
    }

    #[test]
    fn scroll_clips_tall_content_to_the_region() {
        let ctx = egui::Context::default();
        let mut outer = egui::Rect::NOTHING;
        let mut inner_bottom = 0.0;
        for _ in 0..2 {
            frame(&ctx, Vec::new(), |f| {
                let top = f.imp.ui.cursor().top();
                f.scroll(100.0, |f| {
                    for i in 0..50 {
                        f.selectable_row(&format!("row {i}"), false);
                    }
                    inner_bottom = f.imp.ui.min_rect().bottom();
                });
                outer = egui::Rect::from_x_y_ranges(0.0..=1.0, top..=f.imp.ui.cursor().top());
            });
        }
        assert!(
            inner_bottom - outer.top() > 500.0,
            "content is taller than the region"
        );
        let used = outer.height();
        assert!(
            (100.0..120.0).contains(&used),
            "region takes ~100 px, took {used}"
        );
    }

    /// Draw `rows` rows in a 100 px sticky region and report the frame.
    fn sticky_frame(
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        rows: usize,
        jump: bool,
    ) -> crate::gfx::Scrolled<()> {
        let mut scrolled = None;
        frame(ctx, events, |f| {
            let options = crate::gfx::ScrollOptions::new("log", 100.0)
                .stick_to_bottom(true)
                .scroll_to_bottom(jump);
            scrolled = Some(f.scroll_with(&options, |f| {
                for i in 0..rows {
                    f.label(&format!("line {i}"));
                }
            }));
        });
        scrolled.expect("the frame ran")
    }

    #[test]
    fn sticky_scroll_follows_new_content_until_the_user_scrolls_up() {
        let ctx = egui::Context::default();
        for _ in 0..3 {
            sticky_frame(&ctx, Vec::new(), 40, false);
        }
        let settled = sticky_frame(&ctx, Vec::new(), 40, false);
        assert!(settled.at_bottom, "starts at the end: {settled:?}");
        assert!(settled.offset > 100.0, "{settled:?}");

        // Content grows: still at the (new) end.
        sticky_frame(&ctx, Vec::new(), 60, false);
        let grown = sticky_frame(&ctx, Vec::new(), 60, false);
        assert!(grown.at_bottom, "{grown:?}");
        assert!(grown.offset > settled.offset, "{grown:?} vs {settled:?}");
        assert!(grown.content_height > settled.content_height);

        // The user scrolls up; new content no longer drags the view down.
        let over = egui::pos2(50.0, 50.0);
        sticky_frame(&ctx, vec![egui::Event::PointerMoved(over)], 60, false);
        let wheel = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, 300.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        };
        sticky_frame(&ctx, vec![wheel], 60, false);
        let mut up = sticky_frame(&ctx, Vec::new(), 60, false);
        for _ in 0..30 {
            up = sticky_frame(&ctx, Vec::new(), 60, false);
        }
        assert!(!up.at_bottom, "scrolled away: {up:?}");
        let mut more = sticky_frame(&ctx, Vec::new(), 90, false);
        for _ in 0..3 {
            more = sticky_frame(&ctx, Vec::new(), 90, false);
        }
        assert!(!more.at_bottom, "{more:?}");
        assert!((more.offset - up.offset).abs() < 1.0, "{more:?} vs {up:?}");

        // An explicit jump returns to the end and resumes following.
        sticky_frame(&ctx, Vec::new(), 90, true);
        let jumped = sticky_frame(&ctx, Vec::new(), 90, false);
        assert!(jumped.at_bottom, "{jumped:?}");
        sticky_frame(&ctx, Vec::new(), 120, false);
        let following = sticky_frame(&ctx, Vec::new(), 120, false);
        assert!(following.at_bottom, "{following:?}");
    }

    #[test]
    fn scroll_position_follows_the_region_id_not_its_place_in_the_layout() {
        let ctx = egui::Context::default();
        let mut offsets = Vec::new();
        for banner in [false, false, false, true, true] {
            frame(&ctx, Vec::new(), |f| {
                if banner {
                    f.label("a banner appeared above the transcript");
                }
                let options = crate::gfx::ScrollOptions::new("log", 100.0).stick_to_bottom(true);
                let scrolled = f.scroll_with(&options, |f| {
                    for i in 0..40 {
                        f.label(&format!("line {i}"));
                    }
                });
                offsets.push(scrolled.offset);
            });
        }
        let last = offsets[offsets.len() - 1];
        assert!(last > 100.0, "kept its position: {offsets:?}");
    }

    #[test]
    fn selectable_row_reports_a_click() {
        let ctx = egui::Context::default();
        let rect = std::cell::Cell::new(egui::Rect::NOTHING);
        let mut clicked = Vec::new();
        let mut draw = |events| {
            frame(&ctx, events, |f| {
                let hit = f.list(|f| {
                    let first = f.selectable_row("first", true);
                    rect.set(f.imp.ui.min_rect());
                    let second = f.selectable_row("second", false);
                    (first, second)
                });
                clicked.push(hit);
            });
        };
        draw(Vec::new());
        let first = rect.get();
        let target = egui::pos2(first.center().x, first.top() + 4.0);
        draw(vec![egui::Event::PointerMoved(target)]);
        draw(vec![click(target, true)]);
        draw(vec![click(target, false)]);
        assert!(
            clicked.iter().any(|&(first, _)| first),
            "first row clicked: {clicked:?}"
        );
        assert!(
            clicked.iter().all(|&(_, second)| !second),
            "second row untouched: {clicked:?}"
        );
    }

    #[test]
    fn secret_field_reserves_without_abandoning_a_prefilled_buffer() {
        let ctx = egui::Context::default();
        let mut value = String::from("prefilled");
        frame(&ctx, Vec::new(), |f| {
            f.secret_field(&mut value, false);
        });
        assert!(value.capacity() >= 65_536);
        assert_eq!(value, "prefilled");
    }

    #[test]
    fn secret_field_masks_and_consumes_text_without_undo() {
        let ctx = egui::Context::default();
        let mut value = String::with_capacity(65536);
        frame(&ctx, Vec::new(), |f| {
            f.secret_field(&mut value, false);
        });
        frame(&ctx, vec![egui::Event::Text("pri".into())], |f| {
            assert!(f.secret_field(&mut value, false));
            assert!(f.events().iter().all(|e| !matches!(e, Event::Text(_))));
        });
        frame(&ctx, vec![egui::Event::Paste("vate".into())], |f| {
            assert!(f.secret_field(&mut value, false));
        });
        assert_eq!(value, "private");
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut shared = Shared::new(Vec::new());
            let mut f = crate::gfx::Frame {
                imp: FrameImp {
                    ui,
                    shared: &mut shared,
                },
            };
            f.secret_field(&mut value, false);
        });
        assert!(!format!("{:?}", output.shapes).contains("private"));
        output.textures_delta.clear();

        frame(
            &ctx,
            vec![egui::Event::Key {
                key: egui::Key::Z,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            }],
            |f| {
                f.secret_field(&mut value, false);
            },
        );
        assert_eq!(value, "private");
    }

    #[test]
    fn secret_field_filters_bounds_erases_and_recovers_focus() {
        let ctx = egui::Context::default();
        let mut value = String::with_capacity(65536);
        frame(&ctx, Vec::new(), |f| {
            f.secret_field(&mut value, false);
        });
        frame(&ctx, vec![egui::Event::Text("é\n\tX".into())], |f| {
            f.secret_field(&mut value, false);
        });
        assert_eq!(value, "éX");
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&ctx, vec![key(egui::Key::Backspace)], |f| {
            f.secret_field(&mut value, false);
        });
        assert_eq!(value, "é");
        frame(&ctx, vec![key(egui::Key::Enter)], |f| {
            f.secret_field(&mut value, true);
        });
        assert_eq!(value, "é\n");
        frame(&ctx, vec![egui::Event::Paste("x".repeat(65536))], |f| {
            f.secret_field(&mut value, true);
        });
        assert_eq!(value, "é\n");
        value.clear(); // Simulate a rejected submission; production callers zeroize.
        ctx.memory_mut(|m| m.request_focus(egui::Id::new("store")));
        frame(&ctx, Vec::new(), |f| {
            f.clear_keyboard_focus();
            f.secret_field(&mut value, false);
        });
        frame(&ctx, vec![egui::Event::Text("retry".into())], |f| {
            f.secret_field(&mut value, false);
        });
        assert_eq!(value, "retry");
    }

    #[test]
    fn text_field_takes_focus_when_nothing_has_it() {
        let ctx = egui::Context::default();
        let mut query = String::new();
        frame(&ctx, Vec::new(), |f| {
            f.text_field(&mut query);
        });
        frame(&ctx, vec![egui::Event::Text("fi".into())], |f| {
            f.text_field(&mut query);
        });
        assert_eq!(query, "fi");
    }

    #[test]
    fn text_area_takes_focus_and_enter_inserts_a_newline() {
        let ctx = egui::Context::default();
        let mut text = String::from("- [ ] a");
        frame(&ctx, Vec::new(), |f| {
            f.text_area(&mut text, 4);
        });
        let enter = egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let mut edited = false;
        frame(&ctx, vec![enter, egui::Event::Text("b".into())], |f| {
            edited = f.text_area(&mut text, 4);
        });
        assert!(edited);
        assert!(text.contains('\n') && text.contains('b'), "{text:?}");
    }

    /// Lay `body` out exactly as `run` does, in a central panel.
    fn panel_frame(
        ctx: &egui::Context,
        size: (f32, f32),
        mut body: impl FnMut(&mut crate::gfx::Frame<'_>),
    ) {
        struct Body<F>(F);
        impl<F: FnMut(&mut crate::gfx::Frame<'_>)> App for Body<F> {
            fn frame(&mut self, frame: &mut crate::gfx::Frame<'_>) {
                (self.0)(frame);
            }
        }
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(size.0, size.1),
            )),
            ..egui::RawInput::default()
        };
        let mut app = Body(&mut body);
        let mut output = ctx.run_ui(input, |ui| {
            draw(ui, false, &mut Shared::new(Vec::new()), &mut |frame| {
                app.frame(frame)
            });
        });
        output.textures_delta.clear();
    }

    #[test]
    fn gfx_text_width_measures_with_the_label_font() {
        let ctx = egui::Context::default();
        let mut widths = None;
        frame(&ctx, Vec::new(), |f| {
            let short = f.text_width("12:00", 14.0);
            let long = f.text_width("12:00:00 UTC", 14.0);
            let again = f.text_width("12:00:00 UTC", 14.0);
            let empty = f.text_width("", 14.0);
            let bigger = f.text_width("12:00:00 UTC", 28.0);
            let line = f.line_height(14.0);
            widths = Some((short, long, again, empty, bigger, line));
        });
        let Some((short, long, again, empty, bigger, line)) = widths else {
            panic!("frame body did not run");
        };
        assert!(short > 0.0, "{short}");
        assert!(long > short, "{long} <= {short}");
        assert!((long - again).abs() < f32::EPSILON, "{long} != {again}");
        assert!(empty.abs() < f32::EPSILON, "{empty}");
        assert!(bigger > long * 1.5, "{bigger} vs {long}");
        assert!(line > 10.0 && line < 30.0, "{line}");
    }

    #[test]
    fn gfx_text_width_matches_the_drawn_label() {
        let ctx = egui::Context::default();
        let size = ctx.global_style().text_styles[&egui::TextStyle::Body].size;
        let mut measured = 0.0;
        let mut drawn = 0.0;
        frame(&ctx, Vec::new(), |f| {
            measured = f.text_width("Mon 2 Nov 12:00", size);
            drawn = f.imp.ui.label("Mon 2 Nov 12:00").rect.width();
        });
        assert!((measured - drawn).abs() < 0.5, "{measured} vs {drawn}");
    }

    #[test]
    fn gfx_available_width_matches_the_window_size() {
        let options = WindowOptions::new("t").size(640.0, 36.0);
        let ctx = egui::Context::default();
        let mut available = (0.0, 0.0);
        panel_frame(&ctx, options.size, |f| {
            available = (f.available_width(), f.available_height());
        });
        let (width, height) = available;
        assert!(width > 0.0 && height > 0.0, "{available:?}");
        // The central panel's margin is all that separates them.
        assert!((options.size.0 - width).abs() <= 24.0, "{width}");
        assert!((options.size.1 - height).abs() <= 24.0, "{height}");
    }

    #[test]
    fn gfx_request_repaint_after_schedules_a_frame() {
        let ctx = egui::Context::default();
        let input = egui::RawInput::default();
        let mut output = ctx.run_ui(input, |ui| {
            let mut shared = Shared::new(Vec::new());
            let mut frame = crate::gfx::Frame {
                imp: FrameImp {
                    ui,
                    shared: &mut shared,
                },
            };
            frame.request_repaint_after(std::time::Duration::from_secs(1));
        });
        output.textures_delta.clear();
        let delay = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        assert!(delay <= std::time::Duration::from_secs(1), "{delay:?}");
    }
}
