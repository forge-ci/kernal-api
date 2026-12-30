//! Headless frames with injected input: the engine behind
//! [`crate::gfx::Harness`] and [`crate::gfx::snapshot`].
//!
//! It is the window path without a window: the same `draw`, the same
//! shortcut translation as [`super::runner::FrameHost`], the same software
//! renderer. Time only moves when the caller moves it, and the clipboard is
//! a string the harness owns, so a run is reproducible.

use std::ops::Range;

use super::rasterizer::SoftwareRenderer;
use super::runner::{clipboard_shortcut, copied_text, is_paste_shortcut, requests_paste};
use super::{apply_theme, clear_color, draw, input, screenshot_event, Shared};
use crate::gfx::{App, Event, Rect, Snapshot, SnapshotOptions, Theme, WindowOptions};

pub(crate) struct HarnessImp {
    ctx: egui::Context,
    renderer: SoftwareRenderer,
    theme: Theme,
    transparent: bool,
    size: (f32, f32),
    ppp: f32,
    time: f64,
    focused: bool,
    events: Vec<egui::Event>,
    clipboard: Option<String>,
    paste_requested: bool,
    shapes: Vec<egui::epaint::ClippedShape>,
    closed: bool,
}

impl HarnessImp {
    #[allow(
        clippy::unnecessary_wraps,
        reason = "the no-backend stand-in fails here"
    )]
    pub(crate) fn new(
        options: &WindowOptions,
        snapshot_options: &SnapshotOptions,
    ) -> Result<Self, crate::gfx::GfxError> {
        let ctx = egui::Context::default();
        apply_theme(&ctx, options.theme);
        Ok(Self {
            ctx,
            renderer: SoftwareRenderer::new(),
            theme: options.theme,
            transparent: options.transparent,
            size: options.size,
            ppp: snapshot_options.scale_factor,
            time: 0.0,
            focused: true,
            events: Vec::new(),
            clipboard: None,
            paste_requested: false,
            shapes: Vec::new(),
            closed: false,
        })
    }

    /// Queue `event` for the next frame, as a native host would.
    pub(crate) fn push(&mut self, event: &Event) {
        if let Event::Focused(focused) = event {
            self.focused = *focused;
        }
        let Some(event) = input::to_egui(event) else {
            return;
        };
        self.paste_requested |= is_paste_shortcut(&event);
        let clipboard = clipboard_shortcut(&event);
        self.events.push(event);
        self.events.extend(clipboard);
    }

    pub(crate) fn advance(&mut self, by: std::time::Duration) {
        self.time += by.as_secs_f64();
    }

    pub(crate) fn time(&self) -> f64 {
        self.time
    }

    pub(crate) fn clipboard(&self) -> Option<&str> {
        self.clipboard.as_deref()
    }

    pub(crate) fn set_clipboard(&mut self, text: Option<String>) {
        self.clipboard = text;
    }

    pub(crate) fn closed(&self) -> bool {
        self.closed
    }

    /// Run one frame of `app` at `time` seconds over the queued events.
    pub(crate) fn step_at(&mut self, app: &mut dyn App, time: f64) {
        let mut events = std::mem::take(&mut self.events);
        if std::mem::take(&mut self.paste_requested) {
            events.extend(self.clipboard.clone().map(egui::Event::Paste));
        }
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(self.size.0, self.size.1),
            )),
            time: Some(time),
            focused: self.focused,
            events,
            ..egui::RawInput::default()
        };
        raw.viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(self.ppp);
        let mut shared = Shared::new(Vec::new());
        let transparent = self.transparent;
        let mut full = self.ctx.run_ui(raw, |ui| {
            ui.ctx()
                .input(|state| input::translate(&state.events, &mut shared.events));
            draw(ui, transparent, &mut shared, &mut |frame| app.frame(frame));
        });
        for (id, delta) in &full.textures_delta.set {
            self.renderer.update_texture(*id, delta);
        }
        for id in &full.textures_delta.free {
            self.renderer.free_texture(id);
        }
        if let Some(text) = copied_text(&mut full.platform_output) {
            self.clipboard = Some(text);
        }
        // A field's Paste menu item: answered next frame, like the shortcut.
        self.paste_requested |= requests_paste(&full);
        self.shapes = full.shapes;
        if let Some(theme) = shared.theme {
            self.theme = theme;
            apply_theme(&self.ctx, theme);
        }
        self.closed |= shared.close;
    }

    /// Paint the last frame.
    pub(crate) fn snapshot(&mut self) -> Snapshot {
        let (width, height) = pixel_size((self.size.0 * self.ppp, self.size.1 * self.ppp));
        let jobs = self.ctx.tessellate(self.shapes.clone(), self.ppp);
        let clear = clear_color(&self.ctx, self.theme, self.transparent);
        self.renderer.paint(width, height, self.ppp, &jobs, clear);
        let image = self.renderer.snapshot_image(width, height);
        match screenshot_event(&image) {
            Event::Screenshot {
                width,
                height,
                rgba,
            } => Snapshot::new(width, height, rgba),
            _ => unreachable!("screenshot_event builds Event::Screenshot"),
        }
    }

    /// Where the last frame drew `needle`, in drawing order: the visible
    /// part of each occurrence, in logical pixels.
    pub(crate) fn find_text(&self, needle: &str) -> Vec<Rect> {
        let mut found: Vec<egui::Rect> = Vec::new();
        if !needle.is_empty() {
            for clipped in &self.shapes {
                find_in_shape(&clipped.shape, clipped.clip_rect, needle, &mut found);
            }
        }
        found
            .into_iter()
            .map(|rect| Rect {
                x: rect.min.x,
                y: rect.min.y,
                width: rect.width(),
                height: rect.height(),
            })
            .collect()
    }
}

