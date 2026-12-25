//! Panes, regions, tracked rectangles, button variants and focus control.

use super::{color32, corner, FrameImp};
use crate::gfx::layout::PaneSize;
use crate::gfx::{ButtonKind, Edge, PaneOptions, Rect, RegionStyle, ScrollMetrics, ScrollOptions};

/// Until which frame [`FrameImp::focus_next_field`] holds (a frame number).
const FOCUS_NEXT: &str = "kernal-focus-next";
/// Set when an app turned automatic field focus off.
const AUTO_FOCUS_OFF: &str = "kernal-auto-focus-off";

/// Whether fields focus themselves when nothing has focus.
pub(crate) fn auto_focus(ctx: &egui::Context) -> bool {
    !ctx.data(|data| data.get_temp::<bool>(egui::Id::new(AUTO_FOCUS_OFF)))
        .unwrap_or(false)
}

/// Take this frame's [`FrameImp::focus_next_field`] request, if there is one.
pub(crate) fn take_focus_request(ctx: &egui::Context) -> bool {
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|data| data.remove_temp::<u64>(egui::Id::new(FOCUS_NEXT))) == Some(frame)
}

/// Whether the field being drawn in `ui` should take keyboard focus: the
/// app asked for it, or nothing has focus and fields focus themselves.
pub(crate) fn wants_focus(ui: &egui::Ui) -> bool {
    ui.is_enabled()
        && (take_focus_request(ui.ctx())
            || (auto_focus(ui.ctx()) && ui.ctx().memory(|memory| memory.focused().is_none())))
}

fn rect_of(rect: egui::Rect) -> Rect {
    Rect {
        x: rect.min.x,
        y: rect.min.y,
        width: rect.width(),
        height: rect.height(),
    }
}

