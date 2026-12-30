//! Private adapters for utility-panel widgets.
use super::{apply_theme, color32, FrameImp};
use crate::gfx::{Column, ColumnAlign, Icon, TextRole, TextStyle, Theme, ThemeMode};
use std::sync::atomic::{AtomicU8, Ordering};

static SYSTEM_THEME: AtomicU8 = AtomicU8::new(0);

// Parallel frame-host tests also publish observations. Keep the public query
// test's save, observations, assertions and restore together.
#[cfg(test)]
static THEME_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Right-click menu for an editable field offering only **Paste** (#773).
/// A secondary click focuses the field; choosing Paste sends egui's
/// `ViewportCommand::RequestPaste`, which the frame host answers like the
/// keyboard shortcut, so the clipboard text arrives as `Event::Paste` in a
/// following frame. Never offers Copy or Cut: a secret field must not hand
/// its value back out.
pub(super) fn paste_menu(response: &egui::Response) {
    if response.secondary_clicked() {
        response.request_focus();
    }
    response.context_menu(|ui| {
        if ui.button("Paste").clicked() {
            response.request_focus();
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            ui.close();
        }
    });
}

pub(super) fn observe_system_theme(ctx: &egui::Context) {
    #[cfg(test)]
    let _guard = THEME_TEST_LOCK.lock().unwrap();
    publish_system_theme(ctx);
}

fn publish_system_theme(ctx: &egui::Context) {
    let value = match ctx.system_theme() {
        None => 0,
        Some(egui::Theme::Dark) => 1,
        Some(egui::Theme::Light) => 2,
    };
    SYSTEM_THEME.store(value, Ordering::Relaxed);
}

pub(crate) fn system_theme() -> Option<ThemeMode> {
    match SYSTEM_THEME.load(Ordering::Relaxed) {
        1 => Some(ThemeMode::Dark),
        2 => Some(ThemeMode::Light),
        _ => None,
    }
}

pub(super) fn refresh_system_theme(ui: &mut egui::Ui) {
    let theme = ui
        .ctx()
        .data(|data| data.get_temp::<Theme>(egui::Id::new("kernal-theme")));
    if let Some(theme) = theme {
        if theme.mode == ThemeMode::FollowSystem {
            apply_theme(ui.ctx(), theme);
            ui.set_style(ui.ctx().global_style());
        }
    }
}

impl FrameImp<'_> {
    fn widget_theme(&self) -> Theme {
        let mut theme = self
            .shared
            .current_theme
            .or_else(|| {
                self.ui
                    .ctx()
                    .data(|data| data.get_temp::<Theme>(egui::Id::new("kernal-theme")))
            })
            .unwrap_or_default();
        theme.mode = if self.ui.visuals().dark_mode {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        theme
    }

    pub(crate) fn enabled(&mut self, enabled: bool, body: &mut dyn FnMut(FrameImp<'_>)) {
        let shared = &mut *self.shared;
        self.ui
            .add_enabled_ui(enabled, |ui| body(FrameImp { ui, shared }));
    }

    pub(crate) fn styled_label(&mut self, text: &str, style: TextStyle) {
        self.text_label(text, None, style);
    }

    pub(crate) fn sized_label(&mut self, text: &str, size: f32, style: TextStyle) {
        self.text_label(text, Some(size.max(1.0)), style);
    }

    /// A styled label at `size` logical pixels, or at the theme's size.
    fn text_label(&mut self, text: &str, size: Option<f32>, style: TextStyle) {
        let color = style
            .color
            .unwrap_or_else(|| self.widget_theme().role_color(style.role));
        let mut rich = egui::RichText::new(text).color(color32(color));
        if style.display {
            let sz = size.unwrap_or_else(|| self.widget_theme().text_size);
            let display_family = egui::FontFamily::Name("display".into());
            let has_display = self
                .ui
                .ctx()
                .fonts(|fonts| fonts.families().contains(&display_family));
            let family = if has_display {
                display_family
            } else {
                egui::FontFamily::Proportional
            };
            rich = rich.font(egui::FontId::new(sz, family));
        } else if style.monospace {
            let sz = size.unwrap_or_else(|| self.widget_theme().text_size);
            rich = rich.font(egui::FontId::new(sz, egui::FontFamily::Monospace));
        } else if let Some(size) = size {
            rich = rich.size(size);
        } else if style.small {
            rich = rich.small();
        }
        let (pos, galley, response) = egui::Label::new(rich)
            .sense(egui::Sense::hover())
            .selectable(false)
            .layout_in_ui(self.ui);
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, self.ui.is_enabled(), text)
        });
        if self.ui.is_rect_visible(response.rect) {
            self.ui
                .painter()
                .galley(pos, galley.clone(), color32(color));
            if style.strong {
                // egui's `strong()` changes colour only. Embolden the glyphs
                // without replacing semantic colour or bundling a second font.
                self.ui
                    .painter()
                    .galley(pos + egui::vec2(0.45, 0.0), galley, color32(color));
            }
        }
    }

    pub(crate) fn status(&mut self, text: &str, role: TextRole) {
        let color = color32(self.widget_theme().role_color(role));
        self.ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
            ui.painter().circle_filled(rect.center(), 4.0, color);
            ui.add(
                egui::Label::new(egui::RichText::new(text).color(color))
                    .sense(egui::Sense::hover()),
            );
        });
    }

    pub(crate) fn progress(&mut self, fraction: f32, text: Option<&str>) {
        let fraction = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let bar = egui::ProgressBar::new(fraction);
        // A single foreground must contrast with both the filled and unfilled
        // track. Plain adjacent text avoids making that impossible for accents.
        self.ui.add(bar);
        if let Some(text) = text {
            self.ui.label(text);
        } else {
            self.ui.label(format!("{:.0}%", fraction * 100.0));
        }
    }

    pub(crate) fn with_tooltip(&mut self, text: &str, body: &mut dyn FnMut(FrameImp<'_>)) {
        let shared = &mut *self.shared;
        let response = self.ui.scope(|ui| body(FrameImp { ui, shared })).response;
        response.on_hover_text(text).on_disabled_hover_text(text);
    }

    pub(crate) fn grid(&mut self, id: &str, count: usize, body: &mut dyn FnMut(FrameImp<'_>)) {
        let shared = &mut *self.shared;
        egui::Grid::new(id)
            .num_columns(count)
            .min_col_width(0.0)
            .show(self.ui, |ui| body(FrameImp { ui, shared }));
    }

    pub(crate) fn grid_cell(&mut self, column: Column, body: &mut dyn FnMut(FrameImp<'_>)) {
        let shared = &mut *self.shared;
        let align = match column.align {
            ColumnAlign::Left => egui::Align::Min,
            ColumnAlign::Right => egui::Align::Max,
        };
        self.ui.allocate_ui_with_layout(
            egui::vec2(column.width, 0.0),
            egui::Layout::top_down(align),
            |ui| {
                ui.set_min_width(column.width);
                ui.set_max_width(column.width);
                body(FrameImp { ui, shared });
            },
        );
    }

    pub(crate) fn end_row(&mut self) {
        self.ui.end_row();
    }

    pub(crate) fn sparkline(&mut self, samples: &[f32], height: f32, role: TextRole) {
        if !height.is_finite() || height <= 0.0 {
            return;
        }
        let (rect, _) = self.ui.allocate_exact_size(
            egui::vec2(self.ui.available_width(), height),
            egui::Sense::hover(),
        );
        let stroke = egui::Stroke::new(1.5_f32, color32(self.widget_theme().role_color(role)));
        for segment in sparkline_segments(samples, rect.shrink((height / 2.0).min(1.0))) {
            self.ui.painter_at(rect).line_segment(segment, stroke);
        }
    }

    pub(crate) fn radio(&mut self, selected: bool, text: &str) -> bool {
        let accent = color32(self.widget_theme().accent);
        let dark = self.ui.visuals().dark_mode;
        let text_color = if self.ui.is_enabled() {
            color32(self.widget_theme().role_color(TextRole::Primary))
        } else {
            self.ui.visuals().weak_text_color()
        };
        let font = egui::TextStyle::Body.resolve(self.ui.style());
        let galley = self
            .ui
            .painter()
            .layout_no_wrap(text.to_owned(), font, text_color);
        let circle_d = 16.0_f32;
        let gap = 8.0_f32;
        let height = galley.size().y.max(circle_d) + 4.0;
        let width = (circle_d + gap + galley.size().x + 4.0).min(self.ui.available_width());
        let (rect, response) = self
            .ui
            .allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::RadioButton,
                self.ui.is_enabled(),
                selected,
                text,
            )
        });
        if self.ui.is_rect_visible(rect) {
            let painter = self.ui.painter();
            let center = egui::pos2(rect.left() + circle_d * 0.5, rect.center().y);
            let r = circle_d * 0.5 - 0.5;
            let ring_color = if !self.ui.is_enabled() {
                self.ui.visuals().weak_text_color()
            } else if selected {
                accent
            } else if response.hovered() {
                accent.gamma_multiply(0.85)
            } else if dark {
                egui::Color32::from_rgb(130, 136, 148)
            } else {
                egui::Color32::from_rgb(120, 126, 138)
            };
            let bg_fill = if selected && self.ui.is_enabled() {
                egui::Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 28)
            } else {
                self.ui.visuals().extreme_bg_color
            };
            painter.circle(
                center,
                r,
                bg_fill,
                egui::Stroke::new(if selected { 2.0_f32 } else { 1.5_f32 }, ring_color),
            );
            if selected {
                painter.circle_filled(center, r * 0.48, ring_color);
            }
            let text_pos = egui::pos2(
                rect.left() + circle_d + gap,
                rect.center().y - galley.size().y * 0.5,
            );
            painter.galley(text_pos, galley, text_color);
        }
        response.clicked()
    }

    pub(crate) fn primary_button(&mut self, text: &str) -> bool {
        let accent = color32(self.widget_theme().accent);
        let fg = if accent_is_light(accent) {
            egui::Color32::from_rgb(18, 18, 22)
        } else {
            egui::Color32::WHITE
        };
        let label = egui::RichText::new(text).color(fg).strong();
        let button = egui::Button::new(label)
            .fill(accent)
            .stroke(egui::Stroke::NONE)
            .corner_radius(egui::CornerRadius::same(6))
            .min_size(egui::vec2(88.0, 32.0));
        self.ui.add(button).clicked()
    }

    pub(crate) fn secondary_button(&mut self, text: &str) -> bool {
        let visuals = self.ui.visuals();
        let fill = if visuals.dark_mode {
            egui::Color32::from_rgb(48, 50, 56)
        } else {
            egui::Color32::from_rgb(236, 238, 242)
        };
        let stroke = visuals.widgets.inactive.bg_stroke;
        let button = egui::Button::new(text)
            .fill(fill)
            .stroke(stroke)
            .corner_radius(egui::CornerRadius::same(6))
            .min_size(egui::vec2(88.0, 32.0));
        self.ui.add(button).clicked()
    }

    pub(crate) fn card(&mut self, body: &mut dyn FnMut(FrameImp<'_>)) {
        let dark = self.ui.visuals().dark_mode;
        let fill = if dark {
            egui::Color32::from_rgb(35, 37, 42)
        } else {
            egui::Color32::from_rgb(241, 243, 247)
        };
        let border = if dark {
            egui::Color32::from_rgb(60, 64, 72)
        } else {
            egui::Color32::from_rgb(212, 216, 224)
        };
        let shared = &mut *self.shared;
        egui::Frame::NONE
            .fill(fill)
            .stroke(egui::Stroke::new(1.0_f32, border))
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(self.ui, |ui| {
                ui.set_min_width(ui.available_width());
                body(FrameImp { ui, shared });
            });
    }

    pub(crate) fn code_box(&mut self, text: &str) {
        let dark = self.ui.visuals().dark_mode;
        let fill = self.ui.visuals().extreme_bg_color;
        let border = if dark {
            egui::Color32::from_rgb(64, 68, 78)
        } else {
            egui::Color32::from_rgb(206, 212, 222)
        };
        let color = color32(self.widget_theme().role_color(TextRole::Primary));
        egui::Frame::NONE
            .fill(fill)
            .stroke(egui::Stroke::new(1.0_f32, border))
            .corner_radius(egui::CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(self.ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.add(
                    egui::Label::new(egui::RichText::new(text).monospace().color(color))
                        .wrap()
                        .selectable(false),
                );
            });
    }

    pub(crate) fn icon(&mut self, icon: Icon, size: f32, role: TextRole) {
        let color = self.widget_theme().role_color(role);
        self.icon_color(icon, size, color);
    }

    pub(crate) fn icon_color(&mut self, icon: Icon, size: f32, color: crate::gfx::Color) {
        let size = if size.is_finite() && size > 0.0 {
            size.clamp(10.0, 96.0)
        } else {
            18.0
        };
        let (rect, _) = self
            .ui
            .allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
        if self.ui.is_rect_visible(rect) {
            paint_icon(self.ui.painter(), rect, icon, color32(color));
        }
    }

    pub(crate) fn install_fonts(
        &mut self,
        body_ttf: Option<&'static [u8]>,
        display_ttf: Option<&'static [u8]>,
    ) {
        let ctx = self.ui.ctx();
        let id = egui::Id::new("kernal-custom-fonts-installed");
        if ctx.data(|d| d.get_temp::<bool>(id)).unwrap_or(false) {
            return;
        }
        let mut fonts = egui::FontDefinitions::default();
        if let Some(bytes) = body_ttf {
            fonts.font_data.insert(
                "kernal_body".to_owned(),
                std::sync::Arc::new(egui::FontData::from_static(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "kernal_body".to_owned());
        }
        if let Some(bytes) = display_ttf {
            fonts.font_data.insert(
                "kernal_display".to_owned(),
                std::sync::Arc::new(egui::FontData::from_static(bytes)),
            );
            let mut chain = vec!["kernal_display".to_owned()];
            if let Some(prop) = fonts.families.get(&egui::FontFamily::Proportional) {
                chain.extend(prop.iter().cloned());
            }
            fonts
                .families
                .insert(egui::FontFamily::Name("display".into()), chain);
        } else if let Some(prop) = fonts.families.get(&egui::FontFamily::Proportional).cloned() {
            fonts
                .families
                .insert(egui::FontFamily::Name("display".into()), prop);
        }
        ctx.set_fonts(fonts);
        ctx.data_mut(|d| d.insert_temp(id, true));
    }
}

fn accent_is_light(color: egui::Color32) -> bool {
    let luma = 0.2126 * f32::from(color.r())
        + 0.7152 * f32::from(color.g())
        + 0.7220 * f32::from(color.b());
    luma > 165.0
}

fn paint_icon(painter: &egui::Painter, rect: egui::Rect, icon: Icon, color: egui::Color32) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.5;
    // Legacy badge icons keep their tinted circle; Portal UI icons are crisp monochrome strokes.
    match icon {
        Icon::Lock | Icon::Shield | Icon::Key | Icon::Warning => {
            let badge_fill =
                egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 34);
            let badge_stroke = egui::Stroke::new(1.25_f32, color.gamma_multiply(0.45));
            painter.circle(c, r - 1.0, badge_fill, badge_stroke);
            let stroke = egui::Stroke::new((r * 0.14).max(1.5), color);
            match icon {
                Icon::Lock => paint_lock_glyph(painter, c, r, color, stroke),
                Icon::Shield => paint_shield_glyph(painter, c, r, color, stroke),
                Icon::Key => paint_key_glyph(painter, c, r, stroke),
                Icon::Warning => paint_warning_glyph(painter, c, r, color, stroke),
                _ => {}
            }
        }
        _ => paint_line_icon(painter, rect, c, r, icon, color),
    }
}

