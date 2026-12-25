//! egui layout for `Frame::markdown`.
//!
//! The rasterizer is CPU-only and every frame redraws the window, so a long
//! transcript must cost close to nothing while it sits still. Three things
//! keep it that way:
//!
//! - The text is cut into top-level pieces ([`markdown::chunks`]) and each
//!   piece is parsed once, keyed by its content. While a reply streams, only
//!   its last piece changes.
//! - A piece's laid-out text (its galleys) is kept with it, keyed by the
//!   width and style it was laid out for.
//! - A piece that is scrolled out of view is not drawn at all: its remembered
//!   size is allocated instead.
//!
//! Text is drawn as ordinary egui labels, so it is selectable and Ctrl+C
//! copies it. Each paragraph is one label; a click on it is mapped back to
//! the character under the pointer to find the link it hit.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

use super::markdown::{self, Block, Inline, Span};

/// Frames a piece survives without being drawn; a streamed piece is
/// replaced every frame, so this bounds what a stream leaves behind.
const KEEP_PASSES: u64 = 4;
/// Horizontal shift of the second glyph pass that emboldens text: egui's
/// default fonts have no bold face, and `styled_label` does the same.
const BOLD_SHIFT: f32 = 0.45;
/// Heading sizes relative to body text, levels 1 to 6.
const HEADING_SCALE: [f32; 6] = [1.6, 1.4, 1.2, 1.1, 1.0, 1.0];
/// Narrowest a table cell is wrapped to.
const MIN_CELL_WIDTH: f32 = 48.0;

/// One laid-out run of rich text.
#[derive(Clone)]
struct Piece {
    galley: Arc<egui::Galley>,
    /// The bold spans only, drawn again shifted by [`BOLD_SHIFT`].
    bold: Option<Arc<egui::Galley>>,
    /// Character ranges of the galley's text that are links.
    links: Arc<[(Range<usize>, Arc<str>)]>,
}

/// What a piece's layout depends on besides its text.
#[derive(Clone, Copy, PartialEq, Eq)]
struct LayoutKey {
    width: u32,
    look: u64,
}

struct Layout {
    key: LayoutKey,
    pieces: Vec<Piece>,
    size: egui::Vec2,
}

struct Entry {
    source: Box<str>,
    blocks: Arc<[Block]>,
    layout: Option<Arc<Layout>>,
    used: u64,
}

#[derive(Default)]
struct Cache {
    entries: HashMap<u64, Entry>,
    pass: u64,
}

impl Cache {
    /// The parsed blocks and last layout of `source`, parsing it on a miss.
    fn lookup(
        &mut self,
        key: u64,
        source: &str,
        open: bool,
        pass: u64,
    ) -> (Arc<[Block]>, Option<Arc<Layout>>) {
        if self.pass != pass {
            self.pass = pass;
            self.entries
                .retain(|_, entry| entry.used + KEEP_PASSES >= pass);
        }
        let entry = self
            .entries
            .entry(key)
            // A different text under the same hash is parsed again.
            .and_modify(|entry| {
                if &*entry.source != source {
                    *entry = Entry::parse(source, open, pass);
                }
            })
            .or_insert_with(|| Entry::parse(source, open, pass));
        entry.used = pass;
        (Arc::clone(&entry.blocks), entry.layout.clone())
    }
}

impl Entry {
    fn parse(source: &str, open: bool, pass: u64) -> Self {
        Self {
            source: source.into(),
            blocks: markdown::parse(source, open).into(),
            layout: None,
            used: pass,
        }
    }
}

fn cache(ctx: &egui::Context) -> Arc<Mutex<Cache>> {
    ctx.data_mut(|data| {
        data.get_temp_mut_or_default::<Arc<Mutex<Cache>>>(egui::Id::new("kernal-markdown"))
            .clone()
    })
}

/// The fonts and colours of this frame's style.
struct Look {
    body: egui::FontId,
    mono: egui::FontId,
    text: egui::Color32,
    weak: egui::Color32,
    link: egui::Color32,
    code_fill: egui::Color32,
    border: egui::Color32,
}

impl Look {
    fn of(ui: &egui::Ui) -> Self {
        let body = egui::TextStyle::Body.resolve(ui.style());
        let visuals = ui.visuals();
        Self {
            mono: egui::FontId::monospace(body.size * 0.92),
            body,
            text: visuals.text_color(),
            weak: visuals.weak_text_color(),
            link: visuals.hyperlink_color,
            code_fill: visuals.extreme_bg_color,
            border: visuals.widgets.noninteractive.bg_stroke.color,
        }
    }

