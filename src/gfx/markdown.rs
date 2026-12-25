//! Rich text from markdown; see [`Frame::markdown`].

use super::Frame;

/// How [`Frame::markdown_with`] reads its text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[must_use]
pub struct MarkdownOptions {
    pub(crate) streaming: bool,
}

impl MarkdownOptions {
    /// Complete text, read as written.
    pub fn new() -> Self {
        Self::default()
    }

    /// The text is still being produced (a model reply arriving token by
    /// token). Its last block is then read leniently so that it does not
    /// reflow as markers arrive: an unterminated code fence is already a
    /// code block, unterminated `**emphasis` or `` `code `` styles the rest
    /// of the block instead of showing its marker, and a link whose target
    /// is incomplete shows its text. Pass `false` (the default) once the
    /// text is final, so a lone trailing `*` is drawn as written.
    pub fn streaming(mut self, streaming: bool) -> Self {
        self.streaming = streaming;
        self
    }
}

/// What one frame of [`Frame::markdown`] reported.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct MarkdownOutput {
    /// The target of the link the user clicked this frame, exactly as
    /// written in the text. Nothing is opened: the text is untrusted, so
    /// the app decides (check the scheme, then for example
    /// `app_catalog::open_uri`).
    pub link: Option<String>,
}

impl Frame<'_> {
    /// Draw `text` as markdown, as wide as the layout: paragraphs, `#`
    /// headings, **bold**, *italic*, ~~strikethrough~~, `inline code`,
    /// fenced code blocks (monospace, with a Copy button), bullet and
    /// numbered lists (nested), block quotes, links (inline, `<autolinks>`
    /// and bare `http(s)://` addresses), horizontal rules and pipe tables.
    /// Anything else (HTML, reference links, footnotes, setext headings,
    /// indented code) is drawn as plain text; images are drawn as a link
    /// with their alt text.
    ///
    /// The text is selectable and Ctrl+C (Cmd+C on macOS) copies the
    /// selection. A clicked link is reported in [`MarkdownOutput::link`].
    ///
    /// Call it every frame with the same text: the parsed and laid-out form
    /// is cached by content, block by block, and blocks scrolled out of
    /// view inside [`Frame::scroll`] cost almost nothing. Malformed or
    /// truncated markdown never panics.
    pub fn markdown(&mut self, text: &str) -> MarkdownOutput {
        self.markdown_with(text, &MarkdownOptions::new())
    }

    /// [`Frame::markdown`] with [`MarkdownOptions`], for text that is still
    /// streaming in.
    pub fn markdown_with(&mut self, text: &str, options: &MarkdownOptions) -> MarkdownOutput {
        MarkdownOutput {
            link: self.imp.markdown(text, *options),
        }
    }
}
