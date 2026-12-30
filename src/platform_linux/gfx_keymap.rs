//! Key codes to text for Wayland windows and dock panels, with the
//! compositor's own keymap and a pure-Rust fallback.
//!
//! `wl_keyboard` delivers evdev key codes and an XKB text keymap in a file
//! descriptor. Three tiers translate key codes and modifiers into text:
//! 1. `libxkbcommon.so.0` loaded via `dlopen` when available (dynamic glibc).
//! 2. Pure-Rust XKB text parsing (`xkb_keycodes` + `xkb_symbols`) when
//!    `libxkbcommon` cannot be loaded (e.g. static musl binaries or hosts
//!    without `libxkbcommon.so.0`).
//! 3. Built-in US-QWERTY evdev table per-keycode fallback when no XKB mapping
//!    covers a keycode or no keymap was sent.

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::os::fd::OwnedFd;
use std::sync::OnceLock;

/// Evdev codes are XKB key codes minus this.
const EVDEV_OFFSET: u32 = 8;

/// Maximum keymap payload read when `mmap` is unavailable (4 MiB).
const MAX_KEYMAP_BYTES: usize = 4 * 1024 * 1024;

const XKB_CONTEXT_NO_FLAGS: u32 = 0;
const XKB_KEYMAP_FORMAT_TEXT_V1: u32 = 1;
const XKB_KEYMAP_COMPILE_NO_FLAGS: u32 = 0;
const XKB_STATE_MODS_EFFECTIVE: u32 = 1 << 3;

const XKB_MOD_NAME_SHIFT: &[u8] = b"Shift\0";
const XKB_MOD_NAME_CTRL: &[u8] = b"Control\0";
const XKB_MOD_NAME_ALT: &[u8] = b"Mod1\0";
const XKB_MOD_NAME_LOGO: &[u8] = b"Mod4\0";

/// Standard XKB / X11 modifier mask bits delivered by `wl_keyboard.modifiers`.
const MOD_SHIFT: u32 = 1 << 0;
const MOD_LOCK: u32 = 1 << 1;
const MOD_CTRL: u32 = 1 << 2;
const MOD_MOD1: u32 = 1 << 3;
const MOD_MOD2: u32 = 1 << 4;
const MOD_MOD4: u32 = 1 << 6;
const MOD_MOD5: u32 = 1 << 7;

#[repr(C)]
struct XkbContext {
    _private: [u8; 0],
}

#[repr(C)]
struct XkbKeymap {
    _private: [u8; 0],
}

#[repr(C)]
struct XkbState {
    _private: [u8; 0],
}

struct XkbLib {
    xkb_context_new: unsafe extern "C" fn(u32) -> *mut XkbContext,
    xkb_context_unref: unsafe extern "C" fn(*mut XkbContext),
    xkb_keymap_new_from_buffer:
        unsafe extern "C" fn(*mut XkbContext, *const c_char, usize, u32, u32) -> *mut XkbKeymap,
    xkb_keymap_unref: unsafe extern "C" fn(*mut XkbKeymap),
    xkb_state_new: unsafe extern "C" fn(*mut XkbKeymap) -> *mut XkbState,
    xkb_state_unref: unsafe extern "C" fn(*mut XkbState),
    xkb_state_update_mask: unsafe extern "C" fn(*mut XkbState, u32, u32, u32, u32, u32, u32) -> u32,
    xkb_state_mod_name_is_active: unsafe extern "C" fn(*mut XkbState, *const c_char, u32) -> c_int,
    xkb_state_key_get_utf8: unsafe extern "C" fn(*mut XkbState, u32, *mut c_char, usize) -> c_int,
}

// SAFETY: loaded function pointers from `libxkbcommon.so.0` are process-global
// read-only addresses and never unloaded.
unsafe impl Send for XkbLib {}
unsafe impl Sync for XkbLib {}

unsafe fn load_sym<T>(handle: *mut c_void, name: &CStr) -> Option<T> {
    let ptr = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if ptr.is_null() {
        return None;
    }
    Some(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&ptr) })
}

fn xkb_lib() -> Option<&'static XkbLib> {
    static LIB: OnceLock<Option<XkbLib>> = OnceLock::new();
    LIB.get_or_init(|| {
        // SAFETY: loads `libxkbcommon.so.0` once and resolves standard C API symbols.
        unsafe {
            let handle = libc::dlopen(
                c"libxkbcommon.so.0".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            );
            if handle.is_null() {
                return None;
            }
            let lib = XkbLib {
                xkb_context_new: load_sym(handle, c"xkb_context_new")?,
                xkb_context_unref: load_sym(handle, c"xkb_context_unref")?,
                xkb_keymap_new_from_buffer: load_sym(handle, c"xkb_keymap_new_from_buffer")?,
                xkb_keymap_unref: load_sym(handle, c"xkb_keymap_unref")?,
                xkb_state_new: load_sym(handle, c"xkb_state_new")?,
                xkb_state_unref: load_sym(handle, c"xkb_state_unref")?,
                xkb_state_update_mask: load_sym(handle, c"xkb_state_update_mask")?,
                xkb_state_mod_name_is_active: load_sym(handle, c"xkb_state_mod_name_is_active")?,
                xkb_state_key_get_utf8: load_sym(handle, c"xkb_state_key_get_utf8")?,
            };
            Some(lib)
        }
    })
    .as_ref()
}

/// Raw `wl_keyboard.modifiers` state, retained so replacing the keymap
/// preserves any modifiers already held or locked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RawModifiers {
    depressed: u32,
    latched: u32,
    locked: u32,
    group: u32,
}

impl RawModifiers {
    fn effective(self) -> u32 {
        self.depressed | self.latched | self.locked
    }

    fn mods(self) -> Mods {
        let eff = self.effective();
        Mods {
            shift: (eff & MOD_SHIFT) != 0,
            ctrl: (eff & MOD_CTRL) != 0,
            alt: (eff & MOD_MOD1) != 0,
            logo: (eff & MOD_MOD4) != 0,
        }
    }
}

struct XkbKeymapHandle {
    xkb: &'static XkbLib,
    context: *mut XkbContext,
    keymap: *mut XkbKeymap,
    state: *mut XkbState,
}

impl XkbKeymapHandle {
    fn from_bytes(text: &[u8]) -> Option<Self> {
        let xkb = xkb_lib()?;
        // SAFETY: plain libxkbcommon calls on pointers it returned, each
        // checked for NULL before use; `text` outlives the call that copies it.
        unsafe {
            let context = (xkb.xkb_context_new)(XKB_CONTEXT_NO_FLAGS);
            if context.is_null() {
                return None;
            }
            let keymap = (xkb.xkb_keymap_new_from_buffer)(
                context,
                text.as_ptr().cast::<c_char>(),
                text.len(),
                XKB_KEYMAP_FORMAT_TEXT_V1,
                XKB_KEYMAP_COMPILE_NO_FLAGS,
            );
            if keymap.is_null() {
                (xkb.xkb_context_unref)(context);
                return None;
            }
            let state = (xkb.xkb_state_new)(keymap);
            if state.is_null() {
                (xkb.xkb_keymap_unref)(keymap);
                (xkb.xkb_context_unref)(context);
                return None;
            }
            Some(Self {
                xkb,
                context,
                keymap,
                state,
            })
        }
    }