    fn fingerprint(&self, ui: &egui::Ui) -> u64 {
        egui::Id::new((
            &self.body,
            self.text,
            self.weak,
            self.link,
            self.code_fill,
            ui.ctx().pixels_per_point().to_bits(),
        ))
        .value()
    }

    /// The format of one span at `size`; `overlay` builds the bold pass,
    /// where everything that is not bold is invisible.
    fn format(&self, span: &Span, size: f32, strong: bool, overlay: bool) -> egui::TextFormat {
        let style = span.style;
        let font_id = if style.code {
            egui::FontId::new(size * 0.92, self.mono.family.clone())
        } else {
            egui::FontId::new(size, self.body.family.clone())
        };
        let color = if style.link.is_some() {
            self.link
        } else {
            self.text
        };
        if overlay {
            let visible = strong || style.bold;
            return egui::TextFormat {
                font_id,
                color: if visible {
                    color
                } else {
                    egui::Color32::TRANSPARENT
                },
                italics: style.italic,
                ..egui::TextFormat::default()
            };
        }
        let line = |on: bool| {
            if on {
                egui::Stroke::new(1.0_f32, color)
            } else {
                egui::Stroke::NONE
            }
        };
        egui::TextFormat {
            font_id,
            color,
            background: if style.code {
                self.code_fill
            } else {
                egui::Color32::TRANSPARENT
            },
            italics: style.italic,
            underline: line(style.link.is_some()),
            strikethrough: line(style.strike),
            ..egui::TextFormat::default()
        }
    }
}

/// Draws the blocks of one piece, reusing its cached galleys in order.
struct Painter<'a> {
    look: &'a Look,
    /// Galleys in drawing order: reused up to `next`, appended past it.
    pieces: Vec<Piece>,
    next: usize,
    clicked: Option<String>,
}