impl FrameImp<'_> {
    pub(crate) fn tracked(&mut self, body: &mut dyn FnMut(FrameImp<'_>)) -> Rect {
        let shared = &mut *self.shared;
        let scope = self.ui.scope(|ui| body(FrameImp { ui, shared }));
        rect_of(scope.response.rect)
    }

    pub(crate) fn pane(&mut self, options: &PaneOptions<'_>, body: &mut dyn FnMut(FrameImp<'_>)) {
        let id = egui::Id::new(("kernal-pane", options.id));
        let panel = match options.edge {
            Edge::Left => egui::Panel::left(id),
            Edge::Right => egui::Panel::right(id),
            Edge::Top => egui::Panel::top(id),
            Edge::Bottom => egui::Panel::bottom(id),
        };
        let panel = match options.size {
            PaneSize::Fit => panel.resizable(false),
            PaneSize::Fixed(size) => panel.resizable(false).exact_size(size.max(0.0)),
            PaneSize::Resizable { initial, min, max } => {
                let min = min.max(0.0);
                let max = max.max(min);
                panel
                    .resizable(true)
                    .default_size(initial.clamp(min, max))
                    .size_range(min..=max)
            }
        };
        let mut frame = egui::Frame::NONE.inner_margin(options.padding.max(0.0));
        if let Some(fill) = options.fill {
            frame = frame.fill(color32(fill));
        }
        // egui sizes a side panel to its content; a sized one keeps its
        // width when the content is narrower.
        let keep_width =
            matches!(options.edge, Edge::Left | Edge::Right) && options.size != PaneSize::Fit;
        let shared = &mut *self.shared;
        panel
            .frame(frame)
            .show_separator_line(options.divider)
            .show_inside(self.ui, |ui| {
                if keep_width {
                    ui.set_min_width(ui.available_width());
                }
                body(FrameImp { ui, shared });
            });
    }

    pub(crate) fn scroll_rows(
        &mut self,
        options: ScrollOptions<'_>,
        row_height: f32,
        rows: usize,
        body: &mut dyn FnMut(FrameImp<'_>, usize),
    ) -> ScrollMetrics {
        let row_height = row_height.max(1.0);
        let mut area = super::steered_scroll_area(self.ui, options);
        if options.scroll_to_bottom {
            // The last rows are not laid out unless they are in view, so
            // there is no cursor to scroll to: ask for the far end instead.
            #[allow(clippy::cast_precision_loss, reason = "a row count")]
            let end = (row_height + self.ui.spacing().item_spacing.y) * rows as f32;
            area = area.vertical_scroll_offset(end);
        }
        let shared = &mut *self.shared;
        let output = area.show_rows(self.ui, row_height, rows, |ui, visible| {
            for index in visible {
                let size = egui::vec2(ui.available_width(), row_height);
                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                // Ids follow the row's index, not its place among the rows
                // in view, so a row keeps its state while it scrolls.
                let mut row = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt(index)
                        .max_rect(rect)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                );
                body(
                    FrameImp {
                        ui: &mut row,
                        shared,
                    },
                    index,
                );
            }
        });
        super::scroll_metrics(&output)
    }

    pub(crate) fn region(&mut self, style: &RegionStyle, body: &mut dyn FnMut(FrameImp<'_>)) {
        let mut frame = egui::Frame::NONE
            .inner_margin(style.padding.max(0.0))
            .corner_radius(egui::CornerRadius::same(corner(style.corner_radius)));
        if let Some(fill) = style.fill {
            frame = frame.fill(color32(fill));
        }
        if let Some(border) = style.border {
            frame = frame.stroke(egui::Stroke::new(1.0_f32, color32(border)));
        }
        let full_width = style.full_width;
        let shared = &mut *self.shared;
        frame.show(self.ui, |ui| {
            if full_width {
                ui.set_min_width(ui.available_width());
            }
            body(FrameImp { ui, shared });
        });
    }

    pub(crate) fn button_with(&mut self, text: &str, kind: ButtonKind) -> bool {
        match kind {
            ButtonKind::Standard => self.button(text),
            ButtonKind::Primary => self.primary_button(text),
            ButtonKind::Secondary => self.secondary_button(text),
            ButtonKind::Subtle => self.quiet_button(text, 0.07),
            ButtonKind::Ghost => self.quiet_button(text, 0.0),
        }
    }

    /// A borderless button filled with the text colour at `idle` opacity,
    /// and a little more under the pointer.
    fn quiet_button(&mut self, text: &str, idle: f32) -> bool {
        self.ui
            .scope(|ui| {
                let ink = ui.visuals().text_color();
                let widgets = &mut ui.visuals_mut().widgets;
                for (state, opacity) in [
                    (&mut widgets.inactive, idle),
                    (&mut widgets.hovered, 0.13),
                    (&mut widgets.active, 0.2),
                ] {
                    state.weak_bg_fill = ink.gamma_multiply(opacity);
                    state.bg_stroke = egui::Stroke::NONE;
                    state.expansion = 0.0;
                }
                ui.button(text).clicked()
            })
            .inner
    }

    pub(crate) fn set_auto_focus(&mut self, auto_focus: bool) {
        self.ui
            .ctx()
            .data_mut(|data| data.insert_temp(egui::Id::new(AUTO_FOCUS_OFF), !auto_focus));
    }

    pub(crate) fn focus_next_field(&mut self) {
        let frame = self.ui.ctx().cumulative_frame_nr();
        self.ui
            .ctx()
            .data_mut(|data| data.insert_temp(egui::Id::new(FOCUS_NEXT), frame));
    }
}

#[cfg(test)]
mod tests {
    use crate::gfx::{
        App, ButtonKind, Color, Edge, Frame, Harness, PaneOptions, PointerButton, Rect,
        RegionStyle, ScrollOptions, Snapshot, TextStyle, Theme, WindowOptions,
    };

