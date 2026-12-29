//! A small in-tree parser for the CommonMark subset `Frame::markdown` draws.
//!
//! It exists for model output: paragraphs, ATX headings, emphasis, inline
//! code, fenced code, bullet and numbered lists, block quotes, links, rules
//! and pipe tables. Setext headings, indented code, reference links, HTML
//! and footnotes are read as plain text. Nothing here names egui: the
//! parser turns text into [`Block`]s and `markdown_view` lays them out.
//!
//! Two properties matter more than completeness:
//!
//! - **Streaming.** The text grows a token at a time, so the last block is
//!   usually unfinished. With `open` set, an unterminated fence is a code
//!   block, and unterminated emphasis or inline code styles the rest of its
//!   block instead of showing its markers, so a reply does not reflow each
//!   time a marker is closed.
//! - **Bounded work.** Every scan is linear in the input or capped, since
//!   the input is untrusted text re-parsed while it streams.

/// How one run of inline text is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools, reason = "one flag per text attribute")]
pub(super) struct Style {
    pub(super) bold: bool,
    pub(super) italic: bool,
    pub(super) code: bool,
    pub(super) strike: bool,
    /// Index into [`Inline::links`].
    pub(super) link: Option<u16>,
}

/// A run of text in one style.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Span {
    pub(super) text: String,
    pub(super) style: Style,
}

/// The rich text of one paragraph, heading or table cell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Inline {
    pub(super) spans: Vec<Span>,
    /// Link targets; empty while a streamed link's target is incomplete.
    pub(super) links: Vec<String>,
}

impl Inline {
    #[cfg(test)]
    pub(super) fn plain(&self) -> String {
        self.spans.iter().map(|span| span.text.as_str()).collect()
    }
}

/// One block of a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Block {
    Paragraph(Inline),
    Heading {
        level: u8,
        text: Inline,
    },
    Code {
        lang: String,
        text: String,
    },
    List {
        /// The first item's number for a numbered list.
        ordered: Option<u64>,
        items: Vec<Vec<Block>>,
    },
    Quote(Vec<Block>),
    Rule,
    Table {
        head: Vec<Inline>,
        rows: Vec<Vec<Inline>>,
    },
}

/// Containers nested deeper than this are read as paragraphs.
const MAX_DEPTH: u8 = 12;
/// Longest link text searched for its closing bracket.
const MAX_LINK_TEXT: usize = 1_000;
/// Longest link target read; a longer one leaves the link as plain text.
const MAX_LINK_TARGET: usize = 2_000;
/// How many tokens back a closing emphasis marker looks for its opener.
const MAX_EMPHASIS_SPAN: usize = 1_024;
/// A wider pipe table is read as a paragraph.
const MAX_TABLE_COLUMNS: usize = 64;

/// Split a document into top-level pieces that parse independently, so a
/// caller can cache each by content: only the piece being streamed changes.
/// A piece ends at a blank line followed by an unindented line, outside a
/// fenced code block. Pieces carry no trailing whitespace.
pub(super) fn chunks(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut pos = 0;
    let mut fence: Option<Fence> = None;
    let mut after_blank = false;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let blank = body.trim().is_empty();
        if let Some(open) = fence {
            if open.closes(body) {
                fence = None;
            }
        } else {
            if after_blank && !blank && !body.starts_with([' ', '\t']) {
                push_chunk(&mut out, &text[start..pos]);
                start = pos;
            }
            fence = Fence::opening(body).map(|(fence, _)| fence);
        }
        after_blank = fence.is_none() && blank;
        pos += line.len();
    }
    push_chunk(&mut out, &text[start..]);
    out
}

fn push_chunk<'a>(out: &mut Vec<&'a str>, chunk: &'a str) {
    let chunk = chunk.trim_end();
    if !chunk.trim_start().is_empty() {
        out.push(chunk);
    }
}

/// Parse one piece from [`chunks`] (or a whole document). `open` says the
/// text may still be growing, which makes unterminated constructs in the
/// last block lenient; see the module documentation.
pub(super) fn parse(text: &str, open: bool) -> Vec<Block> {
    let lines: Vec<&str> = text.lines().collect();
    blocks(&lines, open, 0)
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// Leading whitespace of `line` as (columns, bytes); a tab is four columns.
fn indent_of(line: &str) -> (usize, usize) {
    let mut columns = 0;
    for (bytes, byte) in line.bytes().enumerate() {
        match byte {
            b' ' => columns += 1,
            b'\t' => columns += 4,
            _ => return (columns, bytes),
        }
    }
    (columns, line.len())
}

/// `line` without up to `columns` columns of leading whitespace.
fn strip_indent(line: &str, columns: usize) -> &str {
    let mut seen = 0;
    for (bytes, byte) in line.bytes().enumerate() {
        let width = match byte {
            b' ' => 1,
            b'\t' => 4,
            _ => return &line[bytes..],
        };
        if seen + width > columns {
            return &line[bytes..];
        }
        seen += width;
    }
    ""
}

/// The delimiter line of a fenced code block.
#[derive(Clone, Copy, Debug)]
struct Fence {
    mark: u8,
    len: usize,
    indent: usize,
}

impl Fence {
    /// The fence `line` opens, with its info string.
    fn opening(line: &str) -> Option<(Self, &str)> {
        let (indent, bytes) = indent_of(line);
        let rest = &line[bytes..];
        let mark = *rest.as_bytes().first()?;
        if indent > 3 || !(mark == b'`' || mark == b'~') {
            return None;
        }
        let len = rest.bytes().take_while(|byte| *byte == mark).count();
        let info = rest[len..].trim();
        if len < 3 || (mark == b'`' && info.contains('`')) {
            return None;
        }
        Some((Self { mark, len, indent }, info))
    }

    fn closes(self, line: &str) -> bool {
        let (indent, bytes) = indent_of(line);
        let rest = &line[bytes..];
        let len = rest.bytes().take_while(|byte| *byte == self.mark).count();
        indent <= 3 && len >= self.len && rest[len..].trim().is_empty()
    }
}

/// A block as found by the line scanner, before its text is parsed.
enum Raw<'a> {
    Paragraph(Vec<&'a str>),
    Heading(u8, &'a str),
    Code {
        lang: &'a str,
        lines: Vec<&'a str>,
    },
    List {
        ordered: Option<u64>,
        items: Vec<Vec<&'a str>>,
    },
    Quote(Vec<&'a str>),
    Rule,
    Table {
        head: &'a str,
        rows: Vec<&'a str>,
    },
}

fn blocks(lines: &[&str], open: bool, depth: u8) -> Vec<Block> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        if is_blank(lines[at]) {
            at += 1;
            continue;
        }
        let rest = &lines[at..];
        let (raw, used) = if depth >= MAX_DEPTH {
            scan_paragraph(rest, open)
        } else {
            scan(rest, open)
        };
        at += used.max(1);
        let last = lines[at.min(lines.len())..]
            .iter()
            .all(|line| is_blank(line));
        out.push(finish(raw, open && last, depth));
    }
    out
}

fn scan<'a>(lines: &[&'a str], open: bool) -> (Raw<'a>, usize) {
    let line = lines[0];
    if let Some((fence, info)) = Fence::opening(line) {
        return scan_code(lines, fence, info);
    }
    if let Some((level, text)) = heading(line) {
        return (Raw::Heading(level, text), 1);
    }
    if is_rule(line) {
        return (Raw::Rule, 1);
    }
    if quote_body(line).is_some() {
        let body: Vec<&str> = lines.iter().map_while(|line| quote_body(line)).collect();
        let used = body.len();
        return (Raw::Quote(body), used);
    }
    if let Some(marker) = Marker::of(line) {
        return scan_list(lines, marker);
    }
    if is_table_start(lines, open) {
        return scan_table(lines);
    }
    scan_paragraph(lines, open)
}