#[expect(clippy::too_many_lines, reason = "vector icon stroke dispatch table")]
fn paint_line_icon(
    painter: &egui::Painter,
    rect: egui::Rect,
    c: egui::Pos2,
    r: f32,
    icon: Icon,
    color: egui::Color32,
) {
    let sw = (r * 0.16).clamp(1.2, 2.0);
    let stroke = egui::Stroke::new(sw, color);
    let s = r * 0.76;
    match icon {
        Icon::BrandMark => {
            let box_r = egui::Rect::from_center_size(c, egui::vec2(r * 1.85, r * 1.95));
            painter.rect_filled(box_r, egui::CornerRadius::same(4), color);
            let w_stroke = egui::Stroke::new((r * 0.18).max(1.5), egui::Color32::WHITE);
            // Stylized Hermes wing/feather bars inside the blue square
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.55, c.y - s * 0.35),
                    egui::pos2(c.x + s * 0.55, c.y - s * 0.55),
                ],
                w_stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.45, c.y),
                    egui::pos2(c.x + s * 0.45, c.y - s * 0.18),
                ],
                w_stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.35, c.y + s * 0.42),
                    egui::pos2(c.x + s * 0.25, c.y + s * 0.22),
                ],
                w_stroke,
            );
        }
        Icon::AgentAvatar => {
            painter.circle_filled(c, r * 0.95, color);
            let inner = egui::Color32::from_rgba_unmultiplied(150, 175, 255, 190);
            painter.circle_filled(egui::pos2(c.x - r * 0.18, c.y - r * 0.14), r * 0.46, inner);
            let hi = egui::Color32::from_rgba_unmultiplied(240, 244, 255, 220);
            painter.line_segment(
                [
                    egui::pos2(c.x - r * 0.42, c.y + r * 0.25),
                    egui::pos2(c.x + r * 0.36, c.y - r * 0.32),
                ],
                egui::Stroke::new((r * 0.22).max(2.0), hi),
            );
        }
        Icon::Chat => {
            let b = egui::Rect::from_center_size(
                egui::pos2(c.x, c.y - s * 0.08),
                egui::vec2(s * 1.65, s * 1.25),
            );
            painter.rect_stroke(
                b,
                egui::CornerRadius::same(3),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.line_segment(
                [
                    egui::pos2(b.left() + s * 0.35, b.bottom()),
                    egui::pos2(b.left() + s * 0.1, b.bottom() + s * 0.38),
                ],
                stroke,
            );
        }
        Icon::Bot => {
            let head = egui::Rect::from_center_size(
                egui::pos2(c.x, c.y + s * 0.1),
                egui::vec2(s * 1.5, s * 1.15),
            );
            painter.rect_stroke(
                head,
                egui::CornerRadius::same(3),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x, head.top()),
                    egui::pos2(c.x, head.top() - s * 0.38),
                ],
                stroke,
            );
            painter.circle_filled(egui::pos2(c.x - s * 0.3, head.center().y), sw * 0.85, color);
            painter.circle_filled(egui::pos2(c.x + s * 0.3, head.center().y), sw * 0.85, color);
        }
        Icon::Link => {
            painter.circle_stroke(egui::pos2(c.x - s * 0.35, c.y - s * 0.22), s * 0.42, stroke);
            painter.circle_stroke(egui::pos2(c.x + s * 0.35, c.y + s * 0.22), s * 0.42, stroke);
        }
        Icon::Store => {
            let plug = egui::Rect::from_center_size(
                egui::pos2(c.x, c.y + s * 0.1),
                egui::vec2(s * 1.15, s * 0.85),
            );
            painter.rect_stroke(
                plug,
                egui::CornerRadius::same(3),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.3, plug.top()),
                    egui::pos2(c.x - s * 0.3, plug.top() - s * 0.42),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x + s * 0.3, plug.top()),
                    egui::pos2(c.x + s * 0.3, plug.top() - s * 0.42),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x, plug.bottom()),
                    egui::pos2(c.x, plug.bottom() + s * 0.38),
                ],
                stroke,
            );
        }
        Icon::Folder => {
            let doc = egui::Rect::from_center_size(c, egui::vec2(s * 1.3, s * 1.65));
            painter.rect_stroke(
                doc,
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.line_segment(
                [
                    egui::pos2(doc.left() + s * 0.3, c.y - s * 0.2),
                    egui::pos2(doc.right() - s * 0.3, c.y - s * 0.2),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(doc.left() + s * 0.3, c.y + s * 0.25),
                    egui::pos2(doc.right() - s * 0.3, c.y + s * 0.25),
                ],
                stroke,
            );
        }
        Icon::Clock => {
            painter.circle_stroke(c, s * 0.88, stroke);
            painter.line_segment([c, egui::pos2(c.x, c.y - s * 0.48)], stroke);
            painter.line_segment([c, egui::pos2(c.x + s * 0.38, c.y + s * 0.18)], stroke);
        }
        Icon::Bell => {
            painter.circle_stroke(egui::pos2(c.x, c.y - s * 0.08), s * 0.62, stroke);
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.78, c.y + s * 0.48),
                    egui::pos2(c.x + s * 0.78, c.y + s * 0.48),
                ],
                stroke,
            );
            painter.circle_filled(egui::pos2(c.x, c.y + s * 0.76), sw * 0.85, color);
        }
        Icon::Gear => {
            painter.circle_stroke(c, s * 0.38, stroke);
            painter.circle_stroke(c, s * 0.78, stroke);
        }
        Icon::Search => {
            let lens = egui::pos2(c.x - s * 0.16, c.y - s * 0.16);
            painter.circle_stroke(lens, s * 0.56, stroke);
            painter.line_segment(
                [
                    egui::pos2(lens.x + s * 0.42, lens.y + s * 0.42),
                    egui::pos2(c.x + s * 0.78, c.y + s * 0.78),
                ],
                stroke,
            );
        }
        Icon::Filter => {
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.75, c.y - s * 0.55),
                    egui::pos2(c.x + s * 0.75, c.y - s * 0.55),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.75, c.y - s * 0.55),
                    egui::pos2(c.x - s * 0.15, c.y + s * 0.1),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x + s * 0.75, c.y - s * 0.55),
                    egui::pos2(c.x + s * 0.15, c.y + s * 0.1),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x, c.y + s * 0.1),
                    egui::pos2(c.x, c.y + s * 0.72),
                ],
                stroke,
            );
        }
        Icon::Plus => {
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.72, c.y),
                    egui::pos2(c.x + s * 0.72, c.y),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x, c.y - s * 0.72),
                    egui::pos2(c.x, c.y + s * 0.72),
                ],
                stroke,
            );
        }
        Icon::Mic => {
            let cap = egui::Rect::from_center_size(
                egui::pos2(c.x, c.y - s * 0.2),
                egui::vec2(s * 0.65, s * 1.0),
            );
            painter.rect_stroke(
                cap,
                egui::CornerRadius::same(4),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x, c.y + s * 0.45),
                    egui::pos2(c.x, c.y + s * 0.8),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.4, c.y + s * 0.8),
                    egui::pos2(c.x + s * 0.4, c.y + s * 0.8),
                ],
                stroke,
            );
        }
        Icon::Waveform => {
            for (dx, hh) in [
                (-0.52, 0.28),
                (-0.26, 0.62),
                (0.0, 0.82),
                (0.26, 0.52),
                (0.52, 0.24),
            ] {
                painter.line_segment(
                    [
                        egui::pos2(c.x + s * dx, c.y - s * hh),
                        egui::pos2(c.x + s * dx, c.y + s * hh),
                    ],
                    stroke,
                );
            }
        }
        Icon::Send => {
            painter.line_segment(
                [
                    egui::pos2(c.x, c.y + s * 0.65),
                    egui::pos2(c.x, c.y - s * 0.65),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.52, c.y - s * 0.15),
                    egui::pos2(c.x, c.y - s * 0.68),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x + s * 0.52, c.y - s * 0.15),
                    egui::pos2(c.x, c.y - s * 0.68),
                ],
                stroke,
            );
        }
        Icon::ChevronRight => {
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.25, c.y - s * 0.52),
                    egui::pos2(c.x + s * 0.3, c.y),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x + s * 0.3, c.y),
                    egui::pos2(c.x - s * 0.25, c.y + s * 0.52),
                ],
                stroke,
            );
        }
        Icon::ChevronDown => {
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.52, c.y - s * 0.22),
                    egui::pos2(c.x, c.y + s * 0.3),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x, c.y + s * 0.3),
                    egui::pos2(c.x + s * 0.52, c.y - s * 0.22),
                ],
                stroke,
            );
        }
        Icon::PanelRight => {
            let b = egui::Rect::from_center_size(c, egui::vec2(s * 1.65, s * 1.35));
            painter.rect_stroke(
                b,
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.line_segment(
                [
                    egui::pos2(b.right() - s * 0.52, b.top()),
                    egui::pos2(b.right() - s * 0.52, b.bottom()),
                ],
                stroke,
            );
        }
        Icon::Home => {
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.72, c.y - s * 0.05),
                    egui::pos2(c.x, c.y - s * 0.72),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x, c.y - s * 0.72),
                    egui::pos2(c.x + s * 0.72, c.y - s * 0.05),
                ],
                stroke,
            );
            let b = egui::Rect::from_min_max(
                egui::pos2(c.x - s * 0.52, c.y - s * 0.1),
                egui::pos2(c.x + s * 0.52, c.y + s * 0.72),
            );
            painter.rect_stroke(
                b,
                egui::CornerRadius::same(1),
                stroke,
                egui::StrokeKind::Middle,
            );
        }
        Icon::Heart => {
            painter.circle_stroke(c, s * 0.65, stroke);
        }
        Icon::CheckSquare => {
            let b = egui::Rect::from_center_size(c, egui::vec2(s * 1.45, s * 1.45));
            painter.rect_stroke(
                b,
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.35, c.y),
                    egui::pos2(c.x - s * 0.05, c.y + s * 0.3),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.05, c.y + s * 0.3),
                    egui::pos2(c.x + s * 0.42, c.y - s * 0.3),
                ],
                stroke,
            );
        }
        Icon::Hash => {
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.25, c.y - s * 0.65),
                    egui::pos2(c.x - s * 0.35, c.y + s * 0.65),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x + s * 0.35, c.y - s * 0.65),
                    egui::pos2(c.x + s * 0.25, c.y + s * 0.65),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.65, c.y - s * 0.22),
                    egui::pos2(c.x + s * 0.65, c.y - s * 0.22),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.65, c.y + s * 0.22),
                    egui::pos2(c.x + s * 0.65, c.y + s * 0.22),
                ],
                stroke,
            );
        }
        Icon::CollapseBar => {
            let b = egui::Rect::from_center_size(c, egui::vec2(s * 1.55, s * 1.35));
            painter.rect_stroke(
                b,
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.line_segment(
                [
                    egui::pos2(b.left(), b.bottom() - s * 0.42),
                    egui::pos2(b.right(), b.bottom() - s * 0.42),
                ],
                stroke,
            );
        }
        Icon::Users => {
            painter.circle_stroke(egui::pos2(c.x - s * 0.22, c.y - s * 0.28), s * 0.35, stroke);
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.68, c.y + s * 0.62),
                    egui::pos2(c.x + s * 0.25, c.y + s * 0.62),
                ],
                stroke,
            );
            painter.circle_stroke(egui::pos2(c.x + s * 0.38, c.y - s * 0.18), s * 0.26, stroke);
        }
        Icon::Bolt => {
            painter.line_segment(
                [
                    egui::pos2(c.x + s * 0.15, c.y - s * 0.72),
                    egui::pos2(c.x - s * 0.38, c.y + s * 0.05),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.38, c.y + s * 0.05),
                    egui::pos2(c.x + s * 0.35, c.y + s * 0.05),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x + s * 0.35, c.y + s * 0.05),
                    egui::pos2(c.x - s * 0.15, c.y + s * 0.72),
                ],
                stroke,
            );
        }
        Icon::Archive => {
            let top = egui::Rect::from_center_size(
                egui::pos2(c.x, c.y - s * 0.42),
                egui::vec2(s * 1.6, s * 0.45),
            );
            let body = egui::Rect::from_center_size(
                egui::pos2(c.x, c.y + s * 0.22),
                egui::vec2(s * 1.38, s * 0.85),
            );
            painter.rect_stroke(
                top,
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.rect_stroke(
                body,
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Middle,
            );
        }
        _ => {
            let _ = rect;
        }
    }
}