    fn set_modifiers(&mut self, raw: RawModifiers) {
        // SAFETY: `state` is live for `self`'s lifetime.
        unsafe {
            let _ = (self.xkb.xkb_state_update_mask)(
                self.state,
                raw.depressed,
                raw.latched,
                raw.locked,
                0,
                0,
                raw.group,
            );
        }
    }

    fn mods(&self) -> Mods {
        let active = |name: &[u8]| {
            // SAFETY: `name` is one of libxkbcommon's NUL-terminated names.
            unsafe {
                (self.xkb.xkb_state_mod_name_is_active)(
                    self.state,
                    name.as_ptr().cast::<c_char>(),
                    XKB_STATE_MODS_EFFECTIVE,
                ) > 0
            }
        };
        Mods {
            shift: active(XKB_MOD_NAME_SHIFT),
            ctrl: active(XKB_MOD_NAME_CTRL),
            alt: active(XKB_MOD_NAME_ALT),
            logo: active(XKB_MOD_NAME_LOGO),
        }
    }

    fn text(&self, code: u32) -> Option<String> {
        let mut buf = [0u8; 64];
        // SAFETY: libxkbcommon writes at most `buf.len()` bytes, NUL included.
        let written = unsafe {
            (self.xkb.xkb_state_key_get_utf8)(
                self.state,
                code + EVDEV_OFFSET,
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len(),
            )
        };
        let written = usize::try_from(written)
            .ok()
            .filter(|n| *n > 0 && *n < buf.len())?;
        printable(std::str::from_utf8(&buf[..written]).ok()?)
    }
}