fn finish(raw: Raw<'_>, open: bool, depth: u8) -> Block {
    match raw {
        Raw::Paragraph(lines) => Block::Paragraph(inline(&join_paragraph(&lines), open)),
        Raw::Heading(level, text) => Block::Heading {
            level,
            text: inline(text, open),
        },
        Raw::Code { lang, lines } => Block::Code {
            lang: lang.to_owned(),
            text: lines.join("\n"),
        },
        Raw::List { ordered, items } => {
            let count = items.len();
            let items = items
                .iter()
                .enumerate()
                .map(|(index, item)| blocks(item, open && index + 1 == count, depth + 1))
                .collect();
            Block::List { ordered, items }
        }
        Raw::Quote(lines) => Block::Quote(blocks(&lines, open, depth + 1)),
        Raw::Rule => Block::Rule,
        Raw::Table { head, rows } => finish_table(head, &rows),
    }
}

fn scan_code<'a>(lines: &[&'a str], fence: Fence, info: &'a str) -> (Raw<'a>, usize) {
    let mut body = Vec::new();
    let mut used = 1;
    for line in &lines[1..] {
        used += 1;
        if fence.closes(line) {
            break;
        }
        body.push(strip_indent(line, fence.indent));
    }
    let lang = info.split_whitespace().next().unwrap_or("");
    (Raw::Code { lang, lines: body }, used)
}

/// The level and text of an ATX heading (`## Title`).
fn heading(line: &str) -> Option<(u8, &str)> {
    let (indent, bytes) = indent_of(line);
    let rest = &line[bytes..];
    let level = rest.bytes().take_while(|byte| *byte == b'#').count();
    let text = &rest[level..];
    if indent > 3
        || !(1..=6).contains(&level)
        || !(text.is_empty() || text.starts_with([' ', '\t']))
    {
        return None;
    }
    let text = text.trim();
    let unclosed = text.trim_end_matches('#');
    let text = if unclosed.is_empty() || unclosed.ends_with([' ', '\t']) {
        unclosed.trim_end()
    } else {
        text
    };
    Some((u8::try_from(level).unwrap_or(6), text))
}

/// A thematic break: three or more of one of `-`, `*`, `_`, spaces allowed.
fn is_rule(line: &str) -> bool {
    let line = line.trim();
    let Some(mark) = line.chars().next().filter(|mark| "-*_".contains(*mark)) else {
        return false;
    };
    line.chars().all(|c| c == mark || c == ' ' || c == '\t')
        && line.chars().filter(|c| *c == mark).count() >= 3
}

/// The text of a block-quote line after its `>` marker.
fn quote_body(line: &str) -> Option<&str> {
    let (indent, bytes) = indent_of(line);
    let rest = line[bytes..].strip_prefix('>')?;
    (indent <= 3).then(|| rest.strip_prefix(' ').unwrap_or(rest))
}

/// The marker that starts a list item.
#[derive(Clone, Copy, Debug)]
struct Marker {
    /// The item's number, for a numbered list.
    ordered: Option<u64>,
    /// Columns before the marker.
    indent: usize,
    /// Columns before the item's text.
    content: usize,
    /// Byte offset of the item's text in its own line.
    text_at: usize,
}