fn paint_lock_glyph(
    painter: &egui::Painter,
    c: egui::Pos2,
    r: f32,
    color: egui::Color32,
    stroke: egui::Stroke,
) {
    let body = egui::Rect::from_center_size(
        egui::pos2(c.x, c.y + r * 0.16),
        egui::vec2(r * 0.92, r * 0.68),
    );
    painter.rect_filled(body, egui::CornerRadius::same(3), color);
    let shackle = egui::Rect::from_center_size(
        egui::pos2(c.x, c.y - r * 0.22),
        egui::vec2(r * 0.54, r * 0.56),
    );
    painter.rect_stroke(
        shackle,
        egui::CornerRadius::same(6),
        stroke,
        egui::StrokeKind::Middle,
    );
    let hole = egui::Color32::from_rgba_unmultiplied(20, 22, 28, 220);
    painter.circle_filled(egui::pos2(c.x, c.y + r * 0.14), (r * 0.11).max(1.5), hole);
}

fn paint_shield_glyph(
    painter: &egui::Painter,
    c: egui::Pos2,
    r: f32,
    color: egui::Color32,
    stroke: egui::Stroke,
) {
    let pts = vec![
        egui::pos2(c.x, c.y - r * 0.52),
        egui::pos2(c.x + r * 0.44, c.y - r * 0.34),
        egui::pos2(c.x + r * 0.36, c.y + r * 0.16),
        egui::pos2(c.x, c.y + r * 0.52),
        egui::pos2(c.x - r * 0.36, c.y + r * 0.16),
        egui::pos2(c.x - r * 0.44, c.y - r * 0.34),
    ];
    painter.add(egui::Shape::convex_polygon(
        pts,
        egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 60),
        stroke,
    ));
    painter.line_segment(
        [
            egui::pos2(c.x - r * 0.16, c.y + r * 0.02),
            egui::pos2(c.x - r * 0.02, c.y + r * 0.16),
        ],
        stroke,
    );
    painter.line_segment(
        [
            egui::pos2(c.x - r * 0.02, c.y + r * 0.16),
            egui::pos2(c.x + r * 0.22, c.y - r * 0.14),
        ],
        stroke,
    );
}