impl Drop for XkbKeymapHandle {
    fn drop(&mut self) {
        // SAFETY: each pointer was returned by libxkbcommon and is released once.
        unsafe {
            (self.xkb.xkb_state_unref)(self.state);
            (self.xkb.xkb_keymap_unref)(self.keymap);
            (self.xkb.xkb_context_unref)(self.context);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct KeyLevels {
    levels: [Option<char>; 4],
    is_keypad_dual: bool,
}

impl KeyLevels {
    const fn pair(unshifted: char, shifted: char) -> Self {
        Self {
            levels: [Some(unshifted), Some(shifted), None, None],
            is_keypad_dual: false,
        }
    }

    const fn single(ch: char) -> Self {
        Self {
            levels: [Some(ch), None, None, None],
            is_keypad_dual: false,
        }
    }

    fn resolve(self, shift: bool, caps_lock: bool, num_lock: bool, altgr: bool) -> Option<char> {
        if altgr && (self.levels[2].is_some() || self.levels[3].is_some()) {
            return if shift {
                self.levels[3].or(self.levels[2])
            } else {
                self.levels[2]
            };
        }
        if self.is_keypad_dual {
            return if num_lock ^ shift {
                self.levels[1]
            } else {
                self.levels[0]
            };
        }
        if let Some(base) = self.levels[0] {
            if base.is_alphabetic() {
                if shift ^ caps_lock {
                    return self.levels[1].or_else(|| base.to_uppercase().next());
                }
                return Some(base);
            }
        }
        if shift {
            self.levels[1].or(self.levels[0])
        } else {
            self.levels[0]
        }
    }
}

#[derive(Debug, Default)]
struct FallbackKeymap {
    /// Per-group evdev keycode -> parsed XKB levels (index 0 = Group1).
    groups: Vec<HashMap<u32, KeyLevels>>,
}

impl FallbackKeymap {
    fn from_xkb_text(xkb_text: &str) -> Self {
        let stripped = strip_xkb_comments(xkb_text);
        let Some(keycodes_body) = find_section_body(&stripped, "xkb_keycodes") else {
            return Self::default();
        };
        let Some(symbols_body) = find_section_body(&stripped, "xkb_symbols") else {
            return Self::default();
        };
        let keycodes = parse_xkb_keycodes(keycodes_body);
        if keycodes.is_empty() {
            return Self::default();
        }
        Self {
            groups: parse_xkb_symbols(symbols_body, &keycodes),
        }
    }

    fn text(&self, code: u32, raw: RawModifiers) -> Option<String> {
        let eff = raw.effective();
        let shift = (eff & MOD_SHIFT) != 0;
        let caps_lock = (eff & MOD_LOCK) != 0;
        let num_lock = (eff & MOD_MOD2) != 0;
        let altgr = (eff & MOD_MOD5) != 0;

        let group_idx = usize::try_from(raw.group).unwrap_or(0);
        let entry = self
            .groups
            .get(group_idx)
            .and_then(|group| group.get(&code))
            .or_else(|| self.groups.first().and_then(|group| group.get(&code)))
            .copied()
            .or_else(|| us_qwerty_evdev_levels(code));

        let ch = entry?.resolve(shift, caps_lock, num_lock, altgr)?;
        let mut buf = [0u8; 4];
        printable(ch.encode_utf8(&mut buf))
    }
}

enum KeymapBytes {
    Mmap(memmap2::Mmap),
    Owned(Vec<u8>),
}

impl KeymapBytes {
    fn as_text_bytes(&self) -> &[u8] {
        let raw: &[u8] = match self {
            Self::Mmap(map) => map,
            Self::Owned(buf) => buf,
        };
        // XKB keymaps sent over Wayland are NUL-terminated strings.
        raw.split(|byte| *byte == 0).next().unwrap_or(raw)
    }
}

fn read_keymap_bytes(fd: OwnedFd, size: u32) -> Option<KeymapBytes> {
    let len = usize::try_from(size).ok()?.min(MAX_KEYMAP_BYTES);
    if len == 0 {
        return None;
    }
    let mut file = File::from(fd);
    // SAFETY: a private, read-only copy-on-write map of a file the compositor
    // sent for exactly this; nothing writes through it.
    if let Ok(map) = unsafe {
        memmap2::MmapOptions::new()
            .len(len)
            .map_copy_read_only(&file)
    } {
        return Some(KeymapBytes::Mmap(map));
    }
    let _ = file.seek(SeekFrom::Start(0));
    let mut buf = Vec::with_capacity(len.min(64 * 1024));
    file.take(u64::try_from(len).ok()?)
        .read_to_end(&mut buf)
        .ok()?;
    (!buf.is_empty()).then_some(KeymapBytes::Owned(buf))
}

enum KeymapBackend {
    Xkb(XkbKeymapHandle),
    Fallback(FallbackKeymap),
}

/// A compiled keymap and its modifier state. Single-threaded, like the
/// Wayland queue that feeds it.
pub(crate) struct Keymap {
    backend: KeymapBackend,
    raw_mods: RawModifiers,
}

/// Which modifiers are held, for key events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools, reason = "one flag per modifier")]
pub(crate) struct Mods {
    pub(crate) shift: bool,
    pub(crate) ctrl: bool,
    pub(crate) alt: bool,
    pub(crate) logo: bool,
}

impl Keymap {
    /// Pure-Rust US-QWERTY fallback keymap (no `libxkbcommon` dependency).
    pub(crate) fn fallback() -> Self {
        Self {
            backend: KeymapBackend::Fallback(FallbackKeymap::default()),
            raw_mods: RawModifiers::default(),
        }
    }

    /// Pure-Rust XKB text keymap with per-keycode US-QWERTY fallback.
    pub(crate) fn from_xkb_text(xkb_text: &str) -> Self {
        Self {
            backend: KeymapBackend::Fallback(FallbackKeymap::from_xkb_text(xkb_text)),
            raw_mods: RawModifiers::default(),
        }
    }

    /// Compile the XKB text keymap of `size` bytes in `fd`, falling back to
    /// pure-Rust XKB parsing and then US-QWERTY evdev mapping when
    /// `libxkbcommon` is unavailable or fails.
    pub(crate) fn from_fd(fd: OwnedFd, size: u32) -> Self {
        let Some(bytes) = read_keymap_bytes(fd, size) else {
            return Self::fallback();
        };
        let text = bytes.as_text_bytes();
        if let Some(handle) = XkbKeymapHandle::from_bytes(text) {
            return Self {
                backend: KeymapBackend::Xkb(handle),
                raw_mods: RawModifiers::default(),
            };
        }
        let xkb_text = String::from_utf8_lossy(text);
        Self::from_xkb_text(&xkb_text)
    }

    /// Replace the active keymap while preserving any modifiers already held
    /// or locked (e.g. `Modifiers` arriving before `Keymap`, or live layout
    /// updates).
    pub(crate) fn replace(&mut self, mut next: Self) {
        let RawModifiers {
            depressed,
            latched,
            locked,
            group,
        } = self.raw_mods;
        next.set_modifiers(depressed, latched, locked, group);
        *self = next;
    }

    /// `wl_keyboard.modifiers`, as sent.
    pub(crate) fn set_modifiers(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) {
        let raw = RawModifiers {
            depressed,
            latched,
            locked,
            group,
        };
        self.raw_mods = raw;
        if let KeymapBackend::Xkb(handle) = &mut self.backend {
            handle.set_modifiers(raw);
        }
    }

    pub(crate) fn mods(&self) -> Mods {
        match &self.backend {
            KeymapBackend::Xkb(handle) => handle.mods(),
            KeymapBackend::Fallback(_) => self.raw_mods.mods(),
        }
    }

    /// What evdev key `code` types under the current modifiers, if it types
    /// anything printable. Shortcuts (Ctrl, Alt, Super held) type nothing.
    pub(crate) fn text(&self, code: u32) -> Option<String> {
        let mods = self.mods();
        if mods.ctrl || mods.alt || mods.logo {
            return None;
        }
        match &self.backend {
            KeymapBackend::Xkb(handle) => handle.text(code),
            KeymapBackend::Fallback(fallback) => fallback.text(code, self.raw_mods),
        }
    }
}

/// Built-in US-QWERTY Linux evdev keycode table (Tier 3 fallback).
const fn us_qwerty_evdev_levels(code: u32) -> Option<KeyLevels> {
    Some(match code {
        2 => KeyLevels::pair('1', '!'),
        3 => KeyLevels::pair('2', '@'),
        4 => KeyLevels::pair('3', '#'),
        5 => KeyLevels::pair('4', '$'),
        6 => KeyLevels::pair('5', '%'),
        7 => KeyLevels::pair('6', '^'),
        8 => KeyLevels::pair('7', '&'),
        9 => KeyLevels::pair('8', '*'),
        10 => KeyLevels::pair('9', '('),
        11 => KeyLevels::pair('0', ')'),
        12 => KeyLevels::pair('-', '_'),
        13 => KeyLevels::pair('=', '+'),
        16 => KeyLevels::pair('q', 'Q'),
        17 => KeyLevels::pair('w', 'W'),
        18 => KeyLevels::pair('e', 'E'),
        19 => KeyLevels::pair('r', 'R'),
        20 => KeyLevels::pair('t', 'T'),
        21 => KeyLevels::pair('y', 'Y'),
        22 => KeyLevels::pair('u', 'U'),
        23 => KeyLevels::pair('i', 'I'),
        24 => KeyLevels::pair('o', 'O'),
        25 => KeyLevels::pair('p', 'P'),
        26 => KeyLevels::pair('[', '{'),
        27 => KeyLevels::pair(']', '}'),
        30 => KeyLevels::pair('a', 'A'),
        31 => KeyLevels::pair('s', 'S'),
        32 => KeyLevels::pair('d', 'D'),
        33 => KeyLevels::pair('f', 'F'),
        34 => KeyLevels::pair('g', 'G'),
        35 => KeyLevels::pair('h', 'H'),
        36 => KeyLevels::pair('j', 'J'),
        37 => KeyLevels::pair('k', 'K'),
        38 => KeyLevels::pair('l', 'L'),
        39 => KeyLevels::pair(';', ':'),
        40 => KeyLevels::pair('\'', '"'),
        41 => KeyLevels::pair('`', '~'),
        43 => KeyLevels::pair('\\', '|'),
        44 => KeyLevels::pair('z', 'Z'),
        45 => KeyLevels::pair('x', 'X'),
        46 => KeyLevels::pair('c', 'C'),
        47 => KeyLevels::pair('v', 'V'),
        48 => KeyLevels::pair('b', 'B'),
        49 => KeyLevels::pair('n', 'N'),
        50 => KeyLevels::pair('m', 'M'),
        51 => KeyLevels::pair(',', '<'),
        52 => KeyLevels::pair('.', '>'),
        53 => KeyLevels::pair('/', '?'),
        55 => KeyLevels::single('*'),
        57 => KeyLevels::single(' '),
        71 => KeyLevels::single('7'),
        72 => KeyLevels::single('8'),
        73 => KeyLevels::single('9'),
        74 => KeyLevels::single('-'),
        75 => KeyLevels::single('4'),
        76 => KeyLevels::single('5'),
        77 => KeyLevels::single('6'),
        78 => KeyLevels::single('+'),
        79 => KeyLevels::single('1'),
        80 => KeyLevels::single('2'),
        81 => KeyLevels::single('3'),
        82 => KeyLevels::single('0'),
        83 => KeyLevels::single('.'),
        98 => KeyLevels::single('/'),
        117 => KeyLevels::single('='),
        _ => return None,
    })
}

/// Remove `//` line comments and `/* ... */` block comments outside quotes.
fn strip_xkb_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    while let Some(ch) = chars.next() {
        if in_string {
            out.push(ch);
            if ch == '\\' {
                if let Some(escaped) = chars.next() {
                    out.push(escaped);
                }
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
        } else if ch == '/' && chars.peek() == Some(&'/') {
            for next in chars.by_ref() {
                if next == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if ch == '/' && chars.peek() == Some(&'*') {
            let _ = chars.next();
            while let Some(next) = chars.next() {
                if next == '*' && chars.peek() == Some(&'/') {
                    let _ = chars.next();
                    out.push(' ');
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Find the braced body `{ ... }` of an XKB section such as `xkb_keycodes` or `xkb_symbols`.
fn find_section_body<'a>(src: &'a str, keyword: &str) -> Option<&'a str> {
    let bytes = src.as_bytes();
    let mut offset = 0;
    while let Some(rel) = src[offset..].find(keyword) {
        let start = offset + rel;
        let end = start + keyword.len();
        let left_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        offset = end;
        if !(left_ok && right_ok) {
            continue;
        }
        let open_rel = src[end..].find('{')?;
        let open = end + open_rel;
        let close = find_matching_brace(src, open)?;
        return Some(&src[open + 1..close]);
    }
    None
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn find_matching_brace(src: &str, open_idx: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escape = false;
    for (rel, ch) in src[open_idx..].char_indices() {
        if in_string {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(open_idx + rel);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_angle_name(s: &str) -> Option<(&str, &str)> {
    let rest = s.trim_start().strip_prefix('<')?;
    let close = rest.find('>')?;
    Some((&rest[..close], &rest[close + 1..]))
}

/// Parse `<NAME> = code;` and `alias <ALIAS> = <TARGET>;` entries from `xkb_keycodes`.
fn parse_xkb_keycodes(body: &str) -> HashMap<String, u32> {
    let mut codes = HashMap::new();
    let mut aliases = Vec::new();
    for stmt in body.split(';') {
        let stmt = stmt.trim();
        if let Some(rest) = stmt.strip_prefix("alias") {
            if rest.starts_with(char::is_whitespace) {
                if let Some((alias, after)) = extract_angle_name(rest) {
                    if let Some(rhs) = after.trim_start().strip_prefix('=') {
                        if let Some((target, _)) = extract_angle_name(rhs) {
                            aliases.push((alias.to_owned(), target.to_owned()));
                        }
                    }
                }
            }
            continue;
        }
        let Some((name, after)) = extract_angle_name(stmt) else {
            continue;
        };
        let Some(rhs) = after.trim_start().strip_prefix('=') else {
            continue;
        };
        if let Ok(xkb_code) = rhs.trim().parse::<u32>() {
            if let Some(evdev) = xkb_code.checked_sub(EVDEV_OFFSET) {
                codes.insert(name.to_owned(), evdev);
            }
        }
    }
    for (alias, target) in aliases {
        if let Some(&code) = codes.get(&target) {
            codes.entry(alias).or_insert(code);
        }
    }
    codes
}

/// Parse `key <NAME> { ... };` entries from `xkb_symbols`.
fn parse_xkb_symbols(body: &str, keycodes: &HashMap<String, u32>) -> Vec<HashMap<u32, KeyLevels>> {
    let mut groups: Vec<HashMap<u32, KeyLevels>> = Vec::new();
    let bytes = body.as_bytes();
    let mut cursor = 0;
    while let Some(rel) = body[cursor..].find("key") {
        let kw_start = cursor + rel;
        let kw_end = kw_start + 3;
        cursor = kw_end;
        let left_ok = kw_start == 0 || !is_ident_byte(bytes[kw_start - 1]);
        let right_ok = kw_end < bytes.len() && bytes[kw_end].is_ascii_whitespace();
        if !(left_ok && right_ok) {
            continue;
        }
        let Some((name, after_name)) = extract_angle_name(&body[kw_end..]) else {
            continue;
        };
        let after_offset = body.len() - after_name.len();
        let trimmed = after_name.trim_start();
        if !trimmed.starts_with('{') {
            continue;
        }
        let open_idx = after_offset + (after_name.len() - trimmed.len());
        let Some(close_idx) = find_matching_brace(body, open_idx) else {
            break;
        };
        cursor = close_idx + 1;
        let Some(&evdev) = keycodes.get(name) else {
            continue;
        };
        let key_body = &body[open_idx + 1..close_idx];
        record_key_groups(evdev, key_body, &mut groups);
    }
    groups
}

fn record_key_groups(evdev: u32, key_body: &str, groups: &mut Vec<HashMap<u32, KeyLevels>>) {
    let mut next_bare_group = 0usize;
    for item in split_top_level_commas(key_body) {
        if let Some((group_idx, levels)) = parse_symbol_item(item, &mut next_bare_group) {
            if group_idx >= groups.len() {
                groups.resize_with(group_idx + 1, HashMap::new);
            }
            groups[group_idx].insert(evdev, levels);
        }
    }
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut in_string = false;
    for (idx, ch) in s.char_indices() {
        if in_string {
            if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '[' | '{' | '(' => depth += 1,
            ']' | '}' | ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&s[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

fn parse_symbol_item(item: &str, next_bare_group: &mut usize) -> Option<(usize, KeyLevels)> {
    let item = item.trim();
    if let Some(inner) = item.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let group = *next_bare_group;
        *next_bare_group += 1;
        return Some((group, parse_keysym_list(inner)));
    }
    let (lhs, rhs) = item.split_once('=')?;
    let group = parse_symbols_group_lhs(lhs.trim())?;
    let inner = rhs.trim().strip_prefix('[')?.strip_suffix(']')?;
    Some((group, parse_keysym_list(inner)))
}

fn parse_symbols_group_lhs(lhs: &str) -> Option<usize> {
    let rest = lhs
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("symbols"))
        .map(|_| lhs[7..].trim())?;
    let inside = rest.strip_prefix('[')?.strip_suffix(']')?.trim();
    let num_str = inside
        .get(..5)
        .filter(|prefix| prefix.eq_ignore_ascii_case("group"))
        .map_or(inside, |_| inside[5..].trim());
    let group_num: usize = num_str.parse().ok()?;
    (1..=4).contains(&group_num).then_some(group_num - 1)
}

fn parse_keysym_list(list: &str) -> KeyLevels {
    let tokens = split_top_level_commas(list);
    let raw = |idx: usize| tokens.get(idx).map(|s| s.trim());
    let levels = [
        raw(0).and_then(xkb_keysym_name_to_char),
        raw(1).and_then(xkb_keysym_name_to_char),
        raw(2).and_then(xkb_keysym_name_to_char),
        raw(3).and_then(xkb_keysym_name_to_char),
    ];
    let is_keypad_dual =
        levels[0].is_none() && levels[1].is_some() && raw(1).is_some_and(|s| s.starts_with("KP_"));
    KeyLevels {
        levels,
        is_keypad_dual,
    }
}

fn xkb_keysym_name_to_char(sym: &str) -> Option<char> {
    let sym = sym.trim();
    if sym.is_empty() || sym == "NoSymbol" || sym == "VoidSymbol" {
        return None;
    }
    let mut chars = sym.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        return (!ch.is_control()).then_some(ch);
    }
    if let Some(hex) = sym.strip_prefix('U') {
        if (4..=6).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return u32::from_str_radix(hex, 16)
                .ok()
                .and_then(char::from_u32)
                .filter(|c| !c.is_control());
        }
    }
    if let Some(hex) = sym.strip_prefix("0x").or_else(|| sym.strip_prefix("0X")) {
        return u32::from_str_radix(hex, 16)
            .ok()
            .and_then(|v| x11_keysym_to_egui(v).1);
    }
    XKB_NAMED_KEYSYMS
        .iter()
        .find_map(|&(name, ch)| (name == sym).then_some(ch))
}

/// Named X11 keysyms for ASCII punctuation, keypad, and common Latin-1 letters/symbols.
const XKB_NAMED_KEYSYMS: &[(&str, char)] = &[
    ("space", ' '),
    ("exclam", '!'),
    ("quotedbl", '"'),
    ("numbersign", '#'),
    ("dollar", '$'),
    ("percent", '%'),
    ("ampersand", '&'),
    ("apostrophe", '\''),
    ("quoteright", '\''),
    ("parenleft", '('),
    ("parenright", ')'),
    ("asterisk", '*'),
    ("plus", '+'),
    ("comma", ','),
    ("minus", '-'),
    ("period", '.'),
    ("slash", '/'),
    ("colon", ':'),
    ("semicolon", ';'),
    ("less", '<'),
    ("equal", '='),
    ("greater", '>'),
    ("question", '?'),
    ("at", '@'),
    ("bracketleft", '['),
    ("backslash", '\\'),
    ("bracketright", ']'),
    ("asciicircum", '^'),
    ("underscore", '_'),
    ("grave", '`'),
    ("quoteleft", '`'),
    ("braceleft", '{'),
    ("bar", '|'),
    ("braceright", '}'),
    ("asciitilde", '~'),
    ("KP_Space", ' '),
    ("KP_0", '0'),
    ("KP_1", '1'),
    ("KP_2", '2'),
    ("KP_3", '3'),
    ("KP_4", '4'),
    ("KP_5", '5'),
    ("KP_6", '6'),
    ("KP_7", '7'),
    ("KP_8", '8'),
    ("KP_9", '9'),
    ("KP_Add", '+'),
    ("KP_Subtract", '-'),
    ("KP_Multiply", '*'),
    ("KP_Divide", '/'),
    ("KP_Decimal", '.'),
    ("KP_Separator", ','),
    ("KP_Equal", '='),
    ("nobreakspace", '\u{00a0}'),
    ("exclamdown", '¡'),
    ("cent", '¢'),
    ("sterling", '£'),
    ("currency", '¤'),
    ("yen", '¥'),
    ("brokenbar", '¦'),
    ("section", '§'),
    ("diaeresis", '¨'),
    ("copyright", '©'),
    ("ordfeminine", 'ª'),
    ("guillemotleft", '«'),
    ("notsign", '¬'),
    ("registered", '®'),
    ("macron", '¯'),
    ("degree", '°'),
    ("plusminus", '±'),
    ("twosuperior", '²'),
    ("threesuperior", '³'),
    ("acute", '´'),
    ("mu", 'µ'),
    ("paragraph", '¶'),
    ("periodcentered", '·'),
    ("cedilla", '¸'),
    ("onesuperior", '¹'),
    ("masculine", 'º'),
    ("guillemotright", '»'),
    ("onequarter", '¼'),
    ("onehalf", '½'),
    ("threequarters", '¾'),
    ("questiondown", '¿'),
    ("ssharp", 'ß'),
    ("agrave", 'à'),
    ("Agrave", 'À'),
    ("aacute", 'á'),
    ("Aacute", 'Á'),
    ("acircumflex", 'â'),
    ("Acircumflex", 'Â'),
    ("atilde", 'ã'),
    ("Atilde", 'Ã'),
    ("adiaeresis", 'ä'),
    ("Adiaeresis", 'Ä'),
    ("aring", 'å'),
    ("Aring", 'Å'),
    ("ae", 'æ'),
    ("AE", 'Æ'),
    ("ccedilla", 'ç'),
    ("Ccedilla", 'Ç'),
    ("egrave", 'è'),
    ("Egrave", 'È'),
    ("eacute", 'é'),
    ("Eacute", 'É'),
    ("ecircumflex", 'ê'),
    ("Ecircumflex", 'Ê'),
    ("ediaeresis", 'ë'),
    ("Ediaeresis", 'Ë'),
    ("igrave", 'ì'),
    ("Igrave", 'Ì'),
    ("iacute", 'í'),
    ("Iacute", 'Í'),
    ("icircumflex", 'î'),
    ("Icircumflex", 'Î'),
    ("idiaeresis", 'ï'),
    ("Idiaeresis", 'Ï'),
    ("ntilde", 'ñ'),
    ("Ntilde", 'Ñ'),
    ("ograve", 'ò'),
    ("Ograve", 'Ò'),
    ("oacute", 'ó'),
    ("Oacute", 'Ó'),
    ("ocircumflex", 'ô'),
    ("Ocircumflex", 'Ô'),
    ("otilde", 'õ'),
    ("Otilde", 'Õ'),
    ("odiaeresis", 'ö'),
    ("Odiaeresis", 'Ö'),
    ("oslash", 'ø'),
    ("Oslash", 'Ø'),
    ("ugrave", 'ù'),
    ("Ugrave", 'Ù'),
    ("uacute", 'ú'),
    ("Uacute", 'Ú'),
    ("ucircumflex", 'û'),
    ("Ucircumflex", 'Û'),
    ("udiaeresis", 'ü'),
    ("Udiaeresis", 'Ü'),
    ("yacute", 'ý'),
    ("Yacute", 'Ý'),
    ("ydiaeresis", 'ÿ'),
    ("Ydiaeresis", 'Ÿ'),
    ("EuroSign", '€'),
];

/// Map a Linux evdev key code to an `egui::Key` for named keys and shortcuts.
pub(crate) fn evdev_to_egui_key(code: u32) -> Option<egui::Key> {
    Some(match code {
        1 => egui::Key::Escape,
        2 => egui::Key::Num1,
        3 => egui::Key::Num2,
        4 => egui::Key::Num3,
        5 => egui::Key::Num4,
        6 => egui::Key::Num5,
        7 => egui::Key::Num6,
        8 => egui::Key::Num7,
        9 => egui::Key::Num8,
        10 => egui::Key::Num9,
        11 => egui::Key::Num0,
        12 => egui::Key::Minus,
        13 => egui::Key::Equals,
        14 => egui::Key::Backspace,
        15 => egui::Key::Tab,
        16 => egui::Key::Q,
        17 => egui::Key::W,
        18 => egui::Key::E,
        19 => egui::Key::R,
        20 => egui::Key::T,
        21 => egui::Key::Y,
        22 => egui::Key::U,
        23 => egui::Key::I,
        24 => egui::Key::O,
        25 => egui::Key::P,
        26 => egui::Key::OpenBracket,
        27 => egui::Key::CloseBracket,
        28 | 96 => egui::Key::Enter,
        30 => egui::Key::A,
        31 => egui::Key::S,
        32 => egui::Key::D,
        33 => egui::Key::F,
        34 => egui::Key::G,
        35 => egui::Key::H,
        36 => egui::Key::J,
        37 => egui::Key::K,
        38 => egui::Key::L,
        39 => egui::Key::Semicolon,
        40 => egui::Key::Quote,
        41 => egui::Key::Backtick,
        43 => egui::Key::Backslash,
        44 => egui::Key::Z,
        45 => egui::Key::X,
        46 => egui::Key::C,
        47 => egui::Key::V,
        48 => egui::Key::B,
        49 => egui::Key::N,
        50 => egui::Key::M,
        51 => egui::Key::Comma,
        52 => egui::Key::Period,
        53 => egui::Key::Slash,
        57 => egui::Key::Space,
        59 => egui::Key::F1,
        60 => egui::Key::F2,
        61 => egui::Key::F3,
        62 => egui::Key::F4,
        63 => egui::Key::F5,
        64 => egui::Key::F6,
        65 => egui::Key::F7,
        66 => egui::Key::F8,
        67 => egui::Key::F9,
        68 => egui::Key::F10,
        87 => egui::Key::F11,
        88 => egui::Key::F12,
        102 => egui::Key::Home,
        103 => egui::Key::ArrowUp,
        104 => egui::Key::PageUp,
        105 => egui::Key::ArrowLeft,
        106 => egui::Key::ArrowRight,
        107 => egui::Key::End,
        108 => egui::Key::ArrowDown,
        109 => egui::Key::PageDown,
        110 => egui::Key::Insert,
        111 => egui::Key::Delete,
        _ => return None,
    })
}

/// Map an X11 KeySym to an `egui::Key` and/or printable character.
pub(crate) fn x11_keysym_to_egui(sym: u32) -> (Option<egui::Key>, Option<char>) {
    if let Some(mapped) = x11_keypad_keysym(sym) {
        return mapped;
    }
    let key = match sym {
        0xff08 => Some(egui::Key::Backspace),
        0xff09 | 0xfe20 => Some(egui::Key::Tab),
        0xff0d | 0xff8d => Some(egui::Key::Enter),
        0xff1b => Some(egui::Key::Escape),
        0xffff => Some(egui::Key::Delete),
        0xff50 => Some(egui::Key::Home),
        0xff51 => Some(egui::Key::ArrowLeft),
        0xff52 => Some(egui::Key::ArrowUp),
        0xff53 => Some(egui::Key::ArrowRight),
        0xff54 => Some(egui::Key::ArrowDown),
        0xff55 => Some(egui::Key::PageUp),
        0xff56 => Some(egui::Key::PageDown),
        0xff57 => Some(egui::Key::End),
        0xff63 => Some(egui::Key::Insert),
        0x0020 => Some(egui::Key::Space),
        0x0030..=0x0039 => egui::Key::from_name(&char::from(sym as u8).to_string()),
        0x0041..=0x005a => egui::Key::from_name(&char::from(sym as u8).to_string()),
        0x0061..=0x007a => {
            egui::Key::from_name(&char::from((sym as u8).to_ascii_uppercase()).to_string())
        }
        _ => None,
    };
    let ch = if (0x0020..=0x007e).contains(&sym) || (0x00a0..=0x00ff).contains(&sym) {
        char::from_u32(sym)
    } else if sym == 0x20ac {
        Some('€')
    } else if (0x0100_0000..=0x0110_ffff).contains(&sym) {
        // Direct Unicode X11 keysym (0x01000000 | codepoint).
        char::from_u32(sym - 0x0100_0000).filter(|c| !c.is_control())
    } else {
        None
    };
    (key, ch)
}

fn x11_keypad_keysym(sym: u32) -> Option<(Option<egui::Key>, Option<char>)> {
    Some(match sym {
        0xff80 => (Some(egui::Key::Space), Some(' ')),
        0xff89 => (Some(egui::Key::Tab), None),
        0xff95 => (Some(egui::Key::Home), None),
        0xff96 => (Some(egui::Key::ArrowLeft), None),
        0xff97 => (Some(egui::Key::ArrowUp), None),
        0xff98 => (Some(egui::Key::ArrowRight), None),
        0xff99 => (Some(egui::Key::ArrowDown), None),
        0xff9a => (Some(egui::Key::PageUp), None),
        0xff9b => (Some(egui::Key::PageDown), None),
        0xff9c => (Some(egui::Key::End), None),
        0xff9e => (Some(egui::Key::Insert), None),
        0xff9f => (Some(egui::Key::Delete), None),
        0xffaa => (None, Some('*')),
        0xffab => (Some(egui::Key::Plus), Some('+')),
        0xffac => (Some(egui::Key::Comma), Some(',')),
        0xffad => (Some(egui::Key::Minus), Some('-')),
        0xffae => (Some(egui::Key::Period), Some('.')),
        0xffaf => (Some(egui::Key::Slash), Some('/')),
        0xffbd => (Some(egui::Key::Equals), Some('=')),
        0xffb0..=0xffb9 => {
            let digit = char::from(b'0' + (sym - 0xffb0) as u8);
            (egui::Key::from_name(&digit.to_string()), Some(digit))
        }
        _ => return None,
    })
}

/// `text` unless it is empty or a control character (Enter, Tab, Backspace
/// and Escape type those; they arrive as named keys instead).
fn printable(text: &str) -> Option<String> {
    (!text.is_empty() && !text.chars().any(char::is_control)).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::os::fd::{FromRawFd, OwnedFd};

    use super::{evdev_to_egui_key, printable, Keymap, Mods};

    const MOD_SHIFT: u32 = 1 << 0;
    const MOD_LOCK: u32 = 1 << 1;
    const MOD_CTRL: u32 = 1 << 2;
    const MOD_ALT: u32 = 1 << 3;
    const MOD_NUM_LOCK: u32 = 1 << 4;
    const MOD_LOGO: u32 = 1 << 6;

    #[test]
    fn control_characters_are_not_text() {
        assert_eq!(printable("a").as_deref(), Some("a"));
        assert_eq!(printable("É").as_deref(), Some("É"));
        assert_eq!(printable(" ").as_deref(), Some(" "));
        for control in ["", "\r", "\t", "\u{8}", "\u{1b}", "\u{7f}"] {
            assert_eq!(printable(control), None, "{control:?}");
        }
    }

    #[test]
    fn fallback_letters_shift_and_caps_lock_xor() {
        let letters: &[(u32, &str, &str)] = &[
            (30, "a", "A"),
            (48, "b", "B"),
            (46, "c", "C"),
            (32, "d", "D"),
            (18, "e", "E"),
            (33, "f", "F"),
            (34, "g", "G"),
            (35, "h", "H"),
            (23, "i", "I"),
            (36, "j", "J"),
            (37, "k", "K"),
            (38, "l", "L"),
            (50, "m", "M"),
            (49, "n", "N"),
            (24, "o", "O"),
            (25, "p", "P"),
            (16, "q", "Q"),
            (19, "r", "R"),
            (31, "s", "S"),
            (20, "t", "T"),
            (22, "u", "U"),
            (47, "v", "V"),
            (17, "w", "W"),
            (45, "x", "X"),
            (21, "y", "Y"),
            (44, "z", "Z"),
        ];

        let mut km = Keymap::fallback();
        for &(code, lower, _) in letters {
            assert_eq!(km.text(code).as_deref(), Some(lower), "plain code {code}");
        }

        // Shift only -> uppercase.
        km.set_modifiers(MOD_SHIFT, 0, 0, 0);
        for &(code, _, upper) in letters {
            assert_eq!(km.text(code).as_deref(), Some(upper), "shift code {code}");
        }

        // CapsLock only -> uppercase on letters.
        km.set_modifiers(0, 0, MOD_LOCK, 0);
        for &(code, _, upper) in letters {
            assert_eq!(
                km.text(code).as_deref(),
                Some(upper),
                "capslock code {code}"
            );
        }

        // CapsLock XOR Shift -> lowercase on letters.
        km.set_modifiers(MOD_SHIFT, 0, MOD_LOCK, 0);
        for &(code, lower, _) in letters {
            assert_eq!(
                km.text(code).as_deref(),
                Some(lower),
                "shift+capslock code {code}"
            );
        }
    }

    #[test]
    fn fallback_digits_punctuation_space_and_keypad() {
        let non_alpha: &[(u32, &str, &str)] = &[
            (2, "1", "!"),
            (3, "2", "@"),
            (4, "3", "#"),
            (5, "4", "$"),
            (6, "5", "%"),
            (7, "6", "^"),
            (8, "7", "&"),
            (9, "8", "*"),
            (10, "9", "("),
            (11, "0", ")"),
            (12, "-", "_"),
            (13, "=", "+"),
            (26, "[", "{"),
            (27, "]", "}"),
            (43, "\\", "|"),
            (39, ";", ":"),
            (40, "'", "\""),
            (41, "`", "~"),
            (51, ",", "<"),
            (52, ".", ">"),
            (53, "/", "?"),
            (57, " ", " "),
        ];

        let mut km = Keymap::fallback();
        for &(code, plain, _) in non_alpha {
            assert_eq!(km.text(code).as_deref(), Some(plain), "plain code {code}");
        }

        // CapsLock must NOT shift digits or punctuation.
        km.set_modifiers(0, 0, MOD_LOCK, 0);
        for &(code, plain, _) in non_alpha {
            assert_eq!(
                km.text(code).as_deref(),
                Some(plain),
                "capslock must not affect code {code}"
            );
        }

        // Shift shifts digits and punctuation (even with CapsLock).
        km.set_modifiers(MOD_SHIFT, 0, MOD_LOCK, 0);
        for &(code, _, shifted) in non_alpha {
            assert_eq!(km.text(code).as_deref(), Some(shifted), "shift code {code}");
        }

        // Keypad digits and operators.
        km.set_modifiers(0, 0, 0, 0);
        let keypad: &[(u32, &str)] = &[
            (82, "0"),
            (79, "1"),
            (80, "2"),
            (81, "3"),
            (75, "4"),
            (76, "5"),
            (77, "6"),
            (71, "7"),
            (72, "8"),
            (73, "9"),
            (78, "+"),
            (74, "-"),
            (55, "*"),
            (98, "/"),
            (83, "."),
        ];
        for &(code, expected) in keypad {
            assert_eq!(
                km.text(code).as_deref(),
                Some(expected),
                "keypad code {code}"
            );
        }
    }

    #[test]
    fn fallback_modifier_bitmask_and_shortcut_suppression() {
        let mut km = Keymap::fallback();
        assert_eq!(km.mods(), Mods::default());

        km.set_modifiers(MOD_SHIFT | MOD_CTRL, 0, 0, 0);
        assert_eq!(
            km.mods(),
            Mods {
                shift: true,
                ctrl: true,
                alt: false,
                logo: false,
            }
        );
        // Ctrl+V (47), Ctrl+A (30), Ctrl+U (22) must emit no text.
        assert_eq!(km.text(47), None);
        assert_eq!(km.text(30), None);
        assert_eq!(km.text(22), None);

        // Alt and Logo also suppress text, and latched/locked bits contribute.
        km.set_modifiers(0, MOD_ALT, 0, 0);
        assert_eq!(
            km.mods(),
            Mods {
                shift: false,
                ctrl: false,
                alt: true,
                logo: false,
            }
        );
        assert_eq!(km.text(30), None);

        km.set_modifiers(MOD_LOGO, 0, MOD_LOCK, 0);
        assert_eq!(
            km.mods(),
            Mods {
                shift: false,
                ctrl: false,
                alt: false,
                logo: true,
            }
        );
        assert_eq!(km.text(30), None);

        // Clearing modifiers restores normal text.
        km.set_modifiers(0, 0, 0, 0);
        assert_eq!(km.mods(), Mods::default());
        assert_eq!(km.text(47).as_deref(), Some("v"));
    }

    #[test]
    fn fallback_control_keys_never_emit_text() {
        let mut km = Keymap::fallback();
        let control_codes = [
            1,   // Escape
            14,  // Backspace
            15,  // Tab
            28,  // Enter
            96,  // KP_Enter
            102, // Home
            103, // ArrowUp
            104, // PageUp
            105, // ArrowLeft
            106, // ArrowRight
            107, // End
            108, // ArrowDown
            109, // PageDown
            110, // Insert
            111, // Delete
        ];
        for mods in [0, MOD_SHIFT, MOD_LOCK, MOD_SHIFT | MOD_LOCK] {
            km.set_modifiers(mods & MOD_SHIFT, 0, mods & MOD_LOCK, 0);
            for code in control_codes {
                assert_eq!(
                    km.text(code),
                    None,
                    "control key {code} must never emit text (mods={mods:#x})"
                );
            }
        }
    }

    #[test]
    fn xkb_text_parser_handles_german_qwertz_and_french_azerty_and_keysyms() {
        // German QWERTZ excerpt: Y (evdev 21 -> XKB 29) and Z (evdev 44 -> XKB 52) swapped,
        // plus symbols[Group1] form, named keysyms, Unicode Uxxxx keysym, and keypad with NumLock.
        let german_xkb = r#"
            xkb_keymap {
                xkb_keycodes "evdev+aliases(qwertz)" {
                    minimum = 8;
                    maximum = 255;
                    <ESC>  = 9;
                    <AE01> = 10;
                    <AE02> = 11;
                    <AE03> = 12;
                    <AD06> = 29;
                    <AB01> = 52;
                    <KP1>  = 87;
                    alias <DE_Z> = <AD06>;
                };
                xkb_symbols "pc+de" {
                    key <ESC> { [ Escape ] };
                    key <AE01> { [ 1, exclam, onesuperior ] };
                    key <AE02> { [ 2, at, twosuperior ] };
                    key <AE03> { [ 3, sterling, U00E9 ] };
                    key <AD06> {
                        type= "FOUR_LEVEL_ALPHABETIC",
                        symbols[Group1]= [ z, Z, leftarrow, yen ]
                    };
                    key <AB01> { [ y, Y, guillemotright ] };
                    key <KP1>  { [ KP_End, KP_1 ] };
                };
            };
        "#;
        let mut de = Keymap::from_xkb_text(german_xkb);
        // evdev 21 (US 'y') types 'z' in German QWERTZ; evdev 44 (US 'z') types 'y'.
        assert_eq!(de.text(21).as_deref(), Some("z"));
        assert_eq!(de.text(44).as_deref(), Some("y"));
        assert_eq!(de.text(1), None);
        // Unmapped keycode in partial XKB still falls back to US-QWERTY (evdev 30 -> 'a').
        assert_eq!(de.text(30).as_deref(), Some("a"));

        // Shift activates level 1 including named keysyms (`exclam`, `at`, `sterling`).
        de.set_modifiers(MOD_SHIFT, 0, 0, 0);
        assert_eq!(de.text(21).as_deref(), Some("Z"));
        assert_eq!(de.text(44).as_deref(), Some("Y"));
        assert_eq!(de.text(2).as_deref(), Some("!"));
        assert_eq!(de.text(3).as_deref(), Some("@"));
        assert_eq!(de.text(4).as_deref(), Some("£"));

        // CapsLock XOR Shift on parsed XKB alphabetic keys.
        de.set_modifiers(0, 0, MOD_LOCK, 0);
        assert_eq!(de.text(21).as_deref(), Some("Z"));
        assert_eq!(de.text(4).as_deref(), Some("3"));
        de.set_modifiers(MOD_SHIFT, 0, MOD_LOCK, 0);
        assert_eq!(de.text(21).as_deref(), Some("z"));

        // Keypad key with [ KP_End, KP_1 ]: NumLock selects '1'.
        de.set_modifiers(0, 0, MOD_NUM_LOCK, 0);
        assert_eq!(de.text(79).as_deref(), Some("1"));

        // French AZERTY excerpt: A/Q (evdev 30/16) and Z/W (evdev 44/17) swapped + U00E9 ('é').
        let french_xkb = r#"
            xkb_keymap {
                xkb_keycodes "evdev+aliases(azerty)" {
                    <AE02> = 11;
                    <AD01> = 24;
                    <AD02> = 25;
                    <AC01> = 38;
                    <AB01> = 52;
                };
                xkb_symbols "pc+fr" {
                    key <AE02> { [ U00E9, 2 ] };
                    key <AD01> { [ a, A ] };
                    key <AD02> { [ z, Z ] };
                    key <AC01> {
                        symbols[Group1] = [ q, Q ]
                    };
                    key <AB01> { [ w, W ] };
                };
            };
        "#;
        let mut fr = Keymap::from_xkb_text(french_xkb);
        assert_eq!(fr.text(16).as_deref(), Some("a")); // physical Q -> 'a'
        assert_eq!(fr.text(30).as_deref(), Some("q")); // physical A -> 'q'
        assert_eq!(fr.text(17).as_deref(), Some("z")); // physical W -> 'z'
        assert_eq!(fr.text(44).as_deref(), Some("w")); // physical Z -> 'w'
        assert_eq!(fr.text(3).as_deref(), Some("é")); // U00E9
        fr.set_modifiers(MOD_SHIFT, 0, 0, 0);
        assert_eq!(fr.text(16).as_deref(), Some("A"));
        assert_eq!(fr.text(3).as_deref(), Some("2"));
    }

    #[test]
    fn keymap_replacement_preserves_active_modifier_mask() {
        // Modifiers arrive before Keymap (e.g., user already holding Shift or Ctrl).
        let mut km = Keymap::fallback();
        km.set_modifiers(MOD_SHIFT, 0, MOD_LOCK, 0);
        assert!(km.mods().shift);
        assert_eq!(km.text(30).as_deref(), Some("a")); // Shift XOR CapsLock

        let french_xkb = r#"
            xkb_keymap {
                xkb_keycodes "evdev" { <AD01> = 24; };
                xkb_symbols "fr" { key <AD01> { [ a, A ] }; };
            };
        "#;
        km.replace(Keymap::from_xkb_text(french_xkb));
        assert!(km.mods().shift, "Shift must survive keymap replacement");
        assert_eq!(
            km.text(16).as_deref(),
            Some("a"),
            "CapsLock XOR Shift must survive keymap replacement"
        );

        // Ctrl held across replacement back to fallback.
        km.set_modifiers(MOD_CTRL, 0, 0, 0);
        km.replace(Keymap::fallback());
        assert!(km.mods().ctrl, "Ctrl must survive reset to fallback");
        assert_eq!(km.text(47), None, "Ctrl+V must remain suppressed");
    }

    #[test]
    fn from_fd_reads_non_mmapable_pipe_and_handles_empty_fd() {
        // Non-mmapable pipe exercises the bounded File::read fallback path.
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let mut write_file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fds[1]) });
        let payload = b"xkb_keymap { xkb_keycodes { <AD01> = 24; }; xkb_symbols { key <AD01> { [ a, A ] }; }; };\0";
        write_file.write_all(payload).unwrap();
        drop(write_file);

        let km = Keymap::from_fd(read_fd, u32::try_from(payload.len()).unwrap());
        // Works whether Tier 1 (libxkbcommon) or Tier 2 (pure-Rust XKB) compiled it.
        assert_eq!(km.text(16).as_deref(), Some("a"));

        // Empty / zero-size fd always falls back cleanly to US-QWERTY.
        let mut fds2 = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds2.as_mut_ptr()) }, 0);
        let read_fd2 = unsafe { OwnedFd::from_raw_fd(fds2[0]) };
        let _write_fd2 = unsafe { OwnedFd::from_raw_fd(fds2[1]) };
        let km2 = Keymap::from_fd(read_fd2, 0);
        assert_eq!(km2.text(16).as_deref(), Some("q"));

        // Verify punctuation/function keys in evdev_to_egui_key.
        assert_eq!(evdev_to_egui_key(12), Some(egui::Key::Minus));
        assert_eq!(evdev_to_egui_key(59), Some(egui::Key::F1));
    }

    #[test]
    fn xkb_level3_altgr_and_level4_shift_altgr_and_x11_keypad_translate() {
        use super::{x11_keysym_to_egui, MOD_MOD5};

        let de_altgr_xkb = r#"
            xkb_keymap {
                xkb_keycodes "evdev" {
                    <AD01> = 24;
                    <AD03> = 26;
                    <AE07> = 16;
                    <AE08> = 17;
                    <AE09> = 18;
                    <AE10> = 19;
                    <AD12> = 35;
                };
                xkb_symbols "pc+de" {
                    key <AD01> { [ q, Q, at, U03A9 ] };
                    key <AD03> { [ e, E, EuroSign, cent ] };
                    key <AE07> { [ 7, slash, braceleft, seveneighths ] };
                    key <AE08> { [ 8, parenleft, bracketleft, trademark ] };
                    key <AE09> { [ 9, parenright, bracketright, plusminus ] };
                    key <AE10> { [ 0, equal, braceright, degree ] };
                    key <AD12> { [ plus, asterisk, asciitilde, macron ] };
                };
            };
        "#;
        let mut de = Keymap::from_xkb_text(de_altgr_xkb);
        // AltGr (Mod5 = 1 << 7) must not be treated as Alt shortcut suppression.
        de.set_modifiers(MOD_MOD5, 0, 0, 0);
        assert!(!de.mods().alt);
        assert_eq!(de.text(16).as_deref(), Some("@"));
        assert_eq!(de.text(18).as_deref(), Some("€"));
        assert_eq!(de.text(8).as_deref(), Some("{"));
        assert_eq!(de.text(9).as_deref(), Some("["));
        assert_eq!(de.text(10).as_deref(), Some("]"));
        assert_eq!(de.text(11).as_deref(), Some("}"));
        assert_eq!(de.text(27).as_deref(), Some("~"));

        // Shift + AltGr selects Level 4.
        de.set_modifiers(MOD_SHIFT | MOD_MOD5, 0, 0, 0);
        assert_eq!(de.text(16).as_deref(), Some("Ω"));
        assert_eq!(de.text(18).as_deref(), Some("¢"));
        assert_eq!(de.text(11).as_deref(), Some("°"));

        // X11 keypad digits, operators, navigation, and classic EuroSign.
        assert_eq!(
            x11_keysym_to_egui(0xffb0),
            (Some(egui::Key::Num0), Some('0'))
        );
        assert_eq!(
            x11_keysym_to_egui(0xffb9),
            (Some(egui::Key::Num9), Some('9'))
        );
        assert_eq!(
            x11_keysym_to_egui(0xffae),
            (Some(egui::Key::Period), Some('.'))
        );
        assert_eq!(x11_keysym_to_egui(0xffaa), (None, Some('*')));
        assert_eq!(x11_keysym_to_egui(0xff95), (Some(egui::Key::Home), None));
        assert_eq!(x11_keysym_to_egui(0x20ac), (None, Some('€')));
    }
}