impl Marker {
    fn of(line: &str) -> Option<Self> {
        let (indent, bytes) = indent_of(line);
        let rest = &line[bytes..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let (ordered, width) = if digits == 0 {
            (rest.starts_with(['-', '*', '+']).then_some(None)?, 1)
        } else {
            let closed = rest[digits..].starts_with(['.', ')']);
            let number = rest[..digits]
                .parse()
                .ok()
                .filter(|_| digits <= 9 && closed)?;
            (Some(number), digits + 1)
        };
        let after = &rest[width..];
        if !(after.is_empty() || after.starts_with([' ', '\t'])) {
            return None;
        }
        let gap = usize::from(!after.is_empty());
        Some(Self {
            ordered,
            indent,
            content: indent + width + gap,
            text_at: bytes + width + gap,
        })
    }
}

/// Collect a list: each item is its first line's text plus the lines
/// indented under it, unindented for the recursive parse.
fn scan_list<'a>(lines: &[&'a str], first: Marker) -> (Raw<'a>, usize) {
    // Model output often indents nested content by two columns even under
    // `1. `, so two columns past the list's own indent is enough to nest.
    let need = |marker: Marker| marker.content.min(first.indent + 2);
    let sibling = |line: &str, current: Marker| {
        Marker::of(line).filter(|marker| {
            marker.indent < need(current) && marker.ordered.is_some() == first.ordered.is_some()
        })
    };
    let mut items: Vec<Vec<&str>> = vec![vec![&lines[0][first.text_at..]]];
    let mut current = first;
    let mut at = 1;
    while at < lines.len() {
        let line = lines[at];
        if is_blank(line) {
            let next = lines[at..].iter().position(|line| !is_blank(line));
            let Some(next) = next.map(|offset| at + offset) else {
                break;
            };
            let follows = lines[next];
            if indent_of(follows).0 < need(current) && sibling(follows, current).is_none() {
                break;
            }
            items.last_mut().expect("a list has an item").push("");
            at = next;
            continue;
        }
        if indent_of(line).0 >= need(current) {
            let item = items.last_mut().expect("a list has an item");
            item.push(strip_indent(line, current.content));
        } else if let Some(marker) = sibling(line, current) {
            items.push(vec![&line[marker.text_at..]]);
            current = marker;
        } else if !is_blank(lines[at - 1]) && !interrupts(&lines[at..], false) {
            // A lazy continuation line of the item's paragraph.
            items
                .last_mut()
                .expect("a list has an item")
                .push(line.trim_start());
        } else {
            break;
        }
        at += 1;
    }
    (
        Raw::List {
            ordered: first.ordered,
            items,
        },
        at,
    )
}

/// The cells of a table row: split on unescaped `|`, outer pipes optional.
fn split_row(line: &str) -> Vec<&str> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let mut cells = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    for (at, byte) in line.bytes().enumerate() {
        if byte == b'|' && !escaped {
            cells.push(line[start..at].trim());
            start = at + 1;
        }
        escaped = byte == b'\\' && !escaped;
    }
    let last = line[start..].trim();
    if !last.is_empty() {
        cells.push(last);
    }
    cells
}

/// A table delimiter row (`|---|:--:|`) and its number of columns.
fn delimiter_columns(line: &str) -> Option<usize> {
    if !line.contains('-') {
        return None;
    }
    let cells = split_row(line);
    let dashes = |cell: &&str| {
        let cell = cell.strip_prefix(':').unwrap_or(cell);
        let cell = cell.strip_suffix(':').unwrap_or(cell);
        !cell.is_empty() && cell.bytes().all(|byte| byte == b'-')
    };
    (!cells.is_empty() && cells.iter().all(dashes)).then_some(cells.len())
}

fn is_table_start(lines: &[&str], open: bool) -> bool {
    let [head, delimiter, ..] = lines else {
        return false;
    };
    let columns = split_row(head).len();
    if !head.contains('|') || columns > MAX_TABLE_COLUMNS {
        return false;
    }
    if delimiter_columns(delimiter) == Some(columns) {
        return true;
    }
    // A delimiter row still being streamed: keep the table from flickering
    // into a paragraph and back while its dashes arrive.
    open && lines.len() == 2
        && delimiter.contains('-')
        && delimiter.chars().all(|c| "|:- \t".contains(c))
}

fn scan_table<'a>(lines: &[&'a str]) -> (Raw<'a>, usize) {
    let rows: Vec<&str> = lines[2..]
        .iter()
        .copied()
        .take_while(|line| !is_blank(line) && line.contains('|'))
        .collect();
    let used = 2 + rows.len();
    (
        Raw::Table {
            head: lines[0],
            rows,
        },
        used,
    )
}

fn finish_table(head: &str, rows: &[&str]) -> Block {
    let head: Vec<Inline> = split_row(head)
        .into_iter()
        .map(|cell| inline(cell, false))
        .collect();
    let rows = rows
        .iter()
        .map(|row| {
            let mut cells: Vec<Inline> = split_row(row)
                .into_iter()
                .take(head.len())
                .map(|cell| inline(cell, false))
                .collect();
            cells.resize_with(head.len(), Inline::default);
            cells
        })
        .collect();
    Block::Table { head, rows }
}

/// Whether the block starting at `lines[0]` ends the paragraph before it.
fn interrupts(lines: &[&str], open: bool) -> bool {
    let line = lines[0];
    Fence::opening(line).is_some()
        || heading(line).is_some()
        || is_rule(line)
        || quote_body(line).is_some()
        // Only an unambiguous item interrupts: "1986. A great year" does not.
        || Marker::of(line).is_some_and(|marker| {
            marker.ordered.is_none_or(|number| number == 1) && line.len() > marker.text_at
        })
        || is_table_start(lines, open)
}

fn scan_paragraph<'a>(lines: &[&'a str], open: bool) -> (Raw<'a>, usize) {
    let mut used = 1;
    while used < lines.len() && !is_blank(lines[used]) && !interrupts(&lines[used..], open) {
        used += 1;
    }
    (Raw::Paragraph(lines[..used].to_vec()), used)
}

/// Join a paragraph's lines: a soft break is a space, a hard break (two
/// trailing spaces or a backslash) a newline.
fn join_paragraph(lines: &[&str]) -> String {
    let mut out = String::new();
    for (index, line) in lines.iter().enumerate() {
        let line = line.trim_start();
        let last = index + 1 == lines.len();
        let trimmed = line.trim_end();
        if last {
            out.push_str(trimmed);
        } else if let Some(broken) = trimmed.strip_suffix('\\') {
            out.push_str(broken);
            out.push('\n');
        } else if line.ends_with("  ") {
            out.push_str(trimmed);
            out.push('\n');
        } else {
            out.push_str(trimmed);
            out.push(' ');
        }
    }
    out
}