fn paint_key_glyph(painter: &egui::Painter, c: egui::Pos2, r: f32, stroke: egui::Stroke) {
    painter.circle_stroke(egui::pos2(c.x - r * 0.22, c.y), r * 0.24, stroke);
    painter.line_segment(
        [
            egui::pos2(c.x + r * 0.02, c.y),
            egui::pos2(c.x + r * 0.48, c.y),
        ],
        stroke,
    );
    painter.line_segment(
        [
            egui::pos2(c.x + r * 0.32, c.y),
            egui::pos2(c.x + r * 0.32, c.y + r * 0.18),
        ],
        stroke,
    );
    painter.line_segment(
        [
            egui::pos2(c.x + r * 0.46, c.y),
            egui::pos2(c.x + r * 0.46, c.y + r * 0.14),
        ],
        stroke,
    );
}

fn paint_warning_glyph(
    painter: &egui::Painter,
    c: egui::Pos2,
    r: f32,
    color: egui::Color32,
    stroke: egui::Stroke,
) {
    let pts = vec![
        egui::pos2(c.x, c.y - r * 0.46),
        egui::pos2(c.x + r * 0.48, c.y + r * 0.38),
        egui::pos2(c.x - r * 0.48, c.y + r * 0.38),
    ];
    painter.add(egui::Shape::convex_polygon(
        pts,
        egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 48),
        stroke,
    ));
    painter.line_segment(
        [
            egui::pos2(c.x, c.y - r * 0.16),
            egui::pos2(c.x, c.y + r * 0.12),
        ],
        stroke,
    );
    painter.circle_filled(egui::pos2(c.x, c.y + r * 0.24), (r * 0.08).max(1.2), color);
}