impl Painter<'_> {
    fn blocks(&mut self, ui: &mut egui::Ui, blocks: &[Block]) {
        for block in blocks {
            self.block(ui, block);
        }
    }

    fn block(&mut self, ui: &mut egui::Ui, block: &Block) {
        match block {
            Block::Paragraph(text) => {
                let width = ui.available_width();
                self.rich(ui, text, self.look.body.size, false, width);
            }
            Block::Heading { level, text } => {
                let scale = HEADING_SCALE[usize::from((*level).clamp(1, 6) - 1)];
                let width = ui.available_width();
                self.rich(ui, text, self.look.body.size * scale, true, width);
            }
            Block::Code { lang, text } => self.code(ui, lang, text),
            Block::List { ordered, items } => self.list(ui, *ordered, items),
            Block::Quote(inner) => self.quote(ui, inner),
            Block::Rule => {
                ui.separator();
            }
            Block::Table { head, rows } => self.table(ui, head, rows),
        }
    }

    /// The next piece: the cached one, or `build`'s on a first layout.
    fn piece(&mut self, build: impl FnOnce() -> Piece) -> Piece {
        if self.next == self.pieces.len() {
            self.pieces.push(build());
        }
        let piece = self.pieces[self.next].clone();
        self.next += 1;
        piece
    }

    /// Draw one run of rich text as a selectable label, wrapped to `width`.
    fn rich(&mut self, ui: &mut egui::Ui, text: &Inline, size: f32, strong: bool, width: f32) {
        let look = self.look;
        let piece = self.piece(|| layout_rich(ui, look, text, size, strong, width));
        self.show(ui, &piece);
    }

    fn show(&mut self, ui: &mut egui::Ui, piece: &Piece) {
        let response = ui.add(egui::Label::new(Arc::clone(&piece.galley)));
        if !ui.is_rect_visible(response.rect) {
            return;
        }
        if let Some(bold) = &piece.bold {
            let at = response.rect.min + egui::vec2(BOLD_SHIFT, 0.0);
            ui.painter()
                .galley(at, Arc::clone(bold), egui::Color32::TRANSPARENT);
        }
        if piece.links.is_empty() || !response.clicked() {
            return;
        }
        let hit = response
            .interact_pointer_pos()
            .and_then(|pointer| char_at(&piece.galley, pointer - response.rect.min));
        let target = hit.and_then(|index| {
            piece
                .links
                .iter()
                .find(|(range, target)| range.contains(&index) && !target.is_empty())
        });
        if let Some((_, target)) = target {
            self.clicked = Some(target.to_string());
        }
    }

    fn code(&mut self, ui: &mut egui::Ui, lang: &str, text: &str) {
        let look = self.look;
        egui::Frame::NONE
            .fill(look.code_fill)
            .stroke(egui::Stroke::new(1.0_f32, look.border))
            .corner_radius(egui::CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    let name = if lang.is_empty() { "code" } else { lang };
                    let name = egui::RichText::new(name).small().color(look.weak);
                    ui.add(egui::Label::new(name).selectable(false));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Copy").clicked() {
                            ui.ctx().copy_text(text.to_owned());
                        }
                    });
                });
                let width = ui.available_width();
                let piece = self.piece(|| layout_code(ui, look, text, width));
                self.show(ui, &piece);
            });
    }

    fn list(&mut self, ui: &mut egui::Ui, ordered: Option<u64>, items: &[Vec<Block>]) {
        let look = self.look;
        let count = u64::try_from(items.len()).unwrap_or(u64::MAX);
        let marker = |index: u64| match ordered {
            Some(start) => format!("{}.", start.saturating_add(index)),
            None => "\u{2022}".to_owned(),
        };
        // Wide enough for the last (longest) number, so items line up.
        let widest = marker(count.saturating_sub(1));
        let (marker_width, row_height) = ui.fonts_mut(|fonts| {
            let galley =
                fonts.layout_no_wrap(widest, look.body.clone(), egui::Color32::PLACEHOLDER);
            (galley.size().x, fonts.row_height(&look.body))
        });
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = super::list_spacing(ui.spacing().item_spacing.y);
            for (index, item) in (0..).zip(items) {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = look.body.size * 0.4;
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(marker_width, row_height),
                        egui::Sense::hover(),
                    );
                    if ui.is_rect_visible(rect) {
                        ui.painter().text(
                            rect.right_top(),
                            egui::Align2::RIGHT_TOP,
                            marker(index),
                            look.body.clone(),
                            look.weak,
                        );
                    }
                    ui.vertical(|ui| self.blocks(ui, item));
                });
            }
        });
    }

    fn quote(&mut self, ui: &mut egui::Ui, inner: &[Block]) {
        let margin = egui::Margin {
            left: 12,
            ..egui::Margin::ZERO
        };
        let rect = egui::Frame::NONE
            .inner_margin(margin)
            .show(ui, |ui| self.blocks(ui, inner))
            .response
            .rect;
        if ui.is_rect_visible(rect) {
            let bar = egui::Rect::from_min_max(
                rect.left_top(),
                egui::pos2(rect.left() + 3.0, rect.bottom()),
            );
            ui.painter().rect_filled(bar, 1.5, self.look.weak);
        }
    }

    fn table(&mut self, ui: &mut egui::Ui, head: &[Inline], rows: &[Vec<Inline>]) {
        let size = self.look.body.size;
        let spacing = egui::vec2(size, size * 0.4);
        let columns = head.len().max(1);
        #[allow(clippy::cast_precision_loss, reason = "at most MAX_TABLE_COLUMNS")]
        let width = (ui.available_width() / columns as f32 - spacing.x).max(MIN_CELL_WIDTH);
        egui::Grid::new(("markdown-table", self.next))
            .striped(true)
            .spacing(spacing)
            .show(ui, |ui| {
                for cell in head {
                    self.rich(ui, cell, size, true, width);
                }
                ui.end_row();
                for row in rows {
                    for cell in row {
                        self.rich(ui, cell, size, false, width);
                    }
                    ui.end_row();
                }
            });
    }
}

fn layout_rich(
    ui: &egui::Ui,
    look: &Look,
    text: &Inline,
    size: f32,
    strong: bool,
    width: f32,
) -> Piece {
    let job = |overlay: bool| {
        let mut job = egui::text::LayoutJob::default();
        job.wrap.max_width = width;
        for span in &text.spans {
            job.append(&span.text, 0.0, look.format(span, size, strong, overlay));
        }
        job
    };
    let mut links = Vec::new();
    let mut at = 0;
    for span in &text.spans {
        let end = at + span.text.chars().count();
        let target = span
            .style
            .link
            .and_then(|link| text.links.get(usize::from(link)));
        if let Some(target) = target {
            links.push((at..end, Arc::from(target.as_str())));
        }
        at = end;
    }
    let bold = strong || text.spans.iter().any(|span| span.style.bold);
    ui.fonts_mut(|fonts| Piece {
        galley: fonts.layout_job(job(false)),
        bold: bold.then(|| fonts.layout_job(job(true))),
        links: links.into(),
    })
}

