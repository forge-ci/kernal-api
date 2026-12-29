//! Layout an app shell needs: panes carved from the window's edges, plain
//! filled regions, and the rectangle a group of widgets was given.

use super::backend::FrameImp;
use super::{Color, Edge, Frame, Rect};

/// What [`Frame::tracked`] reports.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct Tracked<R> {
    /// What the contents closure returned.
    pub inner: R,
    /// The rectangle the contents were laid out in this frame, in logical
    /// pixels from the window's inner top-left corner: the units of pointer
    /// events and of [`Harness`](super::Harness) input.
    pub rect: Rect,
}

/// How wide (left, right) or tall (top, bottom) a pane is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PaneSize {
    /// As large as its content.
    Fit,
    /// Exactly this many logical pixels.
    Fixed(f32),
    /// Draggable by its inner edge between `min` and `max`, starting at
    /// `initial`.
    Resizable { initial: f32, min: f32, max: f32 },
}

/// A pane for [`Frame::pane`]: a strip along one edge of the space left.
///
/// ```
/// # use kernal_api::gfx::{Color, Edge, PaneOptions};
/// let sidebar = PaneOptions::resizable("sidebar", Edge::Left, 240.0, 160.0, 420.0)
///     .fill(Color::rgb(24, 24, 28))
///     .divider(true);
/// let composer = PaneOptions::fit("composer", Edge::Bottom).padding(8.0);
/// # let _ = (sidebar, composer);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
#[must_use]
pub struct PaneOptions<'a> {
    pub(crate) id: &'a str,
    pub(crate) edge: Edge,
    pub(crate) size: PaneSize,
    pub(crate) fill: Option<Color>,
    pub(crate) padding: f32,
    pub(crate) divider: bool,
}

impl<'a> PaneOptions<'a> {
    fn with_size(id: &'a str, edge: Edge, size: PaneSize) -> Self {
        Self {
            id,
            edge,
            size,
            fill: None,
            padding: 0.0,
            divider: false,
        }
    }

    /// A pane `size` logical pixels wide (left, right) or tall (top,
    /// bottom). `id` names the pane and must be unique in the window.
    pub fn fixed(id: &'a str, edge: Edge, size: f32) -> Self {
        Self::with_size(id, edge, PaneSize::Fixed(size))
    }

    /// A pane the user resizes by dragging its inner edge, between `min`
    /// and `max` logical pixels, `initial` at first. The size is kept under
    /// `id` for as long as the window lives.
    pub fn resizable(id: &'a str, edge: Edge, initial: f32, min: f32, max: f32) -> Self {
        Self::with_size(id, edge, PaneSize::Resizable { initial, min, max })
    }

    /// A pane as tall as its content, for a top or bottom strip whose
    /// height changes (a composer that grows with its text). The size
    /// follows the content one frame late. On a left or right edge the pane
    /// is as wide as its widest widget.
    pub fn fit(id: &'a str, edge: Edge) -> Self {
        Self::with_size(id, edge, PaneSize::Fit)
    }

    /// Fill the whole pane, padding included. Without a fill the pane shows
    /// what is behind it.
    pub fn fill(mut self, fill: Color) -> Self {
        self.fill = Some(fill);
        self
    }

    /// Space between the pane's edges and its content, in logical pixels.
    /// It is part of the pane's size. Default 0.
    pub fn padding(mut self, padding: f32) -> Self {
        self.padding = padding;
        self
    }

    /// Draw a hairline along the pane's inner edge. Default off.
    pub fn divider(mut self, divider: bool) -> Self {
        self.divider = divider;
        self
    }
}

/// How a [`Frame::region`] is drawn. The default draws nothing: no fill,
/// no border, square corners, no padding.
///
/// ```
/// # use kernal_api::gfx::{Color, RegionStyle};
/// let bubble = RegionStyle::new()
///     .fill(Color::rgb(40, 44, 52))
///     .border(Color::rgb(70, 74, 82))
///     .corner_radius(10.0)
///     .padding(8.0);
/// # let _ = bubble;
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[must_use]
pub struct RegionStyle {
    pub(crate) fill: Option<Color>,
    pub(crate) border: Option<Color>,
    pub(crate) border_width: f32,
    pub(crate) corner_radius: f32,
    pub(crate) padding: f32,
    pub(crate) padding_x: Option<f32>,
    pub(crate) padding_y: Option<f32>,
    pub(crate) full_width: bool,
    pub(crate) fill_height: bool,
    pub(crate) width: Option<f32>,
    pub(crate) min_height: Option<f32>,
    pub(crate) shadow: bool,
}

impl RegionStyle {
    /// The default described on the type.
    pub fn new() -> Self {
        Self {
            border_width: 1.0,
            ..Self::default()
        }
    }