fn find_in_shape(shape: &egui::Shape, clip: egui::Rect, needle: &str, out: &mut Vec<egui::Rect>) {
    match shape {
        egui::Shape::Text(text) => {
            let hay = &text.galley.job.text;
            let len = needle.chars().count();
            for (byte, _) in hay.match_indices(needle) {
                let start = hay[..byte].chars().count();
                let rect = chars_rect(&text.galley, start..start + len)
                    .map(|rect| rect.translate(text.pos.to_vec2()).intersect(clip));
                // Emboldened text is drawn twice, half a pixel apart: once.
                let repeated = |rect: egui::Rect| {
                    out.iter()
                        .any(|seen| seen.min.distance(rect.min) < 1.0 && seen.size() == rect.size())
                };
                if let Some(rect) = rect.filter(|rect| rect.is_positive() && !repeated(*rect)) {
                    out.push(rect);
                }
            }
        }
        egui::Shape::Vec(shapes) => {
            for shape in shapes {
                find_in_shape(shape, clip, needle, out);
            }
        }
        _ => {}
    }
}

/// The bounding box, relative to the galley, of the characters in `range`.
fn chars_rect(galley: &egui::Galley, range: Range<usize>) -> Option<egui::Rect> {
    let mut bounds: Option<egui::Rect> = None;
    let mut index = 0;
    for placed in &galley.rows {
        for glyph in &placed.row.glyphs {
            if range.contains(&index) {
                let min = placed.pos + egui::vec2(glyph.pos.x, 0.0);
                let rect = egui::Rect::from_min_size(
                    min,
                    egui::vec2(glyph.advance_width, placed.row.size.y),
                );
                bounds = Some(bounds.map_or(rect, |bounds| bounds.union(rect)));
            }
            index += 1;
        }
        index += usize::from(placed.ends_with_newline);
    }
    bounds
}

/// Logical size to whole pixels, at least 1x1.
pub(crate) fn pixel_size((width, height): (f32, f32)) -> (u32, u32) {
    let clamp = |value: f32| {
        // Validated finite and positive by `WindowOptions::validate`.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped"
        )]
        let pixels = value.round().clamp(1.0, 16384.0) as u32;
        pixels
    };
    (clamp(width), clamp(height))
}

#[cfg(test)]
mod tests {
    use crate::gfx::{
        App, Frame, Harness, Key, Modifiers, ScrollOptions, SnapshotOptions, TextAreaOptions,
        WindowOptions,
    };