fn layout_code(ui: &egui::Ui, look: &Look, text: &str, width: f32) -> Piece {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = width;
    let format = egui::TextFormat {
        font_id: look.mono.clone(),
        color: look.text,
        ..egui::TextFormat::default()
    };
    job.append(text, 0.0, format);
    Piece {
        galley: ui.fonts_mut(|fonts| fonts.layout_job(job)),
        bold: None,
        links: Arc::from([]),
    }
}

/// Index of the character drawn at `pos` (relative to the galley), if any.
fn char_at(galley: &egui::Galley, pos: egui::Vec2) -> Option<usize> {
    let mut before = 0;
    for placed in &galley.rows {
        if placed.rect().contains(pos.to_pos2()) {
            let x = pos.x - placed.pos.x;
            return placed
                .row
                .glyphs
                .iter()
                .position(|glyph| (glyph.pos.x..glyph.pos.x + glyph.advance_width).contains(&x))
                .map(|column| before + column);
        }
        before += placed.row.glyphs.len() + usize::from(placed.ends_with_newline);
    }
    None
}

/// Draw `text` as markdown and return the target of a link clicked this
/// frame. `streaming` reads the last block as still growing.
pub(super) fn show(ui: &mut egui::Ui, text: &str, streaming: bool) -> Option<String> {
    let look = Look::of(ui);
    let fingerprint = look.fingerprint(ui);
    let cache = cache(ui.ctx());
    let pass = ui.ctx().cumulative_pass_nr();
    let chunks = markdown::chunks(text);
    let last = chunks.len().saturating_sub(1);
    let mut clicked = None;
    ui.vertical(|ui| {
        for (index, chunk) in chunks.into_iter().enumerate() {
            let open = streaming && index == last;
            let key = egui::Id::new((chunk, open)).value();
            let (blocks, layout) = cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .lookup(key, chunk, open, pass);
            let layout_key = LayoutKey {
                width: ui.available_width().to_bits(),
                look: fingerprint,
            };
            let layout = layout.filter(|layout| layout.key == layout_key);
            // One child scope per piece, drawn or skipped, so the widgets
            // after it keep their ids while it scrolls in and out of view.
            let drawn = ui
                .push_id(index, |ui| {
                    show_chunk(ui, &look, &blocks, layout.as_deref(), layout_key)
                })
                .inner;
            let Some((fresh, link)) = drawn else {
                continue;
            };
            clicked = clicked.take().or(link);
            if let Some(fresh) = fresh {
                let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(entry) = cache.entries.get_mut(&key) {
                    entry.layout = Some(Arc::new(fresh));
                }
            }
        }
    });
    clicked
}

/// Draw one piece, or only reserve its space when it is out of view.
/// Returns `None` when skipped, else a layout to remember (when this draw
/// built or re-measured one) and the link clicked.
fn show_chunk(
    ui: &mut egui::Ui,
    look: &Look,
    blocks: &[Block],
    cached: Option<&Layout>,
    key: LayoutKey,
) -> Option<(Option<Layout>, Option<String>)> {
    if let Some(layout) = cached {
        let rect = egui::Rect::from_min_size(ui.cursor().min, layout.size);
        if !ui.is_rect_visible(rect) {
            ui.allocate_space(layout.size);
            return None;
        }
    }
    #[cfg(test)]
    tests::DRAWN.with(|drawn| drawn.set(drawn.get() + 1));
    let mut painter = Painter {
        look,
        pieces: cached
            .map(|layout| layout.pieces.clone())
            .unwrap_or_default(),
        next: 0,
        clicked: None,
    };
    painter.blocks(ui, blocks);
    let size = ui.min_rect().size();
    let unchanged = cached.is_some_and(|layout| layout.size == size);
    let fresh = (!unchanged).then(|| Layout {
        key,
        pieces: painter.pieces,
        size,
    });
    Some((fresh, painter.clicked))
}

#[cfg(test)]
mod tests {
    use super::super::tests::click;
    use super::*;