/// Parse inline markup. See [`parse`] for `open`.
pub(super) fn inline(text: &str, open: bool) -> Inline {
    // A growing plain paragraph misses the content cache on every token.
    // Keep all possible InlineParser::step constructs on the full parser.
    if !text.is_empty()
        && !text
            .bytes()
            .any(|byte| matches!(byte, b'\\' | b'`' | b'*' | b'_' | b'~' | b'[' | b'<' | b'&'))
        && !text.contains("http")
    {
        return Inline {
            spans: vec![Span {
                text: text.to_owned(),
                style: Style::default(),
            }],
            links: Vec::new(),
        };
    }
    parse_inline(text, open)
}

fn parse_inline(text: &str, open: bool) -> Inline {
    let mut parser = InlineParser {
        src: text,
        open,
        in_link: false,
        toks: Vec::new(),
        links: Vec::new(),
        pending: String::new(),
    };
    parser.run();
    let spans = resolve(parser.toks, open);
    Inline {
        spans,
        links: parser.links,
    }
}

/// An inline token: text in a style, or a run of emphasis markers that
/// [`resolve`] pairs up.
enum Tok {
    Text(Span),
    Delim {
        mark: char,
        len: usize,
        can_open: bool,
        can_close: bool,
    },
}

struct InlineParser<'a> {
    src: &'a str,
    open: bool,
    /// Parsing a link's own text, where a nested link is plain text.
    in_link: bool,
    toks: Vec<Tok>,
    links: Vec<String>,
    /// Literal text not yet turned into a token.
    pending: String,
}

impl InlineParser<'_> {
    fn run(&mut self) {
        let mut at = 0;
        while at < self.src.len() {
            at = self.step(at);
        }
        self.flush();
    }

    /// Consume the construct at `at` and return where the next one starts.
    fn step(&mut self, at: usize) -> usize {
        let rest = &self.src[at..];
        let mut chars = rest.chars();
        let Some(first) = chars.next() else {
            return self.src.len();
        };
        let second = chars.next();
        match first {
            '\\' if second.is_some_and(|c| c.is_ascii_punctuation()) => {
                self.pending.extend(second);
                at + 2
            }
            '`' => self.code_span(at),
            '*' | '_' | '~' => self.delimiters(at, first),
            '[' if !self.in_link => self.link(at, at),
            '!' if second == Some('[') && !self.in_link => self.link(at, at + 1),
            '<' => self.angle_link(at),
            'h' if !self.in_link && self.at_word_start(at) => self.bare_url(at),
            '&' => self.entity(at),
            _ => {
                self.pending.push(first);
                at + first.len_utf8()
            }
        }
    }

    fn flush(&mut self) {
        if !self.pending.is_empty() {
            let text = std::mem::take(&mut self.pending);
            self.toks.push(Tok::Text(Span {
                text,
                style: Style::default(),
            }));
        }
    }

    fn push(&mut self, text: String, style: Style) {
        self.flush();
        self.toks.push(Tok::Text(Span { text, style }));
    }

    fn literal(&mut self, at: usize, len: usize) -> usize {
        self.pending.push_str(&self.src[at..at + len]);
        at + len
    }

    fn at_word_start(&self, at: usize) -> bool {
        !self.src[..at]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
    }

    fn code_span(&mut self, at: usize) -> usize {
        let rest = &self.src[at..];
        let len = rest.bytes().take_while(|byte| *byte == b'`').count();
        let body = &rest[len..];
        // A run of this length is searched for once per block: had a later
        // one existed, this search would have found it.
        let (code, next) = match closing_backticks(body, len) {
            Some(close) => (&body[..close], at + len + close + len),
            None if self.open && !body.is_empty() => (body, self.src.len()),
            // A streamed opener with nothing after it yet is held back.
            None if self.open => return self.src.len(),
            None => return self.literal(at, len),
        };
        let code = code.replace('\n', " ");
        let padded = code.len() > 2
            && code.starts_with(' ')
            && code.ends_with(' ')
            && !code.trim().is_empty();
        let code = if padded {
            &code[1..code.len() - 1]
        } else {
            &code
        };
        let style = Style {
            code: true,
            ..Style::default()
        };
        self.push(code.to_owned(), style);
        next
    }

    fn delimiters(&mut self, at: usize, mark: char) -> usize {
        let rest = &self.src[at..];
        let len = rest.chars().take_while(|c| *c == mark).count();
        let before = self.src[..at].chars().next_back();
        // More text is coming: assume it starts a word, so a marker at the
        // end of a streamed block opens emphasis instead of showing.
        let after = rest[len..].chars().next().or(self.open.then_some('a'));
        let space = |c: Option<char>| c.is_none_or(char::is_whitespace);
        let punct = |c: Option<char>| c.is_some_and(|c| !c.is_alphanumeric() && !c.is_whitespace());
        let left = !space(after) && (!punct(after) || space(before) || punct(before));
        let right = !space(before) && (!punct(before) || space(after) || punct(after));
        let (can_open, can_close) = match mark {
            '_' => (
                left && (!right || punct(before)),
                right && (!left || punct(after)),
            ),
            '~' if len != 2 => (false, false),
            _ => (left, right),
        };
        if !(can_open || can_close) {
            return self.literal(at, len);
        }
        self.flush();
        self.toks.push(Tok::Delim {
            mark,
            len,
            can_open,
            can_close,
        });
        at + len
    }

    /// A link or image whose `[` is at `bracket` and whose markup starts at
    /// `at` (the `!` of an image).
    fn link(&mut self, at: usize, bracket: usize) -> usize {
        let literal = bracket + 1 - at;
        let Some(close) = closing_bracket(&self.src[bracket + 1..]) else {
            return self.literal(at, literal);
        };
        let text = &self.src[bracket + 1..bracket + 1 + close];
        let after = &self.src[bracket + 1 + close + 1..];
        let Some(target) = after.strip_prefix('(') else {
            return self.literal(at, literal);
        };
        let (url, next) = match link_target(target) {
            Some((url, used)) => (url.to_owned(), self.src.len() - target.len() + used),
            // The target is still being streamed: show the text as a link
            // already and hold the partial target back.
            None if self.open => (String::new(), self.src.len()),
            None => return self.literal(at, literal),
        };
        let index = u16::try_from(self.links.len()).ok();
        self.links.push(url);
        let mut inner = InlineParser {
            src: text,
            open: false,
            in_link: true,
            toks: Vec::new(),
            links: Vec::new(),
            pending: String::new(),
        };
        inner.run();
        self.flush();
        for mut span in resolve(inner.toks, false) {
            span.style.link = index;
            self.toks.push(Tok::Text(span));
        }
        next
    }

    /// `<https://example.com>`.
    fn angle_link(&mut self, at: usize) -> usize {
        let body = &self.src[at + 1..];
        let url = body
            .find('>')
            .map(|close| &body[..close])
            .filter(|url| !self.in_link && has_scheme(url) && !url.contains(char::is_whitespace));
        match url {
            Some(url) => {
                self.push_link(url);
                at + url.len() + 2
            }
            None => self.literal(at, 1),
        }
    }

    /// A bare `http://` or `https://` address.
    fn bare_url(&mut self, at: usize) -> usize {
        let rest = &self.src[at..];
        let scheme = ["https://", "http://"]
            .into_iter()
            .find(|scheme| rest.starts_with(scheme));
        let Some(scheme) = scheme else {
            return self.literal(at, 1);
        };
        let end = rest
            .find(|c: char| c.is_whitespace() || "<>\"`".contains(c))
            .unwrap_or(rest.len());
        let mut url = &rest[..end];
        loop {
            let unbalanced =
                url.ends_with(')') && url.matches(')').count() > url.matches('(').count();
            if unbalanced || url.ends_with(|c: char| ".,;:!?*_~'".contains(c)) {
                url = &url[..url.len() - 1];
            } else {
                break;
            }
        }
        if url.len() <= scheme.len() {
            return self.literal(at, 1);
        }
        self.push_link(url);
        at + url.len()
    }

    fn push_link(&mut self, url: &str) {
        let link = u16::try_from(self.links.len()).ok();
        self.links.push(url.to_owned());
        let style = Style {
            link,
            ..Style::default()
        };
        self.push(url.to_owned(), style);
    }

    fn entity(&mut self, at: usize) -> usize {
        const ENTITIES: [(&str, char); 7] = [
            ("&amp;", '&'),
            ("&lt;", '<'),
            ("&gt;", '>'),
            ("&quot;", '"'),
            ("&#39;", '\''),
            ("&apos;", '\''),
            ("&nbsp;", '\u{a0}'),
        ];
        let rest = &self.src[at..];
        match ENTITIES.iter().find(|(name, _)| rest.starts_with(name)) {
            Some((name, value)) => {
                self.pending.push(*value);
                at + name.len()
            }
            None => self.literal(at, 1),
        }
    }
}

