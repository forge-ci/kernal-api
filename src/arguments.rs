//! Bounded argument decoding for tool output, not shell execution.

/// Maximum UTF-8 input size, checked before parsing or allocation.
pub const MAX_POSIX_INPUT_BYTES: usize = 1024 * 1024;
/// Maximum number of decoded arguments returned to a caller.
pub const MAX_POSIX_ARGUMENTS: usize = 16_384;

/// Semantic failures independent of the private parsing implementation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ArgumentParseError {
    #[error("argument source exceeds 1048576 UTF-8 bytes")]
    InputTooLarge,
    #[error("argument source contains a NUL character")]
    ContainsNul,
    #[error("missing closing quote")]
    UnterminatedQuote,
    #[error("argument source exceeds 16384 decoded arguments")]
    TooManyArguments,
}

/// Decode POSIX-style quoting, escapes, continuations and comments into words.
///
/// No shell is started and no variable, tilde, glob, arithmetic or command
/// expansion occurs. Operators are literal text rather than shell grammar.
/// This is not Windows command-line decoding. Empty quoted words are retained;
/// empty or comment-only input returns an empty vector for caller policy.
///
/// Input is limited to [`MAX_POSIX_INPUT_BYTES`] before backend allocation.
/// This also bounds intermediate storage when [`MAX_POSIX_ARGUMENTS`] is
/// exceeded: the word-count check occurs after parsing. Errors never return a
/// truncated list. NUL is rejected because process arguments cannot contain it.
pub fn parse_posix(source: &str) -> Result<Vec<String>, ArgumentParseError> {
    if source.len() > MAX_POSIX_INPUT_BYTES {
        return Err(ArgumentParseError::InputTooLarge);
    }
    if source.contains('\0') {
        return Err(ArgumentParseError::ContainsNul);
    }
    let words = split_posix(source)?;
    if words.len() > MAX_POSIX_ARGUMENTS {
        return Err(ArgumentParseError::TooManyArguments);
    }
    Ok(words)
}

/// Quote one word so [`parse_posix`] and a POSIX shell read it back unchanged.
///
/// Words made only of shell-safe characters are returned as-is; anything else
/// is single-quoted, with embedded single quotes escaped. An empty word becomes
/// `''`. The result is for display or a POSIX `sh` command line, not Windows
/// command-line encoding. NUL cannot be represented in a process argument and
/// is passed through unchanged; callers must reject it.
pub fn quote_posix(word: &str) -> String {
    if word.is_empty() {
        return "''".to_owned();
    }
    if word.bytes().all(is_shell_safe_byte) {
        return word.to_owned();
    }
    let mut out = String::with_capacity(word.len() + 2);
    out.push('\'');
    for ch in word.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Quote each word with [`quote_posix`] and join them with single spaces.
pub fn join_posix<I, S>(words: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out = String::new();
    for (idx, word) in words.into_iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        out.push_str(&quote_posix(word.as_ref()));
    }
    out
}

fn is_shell_safe_byte(byte: u8) -> bool {
    matches!(
        byte,
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'%' | b'+' | b',' | b'-' | b'.' | b'/' | b':' | b'=' | b'@' | b'_'
    )
}

#[derive(Clone, Copy)]
enum SplitState {
    Delimiter,
    Backslash,
    Unquoted,
    UnquotedBackslash,
    SingleQuoted,
    DoubleQuoted,
    DoubleQuotedBackslash,
    Comment,
}

fn split_posix(source: &str) -> Result<Vec<String>, ArgumentParseError> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut state = SplitState::Delimiter;
    for ch in source.chars() {
        state = step_split(state, ch, &mut words, &mut word);
    }
    match state {
        SplitState::Delimiter | SplitState::Comment => {}
        SplitState::Unquoted => words.push(word),
        SplitState::Backslash
        | SplitState::UnquotedBackslash
        | SplitState::SingleQuoted
        | SplitState::DoubleQuoted
        | SplitState::DoubleQuotedBackslash => {
            return Err(ArgumentParseError::UnterminatedQuote);
        }
    }
    Ok(words)
}

fn step_split(
    state: SplitState,
    ch: char,
    words: &mut Vec<String>,
    word: &mut String,
) -> SplitState {
    match state {
        SplitState::Delimiter => match ch {
            ' ' | '\t' | '\n' => SplitState::Delimiter,
            '\\' => SplitState::Backslash,
            '\'' => SplitState::SingleQuoted,
            '"' => SplitState::DoubleQuoted,
            '#' => SplitState::Comment,
            _ => {
                word.push(ch);
                SplitState::Unquoted
            }
        },
        SplitState::Backslash => match ch {
            '\n' => SplitState::Delimiter,
            _ => {
                word.push(ch);
                SplitState::Unquoted
            }
        },
        SplitState::Unquoted => match ch {
            ' ' | '\t' | '\n' => {
                words.push(std::mem::take(word));
                SplitState::Delimiter
            }
            '\\' => SplitState::UnquotedBackslash,
            '\'' => SplitState::SingleQuoted,
            '"' => SplitState::DoubleQuoted,
            _ => {
                word.push(ch);
                SplitState::Unquoted
            }
        },
        SplitState::UnquotedBackslash => match ch {
            '\n' => SplitState::Unquoted,
            _ => {
                word.push(ch);
                SplitState::Unquoted
            }
        },
        SplitState::SingleQuoted => match ch {
            '\'' => SplitState::Unquoted,
            _ => {
                word.push(ch);
                SplitState::SingleQuoted
            }
        },
        SplitState::DoubleQuoted => match ch {
            '"' => SplitState::Unquoted,
            '\\' => SplitState::DoubleQuotedBackslash,
            _ => {
                word.push(ch);
                SplitState::DoubleQuoted
            }
        },
        SplitState::DoubleQuotedBackslash => match ch {
            '\n' => SplitState::DoubleQuoted,
            '$' | '`' | '"' | '\\' => {
                word.push(ch);
                SplitState::DoubleQuoted
            }
            _ => {
                word.push('\\');
                word.push(ch);
                SplitState::DoubleQuoted
            }
        },
        SplitState::Comment => match ch {
            '\n' => SplitState::Delimiter,
            _ => SplitState::Comment,
        },
    }
}