    /// Fill behind the content and its padding.
    pub fn fill(mut self, fill: Color) -> Self {
        self.fill = Some(fill);
        self
    }

    /// A border in this colour (1px unless [`Self::border_width`] changes it).
    pub fn border(mut self, border: Color) -> Self {
        self.border = Some(border);
        if self.border_width <= 0.0 {
            self.border_width = 1.0;
        }
        self
    }

    /// Border thickness in logical pixels.
    pub fn border_width(mut self, width: f32) -> Self {
        self.border_width = width.max(0.0);
        self
    }

    /// Corner radius in logical pixels.
    pub fn corner_radius(mut self, radius: f32) -> Self {
        self.corner_radius = radius;
        self
    }

    /// Uniform space between the region's edge and its content, in logical pixels.
    pub fn padding(mut self, padding: f32) -> Self {
        self.padding = padding;
        self.padding_x = None;
        self.padding_y = None;
        self
    }

    /// Asymmetric horizontal and vertical inner padding in logical pixels.
    pub fn padding_xy(mut self, x: f32, y: f32) -> Self {
        self.padding_x = Some(x);
        self.padding_y = Some(y);
        self
    }

    /// Stretch to the width of the layout instead of hugging the content.
    pub fn full_width(mut self, full_width: bool) -> Self {
        self.full_width = full_width;
        self
    }

    /// Stretch vertically to fill the remaining height of the parent layout.
    pub fn fill_height(mut self, fill_height: bool) -> Self {
        self.fill_height = fill_height;
        self
    }

    /// Pin the inner content width to `width` logical pixels.
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width.max(0.0));
        self
    }

    /// Minimum inner height in logical pixels.
    pub fn min_height(mut self, height: f32) -> Self {
        self.min_height = Some(height.max(0.0));
        self
    }

    /// Soft drop shadow beneath the region.
    pub fn shadow(mut self, shadow: bool) -> Self {
        self.shadow = shadow;
        self
    }
}