/// Offset in `body` of a run of exactly `len` backticks.
fn closing_backticks(body: &str, len: usize) -> Option<usize> {
    let bytes = body.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'`' {
            at += 1;
            continue;
        }
        let run = bytes[at..].iter().take_while(|byte| **byte == b'`').count();
        if run == len {
            return Some(at);
        }
        at += run;
    }
    None
}

/// Offset in `text` of the `]` closing a link text that starts at 0.
fn closing_bracket(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    let mut escaped = false;
    for (at, byte) in text.bytes().enumerate().take(MAX_LINK_TEXT) {
        match byte {
            _ if escaped => {}
            b'[' => depth += 1,
            b']' if depth == 0 => return Some(at),
            b']' => depth -= 1,
            _ => {}
        }
        escaped = byte == b'\\' && !escaped;
    }
    None
}

/// The target of `(url "title")` given the text after `(`, and the bytes
/// used through the closing `)`.
fn link_target(text: &str) -> Option<(&str, usize)> {
    let body = text.trim_start();
    let lead = text.len() - body.len();
    let (url, mut used) = if let Some(angled) = body.strip_prefix('<') {
        let close = angled.find('>')?;
        (&angled[..close], lead + close + 2)
    } else {
        let mut depth = 0_usize;
        let mut end = None;
        for (at, c) in body.char_indices().take(MAX_LINK_TARGET) {
            match c {
                '(' => depth += 1,
                ')' if depth == 0 => {
                    end = Some(at);
                    break;
                }
                ')' => depth -= 1,
                c if c.is_whitespace() => {
                    end = Some(at);
                    break;
                }
                _ => {}
            }
        }
        let end = end?;
        (&body[..end], lead + end)
    };
    // An optional quoted title, then the closing parenthesis.
    let rest = text[used..].trim_start();
    used = text.len() - rest.len();
    let rest = match rest.chars().next() {
        Some(quote @ ('"' | '\'')) => {
            let close = rest[1..].find(quote)?;
            used += close + 2;
            text[used..].trim_start()
        }
        _ => rest,
    };
    used = text.len() - rest.len();
    rest.starts_with(')').then_some((url, used + 1))
}

/// Whether `url` starts with a URI scheme (`mailto:`, `https:`).
fn has_scheme(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    (2..=32).contains(&scheme.len())
        && !rest.is_empty()
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
}

fn mark_slot(mark: char) -> usize {
    match mark {
        '*' => 0,
        '_' => 1,
        _ => 2,
    }
}

/// Add what `len` markers of `mark` mean to `style`.
fn emphasize(style: &mut Style, mark: char, len: usize) {
    if mark == '~' {
        style.strike = true;
    } else {
        style.italic |= len % 2 == 1;
        style.bold |= len >= 2;
    }
}

