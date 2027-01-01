//! Deterministic UI tests without a window; see [`Harness`].

use super::backend::HarnessImp;
use super::{
    App, Event, GfxError, Key, Modifiers, PointerButton, Snapshot, SnapshotOptions, WindowOptions,
};

/// A rectangle in logical pixels from the window's inner top-left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
}

impl Rect {
    /// The centre, as `(x, y)`: where a test clicks.
    #[must_use]
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    /// Whether the point lies inside.
    #[must_use]
    pub fn contains(&self, x: f32, y: f32) -> bool {
        (self.x..self.x + self.width).contains(&x) && (self.y..self.y + self.height).contains(&y)
    }
}

/// Seconds a [`Harness::step`] advances the simulated clock: one 60 Hz frame.
const FRAME_SECS: f64 = 1.0 / 60.0;

/// Drives an [`App`] frame by frame without a window: input events in,
/// pixels and widget positions out.
///
/// It runs the same layout, widgets and renderer as [`run`](super::run), so
/// a test exercises what a user would. Nothing depends on the host: there is
/// no compositor, the clock is simulated (each step is 1/60 s, plus
/// whatever [`Harness::advance`] adds), and the clipboard is a string the
/// harness holds. Events queued with the input methods are delivered to the
/// next [`Harness::step`], in order.
///
/// ```no_run
/// use kernal_api::gfx::{self, App, Frame, Harness, WindowOptions};
///
/// struct Counter(u32);
/// impl App for Counter {
///     fn frame(&mut self, frame: &mut Frame<'_>) {
///         if frame.button("Add") {
///             self.0 += 1;
///         }
///         frame.label(&format!("count {}", self.0));
///     }
/// }
///
/// # fn main() -> Result<(), gfx::GfxError> {
/// let mut app = Counter(0);
/// let mut harness = Harness::new(&WindowOptions::new("test").size(200.0, 100.0))?;
/// harness.run(&mut app, 2);
/// assert!(harness.click_text(&mut app, "Add"));
/// assert!(harness.find_text("count 1").is_some());
/// let pixels = harness.snapshot();
/// assert_eq!((pixels.width(), pixels.height()), (200, 100));
/// # Ok(())
/// # }
/// ```
pub struct Harness {
    imp: HarnessImp,
}

impl std::fmt::Debug for Harness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Harness").finish_non_exhaustive()
    }
}

impl Harness {
    /// A harness for a window of `options.size` and `options.theme` at one
    /// pixel per logical pixel. Window-manager options do not apply.
    ///
    /// # Errors
    ///
    /// The same option checks as [`snapshot`](super::snapshot), and
    /// [`GfxErrorKind::NoBackend`](super::GfxErrorKind::NoBackend) without a
    /// backend feature.
    pub fn new(options: &WindowOptions) -> Result<Self, GfxError> {
        Self::with_options(options, &SnapshotOptions::default())
    }

    /// [`Harness::new`] at a HiDPI [`SnapshotOptions::scale_factor`]. Input
    /// positions stay in logical pixels; [`Harness::snapshot`] is in
    /// physical ones. [`SnapshotOptions::time_secs`] sets the clock's start.
    ///
    /// # Errors
    ///
    /// As [`Harness::new`], and
    /// [`GfxErrorKind::InvalidOptions`](super::GfxErrorKind::InvalidOptions)
    /// for invalid snapshot options.
    pub fn with_options(
        options: &WindowOptions,
        snapshot_options: &SnapshotOptions,
    ) -> Result<Self, GfxError> {
        super::validate_headless(options, snapshot_options)?;
        let mut imp = HarnessImp::new(options, snapshot_options)?;
        if let Some(start) = snapshot_options.time_secs {
            imp.advance(core::time::Duration::from_secs_f64(start));
        }
        Ok(Self { imp })
    }

    /// Queue any input [`Event`] for the next frame. Events a window never
    /// receives from input (`Screenshot`, `PanelDismissed`, `Monitor`) are
    /// ignored.
    pub fn push(&mut self, event: Event) {
        self.imp.push(&event);
    }

    /// Queue a pointer move to `(x, y)`.
    pub fn pointer_move(&mut self, x: f32, y: f32) {
        self.push(Event::PointerMoved { x, y });
    }