/// Run `contents` through a backend method that takes a `FnMut` body and
/// calls it exactly once.
fn once<R, O>(
    contents: impl FnOnce(&mut Frame<'_>) -> R,
    call: impl FnOnce(&mut dyn FnMut(FrameImp<'_>)) -> O,
) -> (R, O) {
    let mut contents = Some(contents);
    let mut result = None;
    let output = call(&mut |imp: FrameImp<'_>| {
        if let Some(contents) = contents.take() {
            result = Some(contents(&mut Frame { imp }));
        }
    });
    match result {
        Some(result) => (result, output),
        None => unreachable!("the backend runs the body exactly once"),
    }
}

impl Frame<'_> {
    /// Lay out `contents` as usual and report the rectangle they took, so
    /// app code and tests can point at a widget without repeating the
    /// layout's arithmetic. Wrap one widget for its own rectangle, or a
    /// group for the box around it.
    ///
    /// ```no_run
    /// # use kernal_api::gfx::Frame;
    /// # fn ui(frame: &mut Frame<'_>) {
    /// let send = frame.tracked(|frame| frame.button("Send"));
    /// let (x, y) = send.rect.center();   // where a test clicks
    /// # let _ = (x, y, send.inner);
    /// # }
    /// ```
    pub fn tracked<R>(&mut self, contents: impl FnOnce(&mut Frame<'_>) -> R) -> Tracked<R> {
        let (inner, rect) = once(contents, |body| self.imp.tracked(body));
        Tracked { inner, rect }
    }

    /// Retain the paint output of a fixed pane containing labels, icons, images,
    /// and [clickable regions](Self::clickable_region). Use a stable, unique
    /// `id` per pane. Set `refresh` when any data used to draw the pane changes.
    /// The closure runs on changes, while interacting, and on geometry changes.
    /// Returns true if this frame replayed a previous draw instead.
    ///
    /// Call once as the entire contents of a pane or tracked group. Do not
    /// include nested retained groups, scrolling, animation, editable fields
    /// or other controls. Keep all per-frame work outside the closure.
    pub fn retained(
        &mut self,
        id: &str,
        refresh: bool,
        contents: impl FnOnce(&mut Frame<'_>),
    ) -> bool {
        let mut draw = Some(contents);
        self.imp.retained(id, refresh, &mut |imp| {
            if let Some(draw) = draw.take() {
                draw(&mut Frame { imp });
            }
        })
    }

    /// Draw one variable-height row in a top-down list and return its height
    /// excluding inter-row spacing. Pass the previous measurement to skip
    /// the closure when the row falls outside the viewport. Pass `None` on
    /// first draw or whenever content, width, scale or style changes.
    ///
    /// Keep side effects outside the closure except for widget interactions.
    pub fn virtual_row(
        &mut self,
        height: Option<f32>,
        contents: impl FnOnce(&mut Frame<'_>),
    ) -> f32 {
        if let Some(height) = height.filter(|&h| self.imp.skip_clipped_row(h)) {
            return height;
        }
        self.tracked(contents).rect.height
    }

    /// Carve a pane off one edge of the space this layout has left and lay
    /// `contents` out in it, top to bottom. Widgets added afterwards go in
    /// what remains, so panes are declared first and the main content last:
    ///
    /// ```no_run
    /// # use kernal_api::gfx::{Edge, Frame, PaneOptions, ScrollOptions};
    /// # fn ui(frame: &mut Frame<'_>, draft: &mut String) {
    /// frame.pane(&PaneOptions::fixed("sidebar", Edge::Left, 220.0), |frame| {
    ///     frame.scroll_with(&ScrollOptions::fill("sessions"), |frame| frame.label("..."));
    /// });
    /// frame.pane(&PaneOptions::fit("composer", Edge::Bottom), |frame| frame.text_field(draft));
    /// frame.scroll_with(&ScrollOptions::fill("transcript"), |frame| frame.label("..."));
    /// # }
    /// ```
    ///
    /// The pane's content has a bounded size: a left or right pane is as
    /// tall as the space left, so [`ScrollOptions::fill`](super::ScrollOptions::fill)
    /// inside it scrolls within the pane. Content that does not fit is
    /// clipped. Call it from the window's top-level layout (or directly
    /// inside another pane), before anything is added beside it; the window
    /// keeps its own margin around all panes unless
    /// [`Theme::window_margin`](super::Theme::window_margin) removes it.
    pub fn pane<R>(
        &mut self,
        options: &PaneOptions<'_>,
        contents: impl FnOnce(&mut Frame<'_>) -> R,
    ) -> R {
        once(contents, |body| self.imp.pane(options, body)).0
    }

    /// Lay `contents` out inside a filled, bordered or padded box: a
    /// message bubble, a banner, a section background. It hugs its content
    /// unless [`RegionStyle::full_width`] is set. [`Frame::card`] is the
    /// themed equivalent.
    pub fn region<R>(
        &mut self,
        style: &RegionStyle,
        contents: impl FnOnce(&mut Frame<'_>) -> R,
    ) -> R {
        once(contents, |body| self.imp.region(style, body)).0
    }

    /// Like [`Frame::region`], but the whole box acts as a clickable control
    /// with pointer hover feedback. Returns `true` when clicked.
    pub fn clickable_region(
        &mut self,
        style: &RegionStyle,
        contents: impl FnOnce(&mut Frame<'_>),
    ) -> bool {
        once(contents, |body| self.imp.clickable_region(style, body)).1
    }

    /// Lay `contents` out inside a horizontally centred column of at most
    /// `max_width` logical pixels, keeping at least `min_inset` pixels from
    /// both edges.
    pub fn centered_column<R>(
        &mut self,
        max_width: f32,
        min_inset: f32,
        contents: impl FnOnce(&mut Frame<'_>) -> R,
    ) -> R {
        once(contents, |body| {
            self.imp.centered_column(max_width, min_inset, body)
        })
        .0
    }

    /// Paint a horizontal multi-stop gradient strip spanning the available
    /// width, `height` logical pixels tall.
    pub fn gradient_bar(&mut self, stops: &[Color], height: f32) {
        self.imp.gradient_bar(stops, height);
    }

    /// Paint a crisp 1px horizontal hairline across the available width in
    /// `color`.
    pub fn divider_line(&mut self, color: Color) {
        self.imp.divider_line(color);
    }

    /// Paint a cached RGBA image (`size = [width_px, height_px]`, `rgba.len() == width_px * height_px * 4`)
    /// cover-cropped into a `display_width × display_height` logical-pixel rectangle with `corner_radius`.
    pub fn image_rgba(
        &mut self,
        id: &str,
        size: [usize; 2],
        rgba: &[u8],
        display_width: f32,
        display_height: f32,
        corner_radius: f32,
    ) {
        self.imp
            .image_rgba(id, size, rgba, display_width, display_height, corner_radius);
    }

    /// Like [`Frame::region`], painting a cover-cropped cached RGBA image behind `contents`
    /// clipped to `style`'s corner radius. When `style.fill` is set, it is painted as a
    /// soft translucent wash (`alpha = 180` if opaque) or solid base beneath the image.
    pub fn image_region<R>(
        &mut self,
        id: &str,
        size: [usize; 2],
        rgba: &[u8],
        style: &RegionStyle,
        contents: impl FnOnce(&mut Frame<'_>) -> R,
    ) -> R {
        once(contents, |body| {
            self.imp.image_region(id, size, rgba, style, body)
        })
        .0
    }
}