fn restyle(toks: &mut [Tok], mark: char, len: usize) {
    for tok in toks {
        if let Tok::Text(span) = tok {
            emphasize(&mut span.style, mark, len);
        }
    }
}

/// The nearest opener before `closer` that pairs with it.
fn find_opener(toks: &[Tok], closer: usize, floor: usize) -> Option<usize> {
    let Tok::Delim {
        mark,
        len: close_len,
        can_open: closer_opens,
        ..
    } = toks[closer]
    else {
        return None;
    };
    let floor = floor.max(closer.saturating_sub(MAX_EMPHASIS_SPAN));
    (floor..closer).rev().find(|index| {
        let Tok::Delim {
            mark: open_mark,
            len,
            can_open: true,
            can_close,
        } = toks[*index]
        else {
            return false;
        };
        // CommonMark's "rule of three" keeps `*a**b*` from pairing oddly.
        let odd_match = (can_close || closer_opens)
            && (len + close_len).is_multiple_of(3)
            && !(len.is_multiple_of(3) && close_len.is_multiple_of(3));
        open_mark == mark && len > 0 && !odd_match
    })
}

/// Pair emphasis markers (CommonMark's delimiter algorithm, simplified),
/// then turn what is left into text and merge runs of equal style.
fn resolve(mut toks: Vec<Tok>, open: bool) -> Vec<Span> {
    // Per marker, the index below which no opener is left to find.
    let mut floors = [0_usize; 3];
    let mut closer = 0;
    while closer < toks.len() {
        let Tok::Delim {
            mark,
            len,
            can_close: true,
            ..
        } = toks[closer]
        else {
            closer += 1;
            continue;
        };
        if len == 0 {
            closer += 1;
            continue;
        }
        let Some(opener) = find_opener(&toks, closer, floors[mark_slot(mark)]) else {
            floors[mark_slot(mark)] = closer;
            closer += 1;
            continue;
        };
        let Tok::Delim { len: open_len, .. } = toks[opener] else {
            unreachable!("find_opener returns a delimiter");
        };
        let used = if mark == '~' || (len >= 2 && open_len >= 2) {
            2
        } else {
            1
        };
        restyle(&mut toks[opener + 1..closer], mark, used);
        for tok in &mut toks[opener + 1..closer] {
            if let Tok::Delim {
                can_open,
                can_close,
                ..
            } = tok
            {
                (*can_open, *can_close) = (false, false);
            }
        }
        for index in [opener, closer] {
            if let Tok::Delim { len, .. } = &mut toks[index] {
                *len -= used.min(*len);
            }
        }
        if len <= used {
            closer += 1;
        }
    }
    if open {
        style_unclosed(&mut toks);
    }
    merge(toks)
}

/// Streaming: an opener never closed styles the rest of its block.
fn style_unclosed(toks: &mut [Tok]) {
    let mut carried = Style::default();
    for tok in toks {
        match tok {
            Tok::Delim {
                mark,
                len,
                can_open: true,
                ..
            } => {
                emphasize(&mut carried, *mark, *len);
                *len = 0;
            }
            Tok::Delim { .. } => {}
            Tok::Text(span) => {
                span.style.bold |= carried.bold;
                span.style.italic |= carried.italic;
                span.style.strike |= carried.strike;
            }
        }
    }
}

