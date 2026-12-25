//! Shared deterministic scene for live parity, offscreen tests and screenshots.
use super::gfx::{
    App, Column, ColumnAlign, Frame, MarkdownOptions, ScrollOptions, TextAreaOptions, TextRole,
    TextStyle, Waker,
};

pub struct StatusPanel;
impl App for StatusPanel {
    fn frame(&mut self, f: &mut Frame<'_>) {
        f.status("Building · 12 compiles", TextRole::Accent);
        f.heading("98% cache hits");
        f.styled_label(
            "Last build: soldr · 12.4s · 142 of 145 cached",
            TextStyle {
                role: TextRole::Secondary,
                small: true,
                ..TextStyle::default()
            },
        );
        f.separator();
        f.grid(
            "summary",
            &[
                Column {
                    width: 140.0,
                    align: ColumnAlign::Left,
                },
                Column {
                    width: 180.0,
                    align: ColumnAlign::Right,
                },
            ],
            |grid| {
                grid.cell(|f| f.label("Cache"));
                grid.cell(|f| f.label("4.2 of 25 GiB"));
                grid.cell(|f| f.label("Distributed"));
                grid.cell(|f| {
                    f.styled_label(
                        "2 nodes · 10 of 28 slots",
                        TextStyle {
                            strong: true,
                            ..TextStyle::default()
                        },
                    )
                });
            },
        )
        .expect("valid fixed columns");
        f.progress(0.168, Some("Cache space used"));
        f.styled_label(
            "Hit rate, last 5 builds · 98% latest",
            TextStyle {
                role: TextRole::Secondary,
                small: true,
                ..TextStyle::default()
            },
        );
        f.sparkline(&[0.82, 0.94, 0.89, 0.96, 0.98], 36.0, TextRole::Accent);
        f.separator();
        f.horizontal(|f| {
            f.button("Open dashboard");
            f.with_tooltip("Wait for the current operation to finish.", |f| {
                f.enabled(false, |f| f.button("Restart daemon"))
            });
        });
    }
}

/// A model reply using every block [`Frame::markdown`] draws. It ends inside
/// an unterminated `**`, as a reply does while it streams.
pub const CHAT_REPLY: &str = "\
## Building with `soldr`

Run the build through **soldr** so the *pinned* toolchain and the cache are used \
([docs](https://example.com/soldr)):

```sh
soldr cargo build --release
```

1. Check the cache: `soldr cache stats`
2. Then compare:
   - cold builds
   - ~~guesses~~ measured warm builds

> Warm builds should be several times faster.

| Build | Time |
|-------|-----:|
| cold  | 94 s |
| warm  | 12 s |

---

That is **all for";

/// A chat window: a transcript that follows a streaming reply, a copy
/// button and a composer. `shown` is how much of [`CHAT_REPLY`] has arrived.
pub struct ChatPanel {
    pub draft: String,
    pub shown: usize,
    pub link: Option<String>,
    /// What a worker thread would call after appending to the reply.
    pub waker: Option<Waker>,
}

impl ChatPanel {
    pub fn new() -> Self {
        Self {
            draft: String::new(),
            shown: CHAT_REPLY.len(),
            link: None,
            waker: None,
        }
    }
}

impl App for ChatPanel {
    fn frame(&mut self, f: &mut Frame<'_>) {
        // A cross-thread repaint handle: a worker keeps a clone and wakes
        // the window whenever more of the reply has arrived.
        self.waker.get_or_insert_with(|| f.waker());
        let role = |f: &mut Frame<'_>, name: &str| {
            f.styled_label(
                name,
                TextStyle {
                    role: TextRole::Secondary,
                    small: true,
                    ..TextStyle::default()
                },
            );
        };
        let reply = &CHAT_REPLY[..self.shown.min(CHAT_REPLY.len())];
        let streaming = MarkdownOptions::new().streaming(true);
        let height = (f.available_height() - 76.0).max(80.0);
        // Sticky scroll: follows the reply unless the user scrolled up.
        let transcript = ScrollOptions::new("transcript", height).stick_to_bottom(true);
        let scrolled = f.scroll_with(&transcript, |f| {
            role(f, "You");
            f.markdown("How do I build this **quickly**?");
            role(f, "Assistant");
            // Rich text from markdown; a clicked link is reported, not opened.
            f.markdown_with(reply, &streaming).link
        });
        if scrolled.inner.is_some() {
            self.link = scrolled.inner;
        }
        f.separator();
        f.horizontal(|f| {
            if f.button("Copy reply") {
                // Explicit clipboard copy; Ctrl+C copies selected text.
                f.copy_text(reply);
            }
            let (text, tone) = if scrolled.at_bottom {
                ("Following the reply", TextRole::Success)
            } else {
                ("Scrolled up", TextRole::Warning)
            };
            f.status(text, tone);
        });
        let composer = TextAreaOptions::new()
            .placeholder("Message (Enter sends, Shift+Enter breaks the line)")
            .rows(1, 5)
            .submit_on_enter(true);
        if f.text_area_with(&mut self.draft, &composer).submitted {
            self.draft.clear();
        }
    }
}