    /// Queue a pointer button press or release at `(x, y)`.
    pub fn pointer_button(&mut self, button: PointerButton, pressed: bool, x: f32, y: f32) {
        self.push(Event::PointerButton {
            button,
            pressed,
            x,
            y,
            modifiers: Modifiers::default(),
        });
    }

    /// Queue a wheel scroll of `(dx, dy)` logical pixels at the pointer's
    /// position; positive `dy` reveals content above.
    pub fn scroll(&mut self, dx: f32, dy: f32) {
        self.push(Event::Scroll { dx, dy });
    }

    /// Queue a press and release of `key` with `modifiers` held. A key
    /// types nothing by itself: queue the text with [`Harness::text`].
    /// Command+C, X and V act on the harness clipboard as they act on the
    /// system clipboard in a window.
    pub fn key(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.push(Event::Key {
                key,
                pressed,
                repeat: false,
                modifiers,
            });
        }
    }

    /// Queue typed text for the focused field.
    pub fn text(&mut self, text: &str) {
        self.push(Event::Text(text.to_owned()));
    }

    /// Run one frame of `app` over the queued events, then advance the
    /// clock by 1/60 s.
    pub fn step(&mut self, app: &mut impl App) {
        let time = self.imp.time();
        self.imp.step_at(app, time);
        self.imp
            .advance(core::time::Duration::from_secs_f64(FRAME_SECS));
    }

    /// Run `frames` frames. The first carries the queued events; the rest
    /// let layout, focus and animations settle.
    pub fn run(&mut self, app: &mut impl App, frames: usize) {
        for _ in 0..frames {
            self.step(app);
        }
    }

    /// Move the simulated clock forward without running a frame (a caret
    /// blink, a tooltip delay, a `request_repaint_after` deadline).
    pub fn advance(&mut self, by: core::time::Duration) {
        self.imp.advance(by);
    }

    /// A full primary click at `(x, y)`: move, press and release, one frame
    /// each, then one frame in which the app sees the result.
    pub fn click(&mut self, app: &mut impl App, x: f32, y: f32) {
        self.pointer_move(x, y);
        self.step(app);
        self.pointer_button(PointerButton::Primary, true, x, y);
        self.step(app);
        self.pointer_button(PointerButton::Primary, false, x, y);
        self.step(app);
        self.step(app);
    }

    /// [`Harness::click`] on the centre of the first place the last frame
    /// drew `text`; `false` (and no frames) when it drew none.
    pub fn click_text(&mut self, app: &mut impl App, text: &str) -> bool {
        let Some(rect) = self.find_text(text) else {
            return false;
        };
        let (x, y) = rect.center();
        self.click(app, x, y);
        true
    }

    /// Where the last frame drew `text` (a label, a button caption, part of
    /// a paragraph): the visible part of its first occurrence in drawing
    /// order. `None` when it was not drawn or is entirely clipped, for
    /// example scrolled out of view. A text wrapped over several lines
    /// yields the box around all of them.
    #[must_use]
    pub fn find_text(&self, text: &str) -> Option<Rect> {
        self.imp.find_text(text).into_iter().next()
    }

    /// Every visible occurrence of `text` in the last frame, in drawing
    /// order.
    #[must_use]
    pub fn find_all_text(&self, text: &str) -> Vec<Rect> {
        self.imp.find_text(text)
    }

    /// The pixels of the last frame.
    #[must_use]
    pub fn snapshot(&mut self) -> Snapshot {
        self.imp.snapshot()
    }

    /// The harness clipboard: what the app last copied (Command+C or X in a
    /// field or over selected text, [`Frame::copy_text`](super::Frame::copy_text)),
    /// or what [`Harness::set_clipboard`] put there.
    #[must_use]
    pub fn clipboard(&self) -> Option<&str> {
        self.imp.clipboard()
    }

    /// Set what Command+V, Shift+Insert or a field's Paste menu pastes.
    pub fn set_clipboard(&mut self, text: &str) {
        self.imp.set_clipboard(Some(text.to_owned()));
    }

    /// Whether the app called [`Frame::close`](super::Frame::close).
    #[must_use]
    pub fn closed(&self) -> bool {
        self.imp.closed()
    }
}