fn merge(toks: Vec<Tok>) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    for tok in toks {
        let span = match tok {
            Tok::Text(span) => span,
            Tok::Delim { mark, len, .. } => Span {
                text: std::iter::repeat_n(mark, len).collect(),
                style: Style::default(),
            },
        };
        if span.text.is_empty() {
            continue;
        }
        match spans.last_mut() {
            Some(last) if last.style == span.style => last.text.push_str(&span.text),
            _ => spans.push(span),
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_fast_path_matches_full_parser_across_stream_boundaries() {
        for text in [
            "Drafting specs/verify-later.md: 中文 🦀 token",
            "plain https://example.org and <http://example.org>",
            r"escaped \* and ![pic](url), &amp; **x** ~y~ _z_ `code`",
        ] {
            for (end, _) in text.char_indices().chain([(text.len(), ' ')]) {
                let prefix = &text[..end];
                for open in [false, true] {
                    assert_eq!(inline(prefix, open), parse_inline(prefix, open), "{prefix}");
                }
            }
        }
    }

    fn styled(text: &str, open: bool) -> Vec<(String, Style)> {
        inline(text, open)
            .spans
            .into_iter()
            .map(|span| (span.text, span.style))
            .collect()
    }

    fn only(blocks: Vec<Block>) -> Block {
        assert_eq!(blocks.len(), 1, "{blocks:?}");
        blocks.into_iter().next().expect("one block")
    }

    const PLAIN: Style = Style {
        bold: false,
        italic: false,
        code: false,
        strike: false,
        link: None,
    };
    const BOLD: Style = Style {
        bold: true,
        ..PLAIN
    };
    const ITALIC: Style = Style {
        italic: true,
        ..PLAIN
    };
    const CODE: Style = Style {
        code: true,
        ..PLAIN
    };

    #[test]
    fn emphasis_code_and_strikethrough_become_styles() {
        assert_eq!(
            styled("a **b** *c* `d` ~~e~~ ***f***", false),
            [
                ("a ".to_owned(), PLAIN),
                ("b".to_owned(), BOLD),
                (" ".to_owned(), PLAIN),
                ("c".to_owned(), ITALIC),
                (" ".to_owned(), PLAIN),
                ("d".to_owned(), CODE),
                (" ".to_owned(), PLAIN),
                (
                    "e".to_owned(),
                    Style {
                        strike: true,
                        ..PLAIN
                    }
                ),
                (" ".to_owned(), PLAIN),
                (
                    "f".to_owned(),
                    Style {
                        bold: true,
                        italic: true,
                        ..PLAIN
                    }
                ),
            ]
        );
        assert_eq!(
            styled("**bold with *nested* italic**", false)[1],
            (
                "nested".to_owned(),
                Style {
                    bold: true,
                    italic: true,
                    ..PLAIN
                }
            )
        );
    }

    #[test]
    fn markers_that_are_not_emphasis_stay_text() {
        for text in [
            "2 * 3 * 4",
            "snake_case_name and file_name.py",
            "a ~ b ~~~ c",
            "unclosed **bold",
            "unclosed `code",
            "a \\*literal\\* star",
            "5 < 6 & 7 > 2",
        ] {
            let spans = styled(text, false);
            assert!(
                spans.iter().all(|(_, style)| *style == PLAIN),
                "{text:?}: {spans:?}"
            );
        }
        assert_eq!(
            inline("a \\*literal\\* star", false).plain(),
            "a *literal* star"
        );
        assert_eq!(inline("unclosed **bold", false).plain(), "unclosed **bold");
        assert_eq!(
            inline("&lt;b&gt; &amp; &quot;q&quot;", false).plain(),
            "<b> & \"q\""
        );
    }

    #[test]
    fn links_images_and_bare_urls_carry_their_target() {
        let parsed = inline(
            "see [the *docs*](https://example.com/a_(b) \"title\"), <mailto:a@b.c> and https://x.y/z.",
            false,
        );
        assert_eq!(
            parsed.links,
            ["https://example.com/a_(b)", "mailto:a@b.c", "https://x.y/z"]
        );
        assert_eq!(
            parsed.plain(),
            "see the docs, mailto:a@b.c and https://x.y/z."
        );
        let linked: Vec<&str> = parsed
            .spans
            .iter()
            .filter(|span| span.style.link == Some(0))
            .map(|span| span.text.as_str())
            .collect();
        assert_eq!(linked, ["the ", "docs"]);
        assert!(parsed.spans[2].style.italic, "emphasis inside a link");

        let image = inline("![a chart](https://img/c.png)", false);
        assert_eq!(
            (image.plain().as_str(), &image.links[..]),
            ("a chart", &["https://img/c.png".to_owned()][..])
        );
        for text in [
            "[1] is a citation",
            "[a][b]",
            "[not a link] (x)",
            "a[i] = b[j](k",
        ] {
            assert!(inline(text, false).links.is_empty(), "{text:?}");
            assert_eq!(inline(text, false).plain(), text);
        }
    }

    #[test]
    fn a_streamed_block_styles_unterminated_markup_instead_of_showing_it() {
        // Every prefix of the stream keeps "bold" bold: no marker ever shows.
        for text in [
            "some **",
            "some **bo",
            "some **bold",
            "some **bold*",
            "some **bold**",
        ] {
            let spans = styled(text, true);
            assert_eq!(spans[0], ("some ".to_owned(), PLAIN), "{text:?}");
            assert!(
                spans.iter().skip(1).all(|(_, style)| style.bold),
                "{text:?}: {spans:?}"
            );
            assert!(!inline(text, true).plain().contains("**"), "{text:?}");
        }
        assert_eq!(
            styled("run `cargo te", true)[1],
            ("cargo te".to_owned(), CODE)
        );
        assert_eq!(inline("run `", true).plain(), "run ");
        // A link whose target is still arriving shows its text, not the URL.
        let partial = inline("see [the docs](https://exa", true);
        assert_eq!(partial.plain(), "see the docs");
        assert_eq!(partial.links, [""]);
        // Closed markup parses the same whether or not more may follow.
        for text in ["a **b** c", "`x` and *y*", "[t](u) end", "2 * 3 = 6"] {
            assert_eq!(inline(text, true), inline(text, false), "{text:?}");
        }
    }

    #[test]
    fn blocks_cover_the_subset() {
        let doc = "# Title\n\nA paragraph\nover two lines.  \nHard break.\n\n---\n\n> quoted\n> text\n\n```rust\nfn main() {}\n\n```\n";
        let blocks = parse(doc, false);
        assert_eq!(blocks.len(), 5, "{blocks:#?}");
        let Block::Heading { level: 1, text } = &blocks[0] else {
            panic!("{:?}", blocks[0]);
        };
        assert_eq!(text.plain(), "Title");
        let Block::Paragraph(text) = &blocks[1] else {
            panic!("{:?}", blocks[1]);
        };
        assert_eq!(text.plain(), "A paragraph over two lines.\nHard break.");
        assert_eq!(blocks[2], Block::Rule);
        let Block::Quote(inner) = &blocks[3] else {
            panic!("{:?}", blocks[3]);
        };
        let Block::Paragraph(text) = &inner[0] else {
            panic!("{inner:?}");
        };
        assert_eq!(text.plain(), "quoted text");
        assert_eq!(
            blocks[4],
            Block::Code {
                lang: "rust".to_owned(),
                text: "fn main() {}\n".to_owned()
            }
        );
        for (line, level) in [("###### six", 6), ("## closed ##", 2), ("#", 1)] {
            assert!(
                matches!(only(parse(line, false)), Block::Heading { level: l, .. } if l == level),
                "{line:?}"
            );
        }
        for line in ["####### seven", "#hashtag", "#5 in the list"] {
            assert!(
                matches!(only(parse(line, false)), Block::Paragraph(_)),
                "{line:?}"
            );
        }
    }

    #[test]
    fn lists_nest_number_and_hold_blocks() {
        let doc = "1. first\n2. second\n   - nested a\n   - nested b\n\n     still nested b\n3. third\n   ```sh\n   ls\n   ```\n";
        let Block::List {
            ordered: Some(1),
            items,
        } = only(parse(doc, false))
        else {
            panic!("not an ordered list");
        };
        assert_eq!(items.len(), 3);
        let Block::List {
            ordered: None,
            items: nested,
        } = &items[1][1]
        else {
            panic!("{:?}", items[1]);
        };
        assert_eq!(nested.len(), 2);
        assert_eq!(nested[1].len(), 2, "a second paragraph in the item");
        assert_eq!(
            items[2][1],
            Block::Code {
                lang: "sh".to_owned(),
                text: "ls".to_owned()
            }
        );

        // Two-column nesting under a numbered item, as models write it.
        let Block::List { items, .. } = only(parse("1. a\n  - b\n  - c\n2. d", false)) else {
            panic!("not a list");
        };
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[0][1], Block::List { items, .. } if items.len() == 2));

        let Block::List {
            ordered: Some(7), ..
        } = only(parse("7. seven\n8. eight", false))
        else {
            panic!("start number lost");
        };
        // A bullet list followed by a numbered one is two lists.
        assert_eq!(parse("- a\n- b\n1. c", false).len(), 2);
        assert!(matches!(only(parse("* * *", false)), Block::Rule));
        assert!(matches!(
            only(parse("**bold** start", false)),
            Block::Paragraph(_)
        ));
        assert!(matches!(
            only(parse("-not a list", false)),
            Block::Paragraph(_)
        ));
    }

    #[test]
    fn tables_parse_and_normalise_their_rows() {
        let doc =
            "| Name | Value |\n|:-----|------:|\n| a | `1` |\n| b |\n| c | 3 | extra |\nafter";
        let blocks = parse(doc, false);
        let Block::Table { head, rows } = &blocks[0] else {
            panic!("{blocks:?}");
        };
        assert_eq!(
            head.iter().map(Inline::plain).collect::<Vec<_>>(),
            ["Name", "Value"]
        );
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|row| row.len() == 2), "{rows:?}");
        assert!(rows[0][1].spans[0].style.code);
        assert_eq!(rows[1][1].plain(), "");
        assert!(matches!(&blocks[1], Block::Paragraph(text) if text.plain() == "after"));
        assert!(matches!(
            only(parse("a | b\nno delimiter", false)),
            Block::Paragraph(_)
        ));
        // While the delimiter row streams in, the table is already a table.
        assert!(matches!(
            only(parse("| a | b |\n|--", true)),
            Block::Table { .. }
        ));
        assert!(matches!(
            only(parse("| a | b |\n|--", false)),
            Block::Paragraph(_)
        ));
    }

    #[test]
    fn an_unterminated_fence_is_code_and_only_the_last_block_is_open() {
        let blocks = parse("text **a\n\n```py\nprint(1)\n**not bold", true);
        assert_eq!(blocks.len(), 2);
        let Block::Paragraph(text) = &blocks[0] else {
            panic!("{blocks:?}");
        };
        assert_eq!(text.plain(), "text **a", "an earlier block is closed");
        assert_eq!(
            blocks[1],
            Block::Code {
                lang: "py".to_owned(),
                text: "print(1)\n**not bold".to_owned()
            }
        );
        let Block::List { items, .. } = only(parse("- **a\n- **b", true)) else {
            panic!("not a list");
        };
        let plain = |blocks: &[Block]| match &blocks[0] {
            Block::Paragraph(text) => text.plain(),
            other => panic!("{other:?}"),
        };
        assert_eq!(plain(&items[0]), "**a", "an earlier item is closed");
        assert_eq!(plain(&items[1]), "b", "the last item is still streaming");
    }

    #[test]
    fn chunks_split_at_blank_lines_outside_fences_and_indentation() {
        let doc = "para one\nstill one\n\npara two\n\n```\ncode\n\nmore code\n```\n\n- item\n\n  continued item\n\nlast\n\n";
        assert_eq!(
            chunks(doc),
            [
                "para one\nstill one",
                "para two",
                "```\ncode\n\nmore code\n```",
                "- item\n\n  continued item",
                "last"
            ]
        );
        assert!(chunks("").is_empty());
        assert!(chunks("\n\n  \n").is_empty());
        assert_eq!(
            chunks("```\nopen\n\nstill code"),
            ["```\nopen\n\nstill code"]
        );
        // Parsing the pieces equals parsing the whole.
        let whole = parse(doc, false);
        let pieces: Vec<Block> = chunks(doc)
            .into_iter()
            .flat_map(|chunk| parse(chunk, false))
            .collect();
        assert_eq!(whole, pieces);
    }

    #[test]
    fn hostile_input_is_parsed_in_bounded_time_without_panicking() {
        let started = std::time::Instant::now();
        let cases = [
            "[".repeat(20_000),
            "`".repeat(9_999) + " a " + &"``` ".repeat(3_000),
            "*a ".repeat(20_000),
            "_a_ **".repeat(8_000),
            ">".repeat(5_000) + " deep",
            "- ".repeat(5_000) + "deep",
            "| a ".repeat(5_000) + "\n" + &"|-".repeat(5_000),
            "\\".repeat(10_001),
            "![](".repeat(5_000),
            "é**ü*`ß[→](".repeat(2_000),
        ];
        for case in &cases {
            for open in [false, true] {
                for chunk in chunks(case) {
                    let _ = parse(chunk, open);
                }
            }
            // Every prefix on a character boundary is a valid stream state.
            let cut = case.char_indices().nth(37).map_or(case.len(), |(at, _)| at);
            let _ = parse(&case[..cut], true);
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn every_prefix_of_a_document_parses() {
        let doc = "# H *x*\n\nText with **bold**, `code`, [link](http://a.b) and ~~gone~~.\n\n1. one\n   - two `x`\n\n> quote **q**\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```rs\nlet x = \"é\";\n```\n\nend ![i](u)";
        let mut ends: Vec<usize> = doc.char_indices().map(|(at, _)| at).collect();
        ends.push(doc.len());
        for end in ends {
            let prefix = &doc[..end];
            for chunk in chunks(prefix) {
                let _ = parse(chunk, true);
            }
        }
    }
}