fn sparkline_segments(samples: &[f32], rect: egui::Rect) -> Vec<[egui::Pos2; 2]> {
    let (min, max) = samples
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(min, max), v| {
            (min.min(v), max.max(v))
        });
    let span = f64::from(max) - f64::from(min);
    let mut previous = None;
    let mut segments = Vec::new();
    for (index, &value) in samples.iter().enumerate() {
        if !value.is_finite() {
            previous = None;
            continue;
        }
        #[allow(
            clippy::cast_precision_loss,
            reason = "mini-chart pixel resolution is f32"
        )]
        let x = index as f32 / samples.len().saturating_sub(1).max(1) as f32;
        #[allow(clippy::cast_possible_truncation, reason = "normalized to 0..=1")]
        let y = if span > 0.0 {
            ((f64::from(value) - f64::from(min)) / span) as f32
        } else {
            0.5
        };
        let point = egui::pos2(
            rect.left() + x * rect.width(),
            rect.bottom() - y * rect.height(),
        );
        if let Some(previous) = previous {
            segments.push([previous, point]);
        }
        previous = Some(point);
    }
    segments
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::{Frame, GfxErrorKind};
    use crate::gfx_egui::{
        tests::{click, frame},
        Shared,
    };

    #[test]
    fn disabled_scope_preserves_values_and_cannot_be_reenabled_by_a_child() {
        let ctx = egui::Context::default();
        let mut value = false;
        let mut text = String::from("unchanged");
        let mut secret = String::from("private");
        let at = egui::pos2(20.0, 8.0);
        for events in [
            vec![],
            vec![egui::Event::PointerMoved(at)],
            vec![click(at, true)],
            vec![click(at, false)],
            vec![egui::Event::Text("no".into())],
        ] {
            frame(&ctx, events, |f| {
                let result = f.enabled(false, |f| {
                    assert!(!f.button("disabled"));
                    f.enabled(true, |f| {
                        assert!(!f.toggle(&mut value, "also disabled"));
                        assert!(!f.text_field(&mut text));
                        assert!(!f.secret_field(&mut secret, false));
                    });
                    42
                });
                assert_eq!(result, 42);
            });
        }
        assert!(!value);
        assert_eq!(text, "unchanged");
        assert_eq!(secret, "private");
        assert!(ctx.memory(|m| m.focused().is_none()));
        frame(&ctx, vec![], |f| assert!(f.imp.ui.is_enabled()));
    }

    #[test]
    fn grid_widths_alignment_rows_and_returns_are_stable_across_frames() {
        let ctx = egui::Context::default();
        let columns = [
            Column {
                width: 80.0,
                align: ColumnAlign::Left,
            },
            Column {
                width: 160.0,
                align: ColumnAlign::Right,
            },
        ];
        let mut positions = Vec::new();
        for value in ["1", "100000", "7"] {
            frame(&ctx, vec![], |f| {
                f.grid("metrics", &columns, |g| {
                    assert_eq!(
                        g.cell(|f| {
                            f.label("Cache");
                            3
                        }),
                        3
                    );
                    g.cell(|f| {
                        assert!((f.available_width() - 160.0).abs() < 0.01);
                        assert_eq!(f.imp.ui.layout().horizontal_align(), egui::Align::Max);
                        f.label(value);
                        positions.push(f.imp.ui.min_rect().right());
                    });
                    g.cell(|f| f.label("Next row"));
                    g.cell(|f| f.label("second"));
                })
                .unwrap();
                let mut invoked = false;
                let error = f
                    .grid("invalid", &[], |_| {
                        invoked = true;
                    })
                    .unwrap_err();
                assert_eq!(error.kind(), GfxErrorKind::InvalidOptions);
                assert!(!invoked);
            });
        }
        // egui sizes grid columns from the previous frame's measurements.
        assert!(
            positions[1..]
                .windows(2)
                .all(|pair| (pair[0] - pair[1]).abs() < 0.01),
            "{positions:?}"
        );
    }

    #[test]
    fn sparkline_handles_empty_constant_gaps_and_extreme_values() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(100.0, 20.0));
        assert!(sparkline_segments(&[], rect).is_empty());
        assert!(sparkline_segments(&[1.0], rect).is_empty());
        let flat = sparkline_segments(&[2.0, 2.0], rect);
        assert_eq!(flat, vec![[egui::pos2(0.0, 10.0), egui::pos2(100.0, 10.0)]]);
        assert!(sparkline_segments(&[1.0, f32::NAN, 2.0], rect).is_empty());
        let extreme = sparkline_segments(&[f32::MIN, f32::MAX], rect);
        assert_eq!(
            extreme,
            vec![[egui::pos2(0.0, 20.0), egui::pos2(100.0, 0.0)]]
        );
    }

    #[test]
    fn system_theme_query_reports_unknown_light_and_dark_observations() {
        let ctx = egui::Context::default();
        let _guard = THEME_TEST_LOCK.lock().unwrap();
        let saved = SYSTEM_THEME.load(Ordering::Relaxed);
        for (system, expected) in [
            (None, None),
            (Some(egui::Theme::Light), Some(ThemeMode::Light)),
            (Some(egui::Theme::Dark), Some(ThemeMode::Dark)),
        ] {
            let input = egui::RawInput {
                system_theme: system,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| publish_system_theme(ui.ctx()));
            assert_eq!(crate::gfx::system_theme(), expected);
            output.textures_delta.clear();
        }
        SYSTEM_THEME.store(saved, Ordering::Relaxed);
    }

    #[test]
    fn follows_system_changes_without_affecting_explicit_modes() {
        let ctx = egui::Context::default();
        for mode in [ThemeMode::FollowSystem, ThemeMode::Dark, ThemeMode::Light] {
            apply_theme(&ctx, Theme::with_mode(mode));
            if mode == ThemeMode::FollowSystem {
                assert_eq!(
                    ctx.options(|o| o.theme_preference),
                    egui::ThemePreference::System
                );
            }
            for system in [Some(egui::Theme::Light), Some(egui::Theme::Dark), None] {
                let input = egui::RawInput {
                    system_theme: system,
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| {
                    refresh_system_theme(ui);
                    let expected = match mode {
                        ThemeMode::FollowSystem => system != Some(egui::Theme::Light),
                        _ => mode == ThemeMode::Dark,
                    };
                    assert_eq!(ui.visuals().dark_mode, expected);
                });
                output.textures_delta.clear();
            }
        }
    }

    #[test]
    fn styled_label_uses_requested_color_size_and_emphasis() {
        let ctx = egui::Context::default();
        let theme = Theme::default();
        apply_theme(&ctx, theme);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut shared = Shared::new(vec![]);
            let mut f = Frame {
                imp: FrameImp {
                    ui,
                    shared: &mut shared,
                },
            };
            f.styled_label(
                "warning",
                TextStyle {
                    role: TextRole::Warning,
                    strong: true,
                    small: true,
                    color: None,
                    ..TextStyle::default()
                },
            );
            f.styled_label(
                "custom",
                TextStyle {
                    color: Some(crate::gfx::Color::rgb(12, 34, 56)),
                    ..TextStyle::default()
                },
            );
        });
        let texts: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text) => Some(&text.galley.job),
                _ => None,
            })
            .collect();
        let warning = texts.iter().find(|job| job.text == "warning").unwrap();
        let format = &warning.sections[0].format;
        assert_eq!(format.color, color32(theme.role_color(TextRole::Warning)));
        assert!((format.font_id.size - theme.text_size * 0.75).abs() < 0.01);
        assert_eq!(
            texts.iter().filter(|job| job.text == "warning").count(),
            2,
            "strong paints an extra offset glyph pass; semantic colour alone is not weight"
        );
        let custom = texts.iter().find(|job| job.text == "custom").unwrap();
        assert_eq!(
            custom.sections[0].format.color,
            egui::Color32::from_rgb(12, 34, 56)
        );
        output.textures_delta.clear();
    }

    #[test]
    fn progress_clamps_fractions_and_replaces_percentage_with_text() {
        let ctx = egui::Context::default();
        for (fraction, expected) in [(f32::NAN, "0%"), (-1.0, "0%"), (0.5, "50%"), (2.0, "100%")] {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let mut shared = Shared::new(vec![]);
                let mut f = Frame {
                    imp: FrameImp {
                        ui,
                        shared: &mut shared,
                    },
                };
                f.progress(fraction, None);
            });
            assert!(format!("{:?}", output.shapes).contains(expected));
            output.textures_delta.clear();
        }
    }

    #[test]
    fn tooltip_appears_over_a_disabled_control() {
        let ctx = egui::Context::default();
        ctx.global_style_mut(|style| style.interaction.tooltip_delay = 0.0);
        let mut at = egui::pos2(10.0, 10.0);
        let mut shown = false;
        for tick in 0..5 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 300.0),
                )),
                time: Some(f64::from(tick)),
                events: if tick == 1 {
                    vec![egui::Event::PointerMoved(at)]
                } else {
                    vec![]
                },
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let mut shared = Shared::new(vec![]);
                let mut f = Frame {
                    imp: FrameImp {
                        ui,
                        shared: &mut shared,
                    },
                };
                f.with_tooltip("Cannot restart while saving", |f| {
                    f.enabled(false, |f| {
                        assert!(!f.button("Restart"));
                        at = f.imp.ui.min_rect().center();
                    });
                });
            });
            shown |= format!("{:?}", output.shapes).contains("Cannot restart while saving");
            output.textures_delta.clear();
        }
        assert!(shown, "disabled controls retain explanatory tooltips");
    }

    #[test]
    fn widget_text_style_status_progress_and_tooltip_are_noninteractive() {
        let ctx = egui::Context::default();
        apply_theme(&ctx, Theme::default());
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut shared = Shared::new(vec![]);
            let mut f = Frame {
                imp: FrameImp {
                    ui,
                    shared: &mut shared,
                },
            };
            f.styled_label(
                "styled",
                TextStyle {
                    role: TextRole::Warning,
                    strong: true,
                    small: true,
                    color: None,
                    ..TextStyle::default()
                },
            );
            f.status("Ready", TextRole::Success);
            assert!(f.imp.ui.ctx().memory(|m| m.focused().is_none()));
            for fraction in [f32::NAN, -1.0, 0.5, 2.0] {
                f.progress(fraction, Some("Working"));
            }
            let result = f.with_tooltip("explanation", |f| {
                f.enabled(false, |f| f.button("disabled"))
            });
            assert!(!result);
            let before = f.available_height();
            f.sparkline(&[1.0, 2.0, 1.0], 20.0, TextRole::Accent);
            assert!(before - f.available_height() >= 20.0);
        });
        let shapes = format!("{:?}", output.shapes);
        assert!(
            shapes.contains("styled") && shapes.contains("Ready") && shapes.contains("Working")
        );
        output.textures_delta.clear();
    }

    struct DialogPass {
        radio_rect: egui::Rect,
        ok_rect: egui::Rect,
        cancel_rect: egui::Rect,
        clicked_radio: bool,
        clicked_ok: bool,
        clicked_cancel: bool,
        focus_req: bool,
        attn_req: bool,
    }

    fn draw_dialog_pass(ctx: &egui::Context, events: Vec<egui::Event>) -> DialogPass {
        let mut p = DialogPass {
            radio_rect: egui::Rect::NOTHING,
            ok_rect: egui::Rect::NOTHING,
            cancel_rect: egui::Rect::NOTHING,
            clicked_radio: false,
            clicked_ok: false,
            clicked_cancel: false,
            focus_req: false,
            attn_req: false,
        };
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(460.0, 360.0),
                )),
                events,
                ..egui::RawInput::default()
            },
            |ui| {
                let mut shared = Shared::new(vec![]);
                let mut f = Frame {
                    imp: FrameImp {
                        ui,
                        shared: &mut shared,
                    },
                };
                f.request_focus();
                f.request_attention();
                f.horizontal(|f| {
                    f.icon(Icon::Lock, 36.0, TextRole::Accent);
                    f.icon(Icon::Shield, 24.0, TextRole::Success);
                    f.icon(Icon::Key, 24.0, TextRole::Primary);
                    f.icon(Icon::Warning, 24.0, TextRole::Warning);
                    f.vertical(|f| {
                        f.heading("Authentication Required");
                        f.label("Enter your password.");
                    });
                });
                f.code_box("apt update && apt upgrade");
                f.card(|f| {
                    if f.radio(false, "This session") {
                        p.clicked_radio = true;
                    }
                    p.radio_rect = f.imp.ui.min_rect();
                });
                f.right_aligned(|f| {
                    let ok_scope = f.imp.ui.scope(|ui| {
                        let mut inner = Frame {
                            imp: FrameImp {
                                ui,
                                shared: f.imp.shared,
                            },
                        };
                        inner.primary_button("OK")
                    });
                    p.clicked_ok = ok_scope.inner;
                    p.ok_rect = ok_scope.response.rect;
                    let cancel_scope = f.imp.ui.scope(|ui| {
                        let mut inner = Frame {
                            imp: FrameImp {
                                ui,
                                shared: f.imp.shared,
                            },
                        };
                        inner.secondary_button("Cancel")
                    });
                    p.clicked_cancel = cancel_scope.inner;
                    p.cancel_rect = cancel_scope.response.rect;
                });
                p.focus_req = shared.request_focus;
                p.attn_req = shared.request_attention;
            },
        );
        output.textures_delta.clear();
        p
    }

    #[test]
    fn dialog_widgets_render_and_handle_clicks_in_both_themes() {
        let tap = |pos: egui::Pos2| vec![click(pos, true), click(pos, false)];
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let ctx = egui::Context::default();
            apply_theme(&ctx, Theme::with_mode(mode));
            let p0 = draw_dialog_pass(&ctx, vec![]);
            assert!(p0.focus_req && p0.attn_req);
            let p1 = draw_dialog_pass(
                &ctx,
                tap(p0.radio_rect.left_center() + egui::vec2(16.0, 0.0)),
            );
            assert!(p1.clicked_radio, "{mode:?} radio click");
            let p2 = draw_dialog_pass(&ctx, tap(p0.ok_rect.center()));
            assert!(p2.clicked_ok, "{mode:?} primary_button click");
            let p3 = draw_dialog_pass(&ctx, tap(p0.cancel_rect.center()));
            assert!(p3.clicked_cancel, "{mode:?} secondary_button click");
        }
    }
}