    #[test]
    fn native_dpi_snapshots_have_one_scale_from_the_first_pass() {
        #[derive(Default)]
        struct Probe(Vec<(f32, f32)>);
        impl App for Probe {
            fn frame(&mut self, frame: &mut Frame<'_>) {
                self.0
                    .push((frame.pixels_per_point(), frame.available_width()));
            }
        }
        let options = WindowOptions::new("scale probe").size(320.0, 200.0);
        for scale in [0.75, 1.0, 1.25, 1.5, 2.0] {
            let mut app = Probe::default();
            let mut h =
                Harness::with_options(&options, &SnapshotOptions::new().scale_factor(scale))
                    .unwrap();
            h.run(&mut app, 3);
            assert_eq!(app.0, vec![(scale, 304.0); 3]);
        }
    }

    #[derive(Default)]
    struct Form {
        count: u32,
        draft: String,
        rows: usize,
        offset: f32,
    }

    impl App for Form {
        fn frame(&mut self, frame: &mut Frame<'_>) {
            if frame.button("Add") {
                self.count += 1;
            }
            frame.label(&format!("count {}", self.count));
            frame.text_field(&mut self.draft);
            if frame.button("Copy draft") {
                frame.copy_text(&self.draft);
            }
            if frame.button("Quit") {
                frame.close();
            }
            let rows = self.rows;
            let region = ScrollOptions::new("rows", 60.0);
            self.offset = frame
                .scroll_with(&region, |frame| {
                    for row in 0..rows {
                        frame.label(&format!("row {row}"));
                    }
                })
                .offset;
        }
    }

    fn harness() -> Harness {
        Harness::new(&WindowOptions::new("harness").size(320.0, 260.0)).expect("harness")
    }

    const COMMAND: Modifiers = Modifiers {
        alt: false,
        ctrl: true,
        shift: false,
        command: true,
    };

    #[test]
    fn a_click_on_found_text_presses_the_button_under_it() {
        let mut app = Form::default();
        let mut harness = harness();
        assert!(harness.find_text("Add").is_none(), "nothing drawn yet");
        harness.run(&mut app, 2);
        let add = harness.find_text("Add").expect("the button caption");
        assert!(add.width > 10.0 && add.height > 8.0, "{add:?}");
        assert!(harness.click_text(&mut app, "Add"));
        assert!(harness.click_text(&mut app, "Add"));
        assert_eq!(app.count, 2);
        assert!(harness.find_text("count 2").is_some());
        assert!(!harness.click_text(&mut app, "No such caption"));
        assert!(!harness.closed());
        assert!(harness.click_text(&mut app, "Quit"));
        assert!(harness.closed());
    }

    #[test]
    fn typed_text_keys_and_the_clipboard_reach_a_focused_field() {
        let mut app = Form::default();
        let mut harness = harness();
        harness.run(&mut app, 2);
        // The field sits between the counter and the copy button.
        let above = harness.find_text("count 0").expect("counter");
        let below = harness.find_text("Copy draft").expect("copy button");
        let field_y = (above.y + above.height + below.y) / 2.0;
        harness.click(&mut app, above.x + 20.0, field_y);
        harness.text("helloo");
        harness.step(&mut app);
        harness.key(Key::Backspace, Modifiers::default());
        harness.step(&mut app);
        assert_eq!(app.draft, "hello");

        assert!(harness.clipboard().is_none());
        assert!(harness.click_text(&mut app, "Copy draft"));
        assert_eq!(harness.clipboard(), Some("hello"));

        harness.click(&mut app, above.x + 20.0, field_y);
        harness.set_clipboard(" world");
        harness.key(Key::End, Modifiers::default());
        harness.key(Key::Char('v'), COMMAND);
        harness.run(&mut app, 2);
        assert_eq!(app.draft, "hello world");

        harness.key(Key::Char('a'), COMMAND);
        harness.key(Key::Char('x'), COMMAND);
        harness.run(&mut app, 2);
        assert_eq!(app.draft, "");
        assert_eq!(harness.clipboard(), Some("hello world"));
    }

