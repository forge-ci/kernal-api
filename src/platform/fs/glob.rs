//! Pure-Rust glob pattern matching for [`crate::platform::fs::PatternSet`].
//!
//! Replaces the external `globset` crate while preserving its glob syntax
//! (`*`, `?`, `**`, `[abc]`/`[!a-z]`/`[^a-z]`, `{a,b}`, `\` escapes, and
//! implicit basename matching for patterns without path separators).

use std::io;
use std::path::Path;

#[derive(Clone, Debug)]
enum Segment {
    /// Matches zero or more path segments (`**`).
    AnyDirs,
    /// Matches a single path segment against a sequence of atom matchers.
    Single(Vec<Atom>),
}

#[derive(Clone, Debug)]
enum Atom {
    Literal(char),
    AnyChar,
    AnySeq,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

#[derive(Clone, Debug)]
struct CompiledGlob {
    /// When `true`, the pattern had no `/` and matches against either the full
    /// path or its final path component (matching `globset` default behavior).
    basename_only: bool,
    segments: Vec<Segment>,
}

#[derive(Clone, Debug)]
pub(super) struct CompiledPatternSet {
    globs: Vec<CompiledGlob>,
    pattern_count: usize,
}

impl CompiledPatternSet {
    pub(super) fn compile(patterns: &[String], literal_separator: bool) -> io::Result<Self> {
        let mut globs = Vec::new();
        for pattern in patterns {
            for expanded in expand_braces(pattern)? {
                globs.push(compile_glob(&expanded, literal_separator)?);
            }
        }
        Ok(Self {
            globs,
            pattern_count: patterns.len(),
        })
    }

    pub(super) fn is_match(&self, path: &Path) -> bool {
        if self.globs.is_empty() {
            return false;
        }
        let text = path.to_string_lossy();
        let normalized: String = text
            .chars()
            .map(|c| if c == '\\' { '/' } else { c })
            .collect();
        let trimmed = normalized.trim_start_matches("./");
        let components: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
        let last = components.last().copied().unwrap_or("");
        self.globs.iter().any(|glob| {
            if glob.basename_only {
                match_segments(&glob.segments, &[last])
                    || match_segments(&glob.segments, &components)
            } else {
                match_segments(&glob.segments, &components)
            }
        })
    }

    pub(super) fn is_empty(&self) -> bool {
        self.pattern_count == 0
    }

    pub(super) fn len(&self) -> usize {
        self.pattern_count
    }
}

fn invalid_glob(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.into())
}

/// Expand top-level or nested `{a,b,c}` brace groups, validating balanced braces.
fn expand_braces(pattern: &str) -> io::Result<Vec<String>> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut open = None;
    let mut depth = 0usize;
    let mut in_class = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' {
            i += 2;
            continue;
        }
        if in_class {
            if c == ']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        match c {
            '[' => in_class = true,
            '{' => {
                if depth == 0 {
                    open = Some(i);
                }
                depth += 1;
            }
            '}' => {
                if depth == 0 {
                    return Err(invalid_glob(format!("unmatched '}}' in glob {pattern:?}")));
                }
                depth -= 1;
                if depth == 0 {
                    let start = open.unwrap_or(0);
                    let prefix: String = chars[..start].iter().collect();
                    let inner: String = chars[start + 1..i].iter().collect();
                    let suffix: String = chars[i + 1..].iter().collect();
                    let alts = split_brace_alternatives(&inner)?;
                    let mut out = Vec::new();
                    for alt in alts {
                        let candidate = format!("{prefix}{alt}{suffix}");
                        out.extend(expand_braces(&candidate)?);
                    }
                    return Ok(out);
                }
            }
            _ => {}
        }
        i += 1;
    }
    if depth != 0 {
        return Err(invalid_glob(format!(
            "unterminated '{{' in glob {pattern:?}"
        )));
    }
    Ok(vec![pattern.to_owned()])
}

