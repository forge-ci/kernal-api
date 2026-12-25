//! Scroll regions an app can steer; see [`Frame::scroll_with`].

use super::Frame;

/// How a [`Frame::scroll_with`] region behaves.
///
/// ```
/// # use kernal_api::gfx::ScrollOptions;
/// let transcript = ScrollOptions::new("transcript", 420.0).stick_to_bottom(true);
/// # let _ = transcript;
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
#[must_use]
pub struct ScrollOptions<'a> {
    pub(crate) id: &'a str,
    pub(crate) height: f32,
    pub(crate) stick_to_bottom: bool,
    pub(crate) scroll_to_bottom: bool,
}

impl<'a> ScrollOptions<'a> {
    /// A vertically scrolling region `height` logical pixels tall, as wide
    /// as the layout. `id` names the region: its scroll position follows
    /// the id across frames, so it must be unique within the current layout
    /// and stay the same while widgets above the region come and go.
    pub fn new(id: &'a str, height: f32) -> Self {
        Self {
            id,
            height,
            stick_to_bottom: false,
            scroll_to_bottom: false,
        }
    }

    /// A region as tall as the space its layout has left when it is drawn,
    /// so nothing is measured by the caller. Draw it last: declare the
    /// strips around it first ([`Frame::pane`]), then the region fills what
    /// remains, and inside a pane it fills the pane. `id` as in
    /// [`ScrollOptions::new`].
    pub fn fill(id: &'a str) -> Self {
        Self::new(id, f32::INFINITY)
    }

    /// Follow new content: the region starts at its bottom and stays there
    /// as the content grows, until the user scrolls up. Scrolling back to
    /// the bottom (or [`ScrollOptions::scroll_to_bottom`]) resumes following.
    pub fn stick_to_bottom(mut self, stick: bool) -> Self {
        self.stick_to_bottom = stick;
        self
    }

    /// Jump to the bottom this frame, without animation (a "jump to latest"
    /// button, or the frame the user sends a message). Pass `true` only on
    /// the frames that ask for it: holding it pins the region to the bottom.
    pub fn scroll_to_bottom(mut self, jump: bool) -> Self {
        self.scroll_to_bottom = jump;
        self
    }
}

/// What one frame of a [`Frame::scroll_with`] region reported.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct Scrolled<R> {
    /// What the contents closure returned.
    pub inner: R,
    /// The region shows the end of its content (or the content fits), so a
    /// "jump to latest" affordance has nothing to offer.
    pub at_bottom: bool,
    /// Logical pixels of content scrolled off the top.
    pub offset: f32,
    /// Height of the content in logical pixels, as laid out this frame.
    pub content_height: f32,
}

/// The backend's measurements for one scroll region.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ScrollMetrics {
    pub(crate) offset: f32,
    pub(crate) content_height: f32,
    pub(crate) viewport_height: f32,
}

impl ScrollMetrics {
    /// Within a pixel of the end, so sub-pixel layout does not flip it.
    pub(crate) fn at_bottom(self) -> bool {
        self.offset + self.viewport_height >= self.content_height - 1.0
    }
}

impl Frame<'_> {
    /// A vertically scrolling region with a stable identity and optional
    /// stick-to-bottom, for transcripts and logs. Like [`Frame::scroll`],
    /// content taller than the region is clipped and scrolls with the wheel
    /// or the scroll bar; dragging the content does not scroll, so text in
    /// it can be selected by dragging.
    pub fn scroll_with<R>(
        &mut self,
        options: &ScrollOptions<'_>,
        contents: impl FnOnce(&mut Frame<'_>) -> R,
    ) -> Scrolled<R> {
        let mut contents = Some(contents);
        let mut result = None;
        let metrics = self.imp.scroll_with(*options, &mut |imp| {
            if let Some(contents) = contents.take() {
                result = Some(contents(&mut Frame { imp }));
            }
        });
        match result {
            Some(inner) => Scrolled {
                inner,
                at_bottom: metrics.at_bottom(),
                offset: metrics.offset,
                content_height: metrics.content_height,
            },
            None => unreachable!("the backend runs the scroll body exactly once"),
        }
    }

    /// A [`Frame::scroll_with`] region over `rows` rows that are all
    /// `row_height` logical pixels tall, laying out only the rows in view:
    /// `row` is called with the index of each one, top to bottom. The cost
    /// of a frame follows the height of the region, not the length of the
    /// list, so it suits session lists and logs of any size.
    ///
    /// Each row gets a box exactly `row_height` tall and as wide as the
    /// region; content taller than that overlaps the next row. Measure a
    /// row once with [`Frame::tracked`] rather than guessing its height.
    /// The gap between rows is the theme spacing. Rows out of view are not
    /// drawn, so a row cannot scroll itself into view when it becomes
    /// selected, and [`Harness::find_text`](super::Harness::find_text) does
    /// not find them. Rows of differing heights (a transcript) belong in
    /// [`Frame::scroll_with`].
    ///
    /// ```no_run
    /// # use kernal_api::gfx::{Frame, ScrollOptions};
    /// # fn ui(frame: &mut Frame<'_>, titles: &[String], selected: &mut usize) {
    /// frame.scroll_rows(&ScrollOptions::fill("sessions"), 26.0, titles.len(), |frame, index| {
    ///     if frame.selectable_row(&titles[index], index == *selected) {
    ///         *selected = index;
    ///     }
    /// });
    /// # }
    /// ```
    pub fn scroll_rows(
        &mut self,
        options: &ScrollOptions<'_>,
        row_height: f32,
        rows: usize,
        mut row: impl FnMut(&mut Frame<'_>, usize),
    ) -> Scrolled<()> {
        let metrics = self
            .imp
            .scroll_rows(*options, row_height, rows, &mut |imp, index| {
                row(&mut Frame { imp }, index);
            });
        Scrolled {
            inner: (),
            at_bottom: metrics.at_bottom(),
            offset: metrics.offset,
            content_height: metrics.content_height,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ScrollMetrics;

    #[test]
    fn at_bottom_tolerates_a_pixel_and_content_that_fits() {
        let metrics = |offset, content_height| ScrollMetrics {
            offset,
            content_height,
            viewport_height: 100.0,
        };
        assert!(metrics(0.0, 40.0).at_bottom(), "content fits");
        assert!(metrics(200.0, 300.0).at_bottom());
        assert!(metrics(199.5, 300.0).at_bottom(), "sub-pixel layout");
        assert!(!metrics(150.0, 300.0).at_bottom());
    }
}