    #[test]
    fn the_wheel_scrolls_the_region_under_the_pointer_and_clipped_text_is_not_found() {
        let mut app = Form {
            rows: 40,
            ..Form::default()
        };
        let mut harness = harness();
        harness.run(&mut app, 2);
        let first = harness.find_text("row 0").expect("first row");
        assert!(harness.find_text("row 30").is_none(), "clipped away");
        assert_eq!(harness.find_all_text("row 1").len(), 1, "row 1, not row 10");

        let (x, y) = first.center();
        harness.pointer_move(x, y);
        harness.step(&mut app);
        harness.scroll(0.0, -200.0);
        // The wheel is smoothed over a few frames.
        harness.run(&mut app, 30);
        assert!(app.offset > 100.0, "offset {}", app.offset);
        assert!(harness.find_text("row 0").is_none(), "scrolled out");
    }

    #[derive(Default)]
    struct Composer {
        draft: String,
        sent: Vec<String>,
        below: f32,
    }

    impl App for Composer {
        fn frame(&mut self, frame: &mut Frame<'_>) {
            let options = TextAreaOptions::new()
                .placeholder("Write a message")
                .rows(1, 4)
                .submit_on_enter(true);
            if frame.text_area_with(&mut self.draft, &options).submitted {
                self.sent.push(std::mem::take(&mut self.draft));
            }
            self.below = frame.available_height();
        }
    }

    #[test]
    fn a_composer_submits_on_enter_and_breaks_the_line_on_shift_enter() {
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        let mut app = Composer::default();
        let mut harness = harness();
        harness.run(&mut app, 2);
        assert!(
            harness.find_text("Write a message").is_some(),
            "placeholder"
        );

        harness.text("one");
        harness.key(Key::Enter, shift);
        harness.text("two");
        harness.run(&mut app, 2);
        assert_eq!(app.draft, "one\ntwo");
        assert!(app.sent.is_empty());
        assert!(harness.find_text("Write a message").is_none());

        harness.key(Key::Enter, Modifiers::default());
        harness.run(&mut app, 2);
        assert_eq!(app.sent, ["one\ntwo"], "sent without a trailing newline");
        assert_eq!(app.draft, "");

        // The field keeps focus for the next message.
        harness.text("three");
        harness.run(&mut app, 2);
        assert_eq!(app.draft, "three");
    }

    #[test]
    fn a_composer_grows_with_its_text_up_to_its_row_limit() {
        let mut app = Composer::default();
        let mut harness = harness();
        let mut below = |lines: usize, app: &mut Composer| {
            app.draft = vec!["line"; lines].join("\n");
            harness.run(app, 3);
            app.below
        };
        let one = below(1, &mut app);
        let three = below(3, &mut app);
        let four = below(4, &mut app);
        let thirty = below(30, &mut app);
        assert!(three < one - 20.0, "grew: {one} -> {three}");
        assert!(four < three - 8.0, "grew: {three} -> {four}");
        assert!((four - thirty).abs() < 1.0, "capped: {four} vs {thirty}");
    }

    #[test]
    fn snapshots_are_reproducible_and_scale_with_the_scale_factor() {
        let options = WindowOptions::new("harness").size(120.0, 80.0);
        let shot = |scale: f32| {
            let mut app = Form::default();
            let mut harness =
                Harness::with_options(&options, &SnapshotOptions::new().scale_factor(scale))
                    .expect("harness");
            harness.run(&mut app, 3);
            let found = harness.find_text("Add").expect("caption");
            (harness.snapshot(), found)
        };
        let (one, at_one) = shot(1.0);
        let (again, _) = shot(1.0);
        let (two, at_two) = shot(2.0);
        assert_eq!((one.width(), one.height()), (120, 80));
        assert_eq!(one.rgba(), again.rgba(), "same input, same pixels");
        assert_eq!((two.width(), two.height()), (240, 160));
        // Positions stay logical whatever the scale.
        assert!((at_one.x - at_two.x).abs() < 1.0 && (at_one.y - at_two.y).abs() < 1.0);
        let bg = &one.rgba()[..4];
        assert!(one.rgba().as_chunks::<4>().0.iter().any(|px| px != bg));
    }
}