    const SIDEBAR: Color = Color::rgb(200, 30, 30);
    const BUBBLE: Color = Color::rgb(30, 200, 30);
    const SELECTION: Color = Color::rgb(90, 20, 120);
    const ACCENT: Color = Color::rgb(20, 120, 220);
    const NOWHERE: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };

    /// A chat shell: sessions on the left, a composer strip, a transcript.
    struct Shell {
        resizable: bool,
        manual_focus: bool,
        focus_search: bool,
        search: String,
        draft: String,
        sent: u32,
        sidebar: Rect,
        send: Rect,
        transcript: Rect,
    }

    impl Shell {
        fn new() -> Self {
            Self {
                resizable: false,
                manual_focus: false,
                focus_search: false,
                search: String::new(),
                draft: String::new(),
                sent: 0,
                sidebar: NOWHERE,
                send: NOWHERE,
                transcript: NOWHERE,
            }
        }
    }

    impl App for Shell {
        fn frame(&mut self, f: &mut Frame<'_>) {
            if self.manual_focus {
                f.set_auto_focus(false);
            }
            let sidebar = if self.resizable {
                PaneOptions::resizable("sidebar", Edge::Left, 200.0, 120.0, 260.0)
            } else {
                PaneOptions::fixed("sidebar", Edge::Left, 200.0)
            };
            f.pane(&sidebar.fill(SIDEBAR), |f| {
                f.sized_label("SESSIONS", 11.0, TextStyle::default());
                if std::mem::take(&mut self.focus_search) {
                    f.focus_next_field();
                }
                f.text_field(&mut self.search);
                let list = f.tracked(|f| {
                    f.scroll_with(&ScrollOptions::fill("sessions"), |f| {
                        for index in 0..100 {
                            f.label(&format!("session {index}"));
                        }
                    });
                });
                self.sidebar = list.rect;
            });
            f.pane(&PaneOptions::fit("composer", Edge::Bottom), |f| {
                f.text_field(&mut self.draft);
                let send = f.tracked(|f| f.button_with("Send", ButtonKind::Ghost));
                self.send = send.rect;
                self.sent += u32::from(send.inner);
            });
            let transcript = f.tracked(|f| {
                f.scroll_with(&ScrollOptions::fill("transcript"), |f| {
                    let bubble = RegionStyle::new().fill(BUBBLE).padding(6.0);
                    f.region(&bubble, |f| f.label("bubble"));
                    f.sized_label("Display", 28.0, TextStyle::default());
                    for index in 0..100 {
                        f.label(&format!("line {index}"));
                    }
                });
            });
            self.transcript = transcript.rect;
        }
    }

    fn harness() -> Harness {
        let theme = Theme::default()
            .with_window_margin(0.0)
            .with_accent(ACCENT)
            .with_selection(SELECTION);
        let options = WindowOptions::new("shell").size(500.0, 300.0).theme(theme);
        Harness::new(&options).expect("harness")
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "test coordinates inside the window"
    )]
    fn pixel(shot: &Snapshot, x: f32, y: f32) -> Color {
        let index = (y as usize * shot.width() as usize + x as usize) * 4;
        let rgba = &shot.rgba()[index..index + 4];
        Color::rgb(rgba[0], rgba[1], rgba[2])
    }

    #[test]
    fn panes_bound_their_children_and_fill_scroll_takes_what_is_left() {
        let mut app = Shell::new();
        let mut harness = harness();
        harness.run(&mut app, 3);

        // The sidebar's own scroll region ends at the window's bottom edge.
        let (sidebar, transcript, send) = (app.sidebar, app.transcript, app.send);
        assert!(
            sidebar.x.abs() < 1.0 && (sidebar.width - 200.0).abs() < 1.0,
            "{sidebar:?}"
        );
        assert!(
            (sidebar.y + sidebar.height - 300.0).abs() < 1.0,
            "{sidebar:?}"
        );
        assert!(harness.find_text("session 0").is_some());
        assert!(
            harness.find_text("session 99").is_none(),
            "scrolls in the pane"
        );

        // The transcript takes the rest: right of the sidebar, down to the composer.
        assert!((transcript.x - 200.0).abs() < 1.0, "{transcript:?}");
        assert!(
            (transcript.x + transcript.width - 500.0).abs() < 1.0,
            "{transcript:?}"
        );
        let bottom = transcript.y + transcript.height;
        assert!(
            bottom <= send.y && send.y - bottom < 40.0,
            "{transcript:?} {send:?}"
        );
        assert!((send.y + send.height - 300.0).abs() < 2.0, "{send:?}");
        assert!(harness
            .find_text("line 0")
            .is_some_and(|line| line.x >= 200.0));
        assert!(harness.find_text("line 99").is_none());

        // The pane's fill reaches the window edge and stops at its own.
        let shot = harness.snapshot();
        assert_eq!(pixel(&shot, 197.0, 2.0), SIDEBAR);
        assert_eq!(pixel(&shot, 197.0, 298.0), SIDEBAR);
        assert_ne!(pixel(&shot, 203.0, 2.0), SIDEBAR);
    }

    #[test]
    fn a_tracked_rect_is_where_the_widget_is() {
        let mut app = Shell::new();
        let mut harness = harness();
        harness.run(&mut app, 3);
        let caption = harness.find_text("Send").expect("caption");
        let (x, y) = caption.center();
        assert!(app.send.contains(x, y), "{:?} around {caption:?}", app.send);
        let (x, y) = app.send.center();
        harness.click(&mut app, x, y);
        assert_eq!(app.sent, 1);
    }

    #[test]
    fn regions_fill_and_labels_take_their_own_size() {
        let mut app = Shell::new();
        let mut harness = harness();
        harness.run(&mut app, 3);
        let bubble = harness.find_text("bubble").expect("bubble text");
        let header = harness.find_text("SESSIONS").expect("header");
        let body = harness.find_text("session 0").expect("row");
        let display = harness.find_text("Display").expect("display heading");
        assert!(header.height < body.height && body.height * 1.5 < display.height);
        let shot = harness.snapshot();
        let padding = pixel(&shot, bubble.x - 3.0, bubble.y + bubble.height / 2.0);
        assert_eq!(padding, BUBBLE);
        let outside = pixel(&shot, bubble.x - 9.0, bubble.y + bubble.height / 2.0);
        assert_ne!(outside, BUBBLE);
    }

    #[test]
    fn a_resizable_pane_follows_a_drag_of_its_edge_within_its_limits() {
        let mut app = Shell::new();
        app.resizable = true;
        let mut harness = harness();
        harness.run(&mut app, 3);
        assert!((app.sidebar.width - 200.0).abs() < 1.0, "{:?}", app.sidebar);
        let mut drag = |from: f32, to: f32, app: &mut Shell| {
            harness.pointer_move(from, 150.0);
            harness.step(app);
            harness.pointer_button(PointerButton::Primary, true, from, 150.0);
            harness.step(app);
            harness.pointer_move(to, 150.0);
            harness.step(app);
            harness.pointer_button(PointerButton::Primary, false, to, 150.0);
            harness.run(app, 3);
            app.sidebar.width
        };
        // Grabbed just inside the pane: content beside it may take presses
        // on the outer half of the grab zone.
        let wider = drag(198.0, 238.0, &mut app);
        assert!((wider - 240.0).abs() < 3.0, "dragged to {wider}");
        let widest = drag(wider - 2.0, 400.0, &mut app);
        assert!((widest - 260.0).abs() < 2.0, "capped at {widest}");
    }

    #[test]
    fn fields_take_focus_by_themselves_or_only_when_asked() {
        let mut app = Shell::new();
        let mut harness = harness();
        harness.run(&mut app, 2);
        harness.text("a");
        harness.run(&mut app, 2);
        assert_eq!(app.search, "a", "the first field focuses itself");

        let mut app = Shell::new();
        app.manual_focus = true;
        let mut harness = self::harness();
        harness.run(&mut app, 2);
        harness.text("b");
        harness.run(&mut app, 2);
        assert_eq!((app.search.as_str(), app.draft.as_str()), ("", ""));

        app.focus_search = true;
        harness.run(&mut app, 2);
        harness.text("c");
        harness.run(&mut app, 2);
        assert_eq!((app.search.as_str(), app.draft.as_str()), ("c", ""));
    }

    struct Sessions {
        drawn: Vec<usize>,
        picked: Option<usize>,
        content_height: f32,
        jump: bool,
    }

    impl App for Sessions {
        fn frame(&mut self, f: &mut Frame<'_>) {
            self.drawn.clear();
            let region = ScrollOptions::fill("sessions").scroll_to_bottom(self.jump);
            let scrolled = f.scroll_rows(&region, 24.0, 10_000, |f, index| {
                self.drawn.push(index);
                if f.selectable_row(&format!("session {index}"), self.picked == Some(index)) {
                    self.picked = Some(index);
                }
            });
            self.content_height = scrolled.content_height;
        }
    }

    #[test]
    fn scroll_rows_lays_out_only_the_rows_in_view() {
        let mut app = Sessions {
            drawn: Vec::new(),
            picked: None,
            content_height: 0.0,
            jump: false,
        };
        let mut harness = harness();
        harness.run(&mut app, 3);
        // A 300 px window shows about a dozen 24 px rows of the 10,000.
        assert_eq!(app.drawn.first(), Some(&0));
        assert!((8..=16).contains(&app.drawn.len()), "{:?}", app.drawn);
        assert!(app.content_height > 240_000.0, "{}", app.content_height);
        let first = harness.find_text("session 0").expect("first row");
        let second = harness.find_text("session 1").expect("second row");
        assert!(second.y - first.y >= 24.0, "rows keep their height");

        harness.pointer_move(100.0, 100.0);
        harness.step(&mut app);
        harness.scroll(0.0, -2400.0);
        harness.run(&mut app, 40);
        let top = *app.drawn.first().expect("rows in view");
        assert!(top > 50 && app.drawn.len() <= 16, "{:?}", app.drawn);
        assert!(harness.click_text(&mut app, &format!("session {}", top + 3)));
        assert_eq!(
            app.picked,
            Some(top + 3),
            "a row far down the list is clickable"
        );

        app.jump = true;
        harness.step(&mut app);
        app.jump = false;
        harness.run(&mut app, 2);
        assert_eq!(app.drawn.last(), Some(&9_999), "jumped to the end");
    }

    struct Swatches {
        rects: Vec<Rect>,
    }

    impl App for Swatches {
        fn frame(&mut self, f: &mut Frame<'_>) {
            self.rects.clear();
            let row = f.tracked(|f| f.selectable_row("picked", true));
            self.rects.push(row.rect);
            for (text, kind) in [
                ("Go", ButtonKind::Primary),
                ("Quiet", ButtonKind::Ghost),
                ("Soft", ButtonKind::Subtle),
                ("Plain", ButtonKind::Standard),
            ] {
                self.rects
                    .push(f.tracked(|f| f.button_with(text, kind)).rect);
            }
        }
    }

    #[test]
    fn selection_and_accent_are_separate_tokens_and_quiet_buttons_are_quiet() {
        let mut app = Swatches { rects: Vec::new() };
        let mut harness = harness();
        harness.run(&mut app, 3);
        let shot = harness.snapshot();
        // Just inside each widget's left edge, at mid height: fill, no text.
        let inside: Vec<Color> = app
            .rects
            .iter()
            .map(|rect| pixel(&shot, rect.x + 3.0, rect.y + rect.height / 2.0))
            .collect();
        let background = pixel(&shot, 499.0, 299.0);
        let [row, primary, ghost, subtle, plain] = inside[..] else {
            panic!("five widgets, got {inside:?}");
        };
        assert_eq!(row, SELECTION);
        assert_eq!(primary, ACCENT);
        assert_eq!(ghost, background, "a ghost button has no fill at rest");
        assert_ne!(subtle, background, "a subtle button has a soft one");
        assert_ne!(subtle, plain);
    }
}
