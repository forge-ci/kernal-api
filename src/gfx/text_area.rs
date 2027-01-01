//! Options for a multi-line text area; see [`Frame::text_area_with`].

use super::Frame;

/// How a [`Frame::text_area_with`] looks and what Enter does in it.
///
/// The default is a chat composer's starting point: the interface font, one
/// row that grows with its text without limit, no placeholder, and Enter
/// inserting a newline.
#[derive(Clone, Copy, Debug)]
pub struct TextAreaOptions<'a> {
    pub(crate) placeholder: &'a str,
    pub(crate) min_rows: usize,
    pub(crate) max_rows: Option<usize>,
    pub(crate) submit_on_enter: bool,
    pub(crate) monospace: bool,
    pub(crate) frameless: bool,
    pub(crate) desired_width: Option<f32>,
}

impl Default for TextAreaOptions<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> TextAreaOptions<'a> {
    /// The defaults described on the type.
    #[must_use]
    pub fn new() -> Self {
        Self {
            placeholder: "",
            min_rows: 1,
            max_rows: None,
            submit_on_enter: false,
            monospace: false,
            frameless: false,
            desired_width: None,
        }
    }

    /// Dimmed text shown while the area is empty.
    #[must_use]
    pub fn placeholder(mut self, placeholder: &'a str) -> Self {
        self.placeholder = placeholder;
        self
    }

    /// The area is `min` rows tall when its text is shorter, grows with the
    /// text up to `max` rows, and scrolls inside itself beyond that. `min`
    /// is at least 1 and `max` at least `min`.
    #[must_use]
    pub fn rows(mut self, min: usize, max: usize) -> Self {
        self.min_rows = min.max(1);
        self.max_rows = Some(max.max(self.min_rows));
        self
    }

    /// Enter submits instead of inserting a newline; Shift+Enter inserts
    /// the newline. See [`TextAreaOutput::submitted`].
    #[must_use]
    pub fn submit_on_enter(mut self, submit: bool) -> Self {
        self.submit_on_enter = submit;
        self
    }

    /// Use the monospace font, and let Tab indent instead of moving focus,
    /// as [`Frame::text_area`] does.
    #[must_use]
    pub fn monospace(mut self, monospace: bool) -> Self {
        self.monospace = monospace;
        self
    }

    /// Omit the default input box border/fill so the field blends into an
    /// enclosing custom region.
    #[must_use]
    pub fn frameless(mut self, frameless: bool) -> Self {
        self.frameless = frameless;
        self
    }

    /// Explicit width in logical pixels (defaults to filling available width).
    #[must_use]
    pub fn desired_width(mut self, width: f32) -> Self {
        self.desired_width = Some(width.max(24.0));
        self
    }
}

/// What happened in a [`Frame::text_area_with`] this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TextAreaOutput {
    /// The text was edited.
    pub changed: bool,
    /// Enter was pressed without Shift while the area had focus and
    /// [`TextAreaOptions::submit_on_enter`] was set. The text is left as it
    /// is, without a trailing newline: the app sends it and clears it (or
    /// ignores the press, for example while the text is blank).
    pub submitted: bool,
}

impl Frame<'_> {
    /// A multi-line text area bound to `value`, as wide as the space left,
    /// shaped by `options`. Like [`Frame::text_area`] it takes keyboard
    /// focus when nothing has it.
    ///
    /// ```no_run
    /// # use kernal_api::gfx::{Frame, TextAreaOptions};
    /// # fn composer(frame: &mut Frame<'_>, draft: &mut String) -> Option<String> {
    /// let options = TextAreaOptions::new()
    ///     .placeholder("Message")
    ///     .rows(1, 8)
    ///     .submit_on_enter(true);
    /// let sent = frame.text_area_with(draft, &options).submitted && !draft.trim().is_empty();
    /// sent.then(|| std::mem::take(draft))
    /// # }
    /// ```
    pub fn text_area_with(
        &mut self,
        value: &mut String,
        options: &TextAreaOptions<'_>,
    ) -> TextAreaOutput {
        let (changed, submitted) = self.imp.text_area_with(value, options);
        TextAreaOutput { changed, submitted }
    }
}