    thread_local! {
        /// Pieces actually drawn (not skipped as out of view) on this thread.
        pub(super) static DRAWN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    const DOC: &str = "# Title\n\nSome **bold** text with `code` and a [link](https://example.com/docs).\n\n- one\n- two\n\n```rust\nfn main() {}\n```\n\n> quoted\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n---\n\nlast paragraph";

    /// One headless 400x300 frame over `events`, keeping what it drew.
    fn run(
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        mut body: impl FnMut(&mut crate::gfx::Frame<'_>),
    ) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            events,
            ..egui::RawInput::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let mut shared = super::super::Shared::new(Vec::new());
            let mut frame = crate::gfx::Frame {
                imp: super::super::FrameImp {
                    ui,
                    shared: &mut shared,
                },
            };
            body(&mut frame);
        });
        output.textures_delta.clear();
        output
    }

    /// Every text drawn by a frame, with the galley and where it was put.
    fn texts(output: &egui::FullOutput) -> Vec<(egui::Pos2, Arc<egui::Galley>)> {
        fn collect(shape: &egui::Shape, out: &mut Vec<(egui::Pos2, Arc<egui::Galley>)>) {
            match shape {
                egui::Shape::Text(text) => out.push((text.pos, Arc::clone(&text.galley))),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut out);
        }
        out
    }

    fn drawn_text(output: &egui::FullOutput) -> String {
        texts(output)
            .iter()
            .map(|(_, galley)| format!("{}\n", galley.job.text))
            .collect()
    }

    /// Centre of character `index` of the drawn text that is exactly `text`.
    fn char_center(output: &egui::FullOutput, text: &str, index: usize) -> egui::Pos2 {
        let (pos, galley) = texts(output)
            .into_iter()
            .find(|(_, galley)| galley.job.text == text)
            .unwrap_or_else(|| panic!("{text:?} was not drawn"));
        let row = &galley.rows[0];
        let glyph = &row.row.glyphs[index];
        pos + row.pos.to_vec2()
            + egui::vec2(
                glyph.pos.x + glyph.advance_width / 2.0,
                row.row.size.y / 2.0,
            )
    }

    fn cached_entries(ctx: &egui::Context) -> usize {
        cache(ctx).lock().expect("markdown cache").entries.len()
    }

    #[test]
    fn markdown_draws_every_block_as_text_without_its_markers() {
        let ctx = egui::Context::default();
        let mut text = String::new();
        for _ in 0..2 {
            text = drawn_text(&run(&ctx, Vec::new(), |f| {
                f.markdown(DOC);
            }));
        }
        for expected in [
            "Title",
            "Some bold text with code and a link.",
            "one",
            "two",
            "fn main() {}",
            "rust",
            "Copy",
            "quoted",
            "last paragraph",
            "\u{2022}",
        ] {
            assert!(
                text.contains(expected),
                "{expected:?} missing from {text:?}"
            );
        }
        for marker in ["**", "```", "](", "# Title", "|---"] {
            assert!(!text.contains(marker), "{marker:?} drawn in {text:?}");
        }
    }

    #[test]
    fn a_streaming_reply_reparses_only_its_last_piece() {
        let ctx = egui::Context::default();
        let settled = "# Done\n\nFirst paragraph.\n\nSecond paragraph.\n\n";
        let stream = "A reply that **streams in";
        let parsed = |key: &str| {
            let cache = cache(&ctx);
            let cache = cache.lock().expect("markdown cache");
            cache
                .entries
                .values()
                .find(|entry| &*entry.source == key)
                .map(|entry| Arc::as_ptr(&entry.blocks).cast::<()>() as usize)
        };
        let options = crate::gfx::MarkdownOptions::new().streaming(true);
        let mut first = None;
        for end in 1..=stream.len() {
            let text = format!("{settled}{}", &stream[..end]);
            run(&ctx, Vec::new(), |f| {
                f.markdown_with(&text, &options);
            });
            let now = parsed("First paragraph.").expect("the settled piece is cached");
            assert_eq!(*first.get_or_insert(now), now, "re-parsed at {end}");
        }
        // The finished pieces, plus the latest few states of the stream.
        let entries = cached_entries(&ctx);
        assert!((4..=8).contains(&entries), "{entries} cached pieces");

        // A transcript that is no longer drawn is forgotten.
        for _ in 0..8 {
            run(&ctx, Vec::new(), |f| {
                f.markdown("x");
            });
        }
        assert_eq!(cached_entries(&ctx), 1);
    }

    #[test]
    fn a_streamed_fence_and_emphasis_never_show_their_markers() {
        let ctx = egui::Context::default();
        let doc = "Intro **bold** done.\n\n```python\nprint('hi')\n```\n\nTail with *emphasis* and `code`.";
        let options = crate::gfx::MarkdownOptions::new().streaming(true);
        for (end, _) in doc.char_indices().chain([(doc.len(), ' ')]) {
            let text = drawn_text(&run(&ctx, Vec::new(), |f| {
                f.markdown_with(&doc[..end], &options);
            }));
            for marker in ["```", "**"] {
                assert!(!text.contains(marker), "{marker} drawn at {end}: {text:?}");
            }
        }
    }

    #[test]
    fn a_piece_scrolled_out_of_view_is_skipped_but_keeps_its_height() {
        let ctx = egui::Context::default();
        let doc: String = (0..60)
            .map(|index| format!("Paragraph number {index} of the transcript.\n\n"))
            .collect();
        let draw = || {
            DRAWN.with(|drawn| drawn.set(0));
            let mut height = 0.0;
            let output = run(&ctx, Vec::new(), |f| {
                let options = crate::gfx::ScrollOptions::new("transcript", 120.0);
                height = f.scroll_with(&options, |f| f.markdown(&doc)).content_height;
            });
            (
                drawn_text(&output),
                height,
                DRAWN.with(std::cell::Cell::get),
            )
        };
        let (_, first_height, first_drawn) = draw();
        assert_eq!(first_drawn, 60, "every piece is measured once");
        let (text, height, drawn) = draw();
        assert!(text.contains("number 0 of"), "{text:?}");
        assert!(
            (3..20).contains(&drawn),
            "{drawn} of 60 pieces drawn in 120 px"
        );
        assert!(first_height > 1000.0, "{first_height}");
        assert!(
            (first_height - height).abs() < 0.5,
            "skipping changed the content height: {first_height} vs {height}"
        );
    }

    #[test]
    fn clicking_a_link_reports_its_target_and_clicking_text_does_not() {
        let ctx = egui::Context::default();
        let doc = "[docs](https://example.com/docs) and plain text";
        let mut reported = Vec::new();
        let mut draw = |events| {
            run(&ctx, events, |f| {
                reported.push(f.markdown(doc).link);
            })
        };
        let first = draw(Vec::new());
        let on_link = char_center(&first, "docs and plain text", 1);
        let on_text = char_center(&first, "docs and plain text", 12);
        for target in [on_text, on_link] {
            draw(vec![egui::Event::PointerMoved(target)]);
            draw(vec![click(target, true)]);
            draw(vec![click(target, false)]);
            draw(Vec::new());
        }
        let links: Vec<&str> = reported.iter().flatten().map(String::as_str).collect();
        assert_eq!(links, ["https://example.com/docs"], "{reported:?}");
        let clicked_at = reported.iter().position(Option::is_some).expect("a click");
        assert!(clicked_at > 5, "the click on plain text reported nothing");
    }

    #[test]
    fn the_code_copy_button_copies_the_block_text() {
        let ctx = egui::Context::default();
        let draw = |events| {
            run(&ctx, events, |f| {
                f.markdown("```sh\necho hi\n```");
            })
        };
        let target = char_center(&draw(Vec::new()), "Copy", 1);
        assert!(target.x > 200.0, "the button sits at the right: {target:?}");
        draw(vec![egui::Event::PointerMoved(target)]);
        draw(vec![click(target, true)]);
        let commands = draw(vec![click(target, false)]).platform_output.commands;
        assert!(
            commands.contains(&egui::OutputCommand::CopyText("echo hi".to_owned())),
            "{commands:?}"
        );
    }

    #[test]
    fn char_at_maps_a_point_to_the_character_under_it() {
        let ctx = egui::Context::default();
        let mut hits = Vec::new();
        run(&ctx, Vec::new(), |f| {
            let ui = &mut *f.imp.ui;
            let text = Inline {
                spans: vec![Span {
                    text: "ab\ncd".to_owned(),
                    style: markdown::Style::default(),
                }],
                links: Vec::new(),
            };
            let piece = layout_rich(ui, &Look::of(ui), &text, 14.0, false, 400.0);
            let row = piece.galley.rows[0].row.size.y;
            let glyph = piece.galley.rows[0].row.glyphs[0].advance_width;
            hits = vec![
                char_at(&piece.galley, egui::vec2(glyph * 0.5, row * 0.5)),
                char_at(&piece.galley, egui::vec2(glyph * 1.5, row * 0.5)),
                char_at(&piece.galley, egui::vec2(glyph * 0.5, row * 1.5)),
                char_at(&piece.galley, egui::vec2(glyph * 20.0, row * 0.5)),
                char_at(&piece.galley, egui::vec2(glyph * 0.5, row * 9.0)),
            ];
        });
        assert_eq!(hits, [Some(0), Some(1), Some(3), None, None]);
    }
}