fn split_brace_alternatives(inner: &str) -> io::Result<Vec<String>> {
    let mut alts = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut in_class = false;
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            cur.push(c);
            if let Some(next) = chars.next() {
                cur.push(next);
            }
            continue;
        }
        if in_class {
            if c == ']' {
                in_class = false;
            }
            cur.push(c);
            continue;
        }
        match c {
            '[' => {
                in_class = true;
                cur.push(c);
            }
            '{' => {
                depth += 1;
                cur.push(c);
            }
            '}' => {
                if depth == 0 {
                    return Err(invalid_glob("unmatched '}' inside brace group"));
                }
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => {
                alts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    alts.push(cur);
    Ok(alts)
}

fn compile_glob(pattern: &str, literal_separator: bool) -> io::Result<CompiledGlob> {
    let normalized = pattern.replace('\\', "/");
    // Preserve backslash escapes when splitting on '/' by walking the raw pattern.
    let mut raw_segments = Vec::new();
    let mut cur = String::new();
    let mut chars = pattern.chars().peekable();
    let mut has_slash = false;
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(&next) = chars.peek() {
                cur.push('\\');
                cur.push(next);
                let _ = chars.next();
            } else {
                cur.push('\\');
            }
        } else if c == '/' {
            has_slash = true;
            if !cur.is_empty() {
                raw_segments.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() || raw_segments.is_empty() {
        raw_segments.push(cur);
    }

    let _ = normalized;
    let mut segments = Vec::with_capacity(raw_segments.len());
    for seg in &raw_segments {
        if seg == "**" {
            if !matches!(segments.last(), Some(Segment::AnyDirs)) {
                segments.push(Segment::AnyDirs);
            }
        } else {
            segments.push(Segment::Single(compile_atoms(seg)?));
        }
    }
    let basename_only =
        !literal_separator && !has_slash && !matches!(segments.as_slice(), [Segment::AnyDirs]);
    Ok(CompiledGlob {
        basename_only,
        segments,
    })
}

fn compile_atoms(segment: &str) -> io::Result<Vec<Atom>> {
    let chars: Vec<char> = segment.chars().collect();
    let mut atoms = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                if i + 1 < chars.len() {
                    atoms.push(Atom::Literal(chars[i + 1]));
                    i += 2;
                } else {
                    atoms.push(Atom::Literal('\\'));
                    i += 1;
                }
            }
            '*' => {
                if !matches!(atoms.last(), Some(Atom::AnySeq)) {
                    atoms.push(Atom::AnySeq);
                }
                i += 1;
            }
            '?' => {
                atoms.push(Atom::AnyChar);
                i += 1;
            }
            '[' => {
                let (atom, next_i) = parse_char_class(&chars, i + 1, segment)?;
                atoms.push(atom);
                i = next_i;
            }
            c => {
                atoms.push(Atom::Literal(c));
                i += 1;
            }
        }
    }
    Ok(atoms)
}

fn parse_char_class(chars: &[char], mut i: usize, segment: &str) -> io::Result<(Atom, usize)> {
    let mut negated = false;
    if i < chars.len() && (chars[i] == '!' || chars[i] == '^') {
        negated = true;
        i += 1;
    }
    let mut ranges = Vec::new();
    let start = i;
    while i < chars.len() {
        if chars[i] == ']' && i > start {
            return Ok((Atom::Class { negated, ranges }, i + 1));
        }
        let first = if chars[i] == '\\' && i + 1 < chars.len() {
            i += 1;
            chars[i]
        } else {
            chars[i]
        };
        if i + 2 < chars.len() && chars[i + 1] == '-' && chars[i + 2] != ']' {
            let end = chars[i + 2];
            if first > end {
                return Err(invalid_glob(format!(
                    "invalid character range '{first}-{end}' in glob {segment:?}"
                )));
            }
            ranges.push((first, end));
            i += 3;
        } else {
            ranges.push((first, first));
            i += 1;
        }
    }
    Err(invalid_glob(format!(
        "unterminated '[' in glob {segment:?}"
    )))
}

fn match_segments(segments: &[Segment], components: &[&str]) -> bool {
    let mut memo = vec![vec![None; components.len() + 1]; segments.len() + 1];
    match_segments_dp(segments, components, 0, 0, &mut memo)
}

fn match_segments_dp(
    segments: &[Segment],
    components: &[&str],
    si: usize,
    ci: usize,
    memo: &mut [Vec<Option<bool>>],
) -> bool {
    if let Some(cached) = memo[si][ci] {
        return cached;
    }
    let result = match segments.get(si) {
        None => ci == components.len(),
        Some(Segment::AnyDirs) => {
            match_segments_dp(segments, components, si + 1, ci, memo)
                || (ci < components.len()
                    && match_segments_dp(segments, components, si, ci + 1, memo))
        }
        Some(Segment::Single(atoms)) => {
            ci < components.len()
                && match_atoms(atoms, components[ci])
                && match_segments_dp(segments, components, si + 1, ci + 1, memo)
        }
    };
    memo[si][ci] = Some(result);
    result
}

fn match_atoms(atoms: &[Atom], text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut ai = 0;
    let mut ci = 0;
    let mut star_ai: Option<usize> = None;
    let mut star_ci = 0;
    while ci < chars.len() {
        match atoms.get(ai) {
            Some(Atom::AnySeq) => {
                star_ai = Some(ai);
                star_ci = ci;
                ai += 1;
            }
            Some(atom) if atom_matches(atom, chars[ci]) => {
                ai += 1;
                ci += 1;
            }
            _ => {
                if let Some(sa) = star_ai {
                    star_ci += 1;
                    ci = star_ci;
                    ai = sa + 1;
                } else {
                    return false;
                }
            }
        }
    }
    while matches!(atoms.get(ai), Some(Atom::AnySeq)) {
        ai += 1;
    }
    ai == atoms.len()
}

fn atom_matches(atom: &Atom, c: char) -> bool {
    match atom {
        Atom::Literal(expected) => *expected == c,
        Atom::AnyChar => true,
        Atom::AnySeq => true,
        Atom::Class { negated, ranges } => {
            let in_range = ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&c));
            if *negated {
                !in_range
            } else {
                in_range
            }
        }
    }
}
