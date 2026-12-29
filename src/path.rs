//! Canonical platform-aware normalized path representation and helpers.
//!
//! [`NormalizedPath`] normalizes `.` and `..` components lexically at
//! construction time (without touching the filesystem), interns storage behind
//! `Arc<Path>` + `Arc<str>` + a cached 64-bit `key_hash`, and dispatches
//! platform normalization rules via [`crate::platform::host::TargetOs::current`]
//! so this module remains 100% host-neutral.
//!
//! [`NativeCallPath`] is a dedicated boundary wrapper for direct OS/FFI calls
//! (such as Win32 `\\?\` extended-length paths escaping `MAX_PATH`) whose raw
//! native spelling must be preserved verbatim rather than normalized.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::convert::Infallible;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::io;
use std::ops::Deref;
use std::path::{Component, Path, PathBuf, StripPrefixError};
use std::str::FromStr;
use std::sync::Arc;

use crate::platform::host::TargetOs;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// A normalized, platform-aware, cheaply cloneable path representation.
///
/// Internal storage is `Arc<Path>` + `Arc<str>` + cached `key_hash: u64`:
/// - `Clone` performs only two atomic reference-count bumps and a `u64` copy.
/// - `Hash` writes the cached `key_hash` in O(1) without allocating or
///   re-scanning the path.
/// - `PartialEq` / `Eq` / `Ord` compare the precomputed platform-aware `key`
///   (verbatim-prefix-stripped, slash-normalized, and case-folded on
///   case-insensitive platforms), rejecting unequal keys in O(1) via `key_hash`.
///
/// # Why `std::borrow::Borrow<Path>` is intentionally NOT implemented
///
/// `std::borrow::Borrow<T>` requires that `Eq`, `Ord`, and `Hash` for the
/// owned type produce identical results to `Eq`, `Ord`, and `Hash` for `&T`.
/// `NormalizedPath` intentionally normalizes `.` / `..`, strips Windows `\\?\`
/// extended-length prefixes, normalizes separators, and folds case on
/// Windows/macOS in its equality and hash key, whereas `Path` compares raw
/// byte/component spellings. Implementing `Borrow<Path>` would violate the
/// trait contract and silently corrupt lookups in `HashMap`, `HashSet`, and
/// `BTreeMap`. Use [`AsRef<Path>`], [`Deref<Target = Path>`], or
/// [`NormalizedPath::as_path`] for borrowed path access, and look up keys with
/// `&NormalizedPath`.
#[derive(Debug, Clone)]
pub struct NormalizedPath {
    /// Lexically normalized path preserving original casing.
    path: Arc<Path>,
    /// Pre-computed `normalize_for_key(&path)` result.
    key: Arc<str>,
    /// Pre-computed 64-bit FNV-1a hash of `key`.
    key_hash: u64,
}

impl Default for NormalizedPath {
    fn default() -> Self {
        Self::empty()
    }
}

impl fmt::Display for NormalizedPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.path.display().fmt(f)
    }
}

impl FromStr for NormalizedPath {
    type Err = Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self::new(s))
    }
}

impl PartialEq for NormalizedPath {
    fn eq(&self, other: &Self) -> bool {
        self.key_hash == other.key_hash && self.key == other.key
    }
}

impl PartialEq<PathBuf> for NormalizedPath {
    fn eq(&self, other: &PathBuf) -> bool {
        self == &Self::new(other)
    }
}

impl PartialEq<NormalizedPath> for PathBuf {
    fn eq(&self, other: &NormalizedPath) -> bool {
        other == self
    }
}

impl PartialEq<Path> for NormalizedPath {
    fn eq(&self, other: &Path) -> bool {
        self == &Self::new(other)
    }
}

impl PartialEq<&Path> for NormalizedPath {
    fn eq(&self, other: &&Path) -> bool {
        self == *other
    }
}

impl PartialEq<NormalizedPath> for Path {
    fn eq(&self, other: &NormalizedPath) -> bool {
        other == self
    }
}

impl PartialEq<NormalizedPath> for &Path {
    fn eq(&self, other: &NormalizedPath) -> bool {
        other == *self
    }
}

impl PartialEq<&NormalizedPath> for Path {
    fn eq(&self, other: &&NormalizedPath) -> bool {
        *other == self
    }
}

impl PartialEq<&PathBuf> for NormalizedPath {
    fn eq(&self, other: &&PathBuf) -> bool {
        self == *other
    }
}

impl PartialEq<&NormalizedPath> for PathBuf {
    fn eq(&self, other: &&NormalizedPath) -> bool {
        *other == self
    }
}

impl Eq for NormalizedPath {}

impl Hash for NormalizedPath {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.key_hash);
    }
}

impl PartialOrd for NormalizedPath {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for NormalizedPath {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key.cmp(&other.key)
    }
}

impl NormalizedPath {
    /// Create a new normalized path from any `AsRef<Path>`.
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self::new_for_os(path.as_ref(), TargetOs::current())
    }

    fn new_for_os(raw: &Path, os: TargetOs) -> Self {
        let normalized = normalize_pathbuf(raw);
        let key_str = normalize_for_key_from_normalized(&normalized, os);
        let key_hash = fnv1a_64(key_str.as_bytes());
        let key: Arc<str> = Arc::from(key_str);
        let path: Arc<Path> = Arc::from(normalized);
        Self {
            path,
            key,
            key_hash,
        }
    }

    /// Create an empty normalized path.
    #[must_use]
    pub fn empty() -> Self {
        Self::new("")
    }

    /// Ingest a raw `PathBuf` crossing an OS or FFI boundary into a
    /// [`NormalizedPath`].
    #[must_use]
    pub fn from_os_boundary(path: PathBuf) -> Self {
        Self::new(path)
    }

    /// Ingest the path of a [`std::fs::DirEntry`] directly into a
    /// [`NormalizedPath`].
    #[must_use]
    pub fn from_dir_entry(entry: &std::fs::DirEntry) -> Self {
        Self::from_os_boundary(entry.path())
    }

    /// Construct a [`NormalizedPath`] from a sequence of [`Component`]s.
    #[must_use]
    pub fn from_components<'a>(components: impl IntoIterator<Item = Component<'a>>) -> Self {
        let collected: PathBuf = components.into_iter().collect();
        Self::new(collected)
    }

    /// Return the current working directory as a [`NormalizedPath`].
    ///
    /// # Errors
    ///
    /// Returns the underlying `std::env::current_dir` error.
    pub fn current_dir() -> io::Result<Self> {
        std::env::current_dir().map(Self::from_os_boundary)
    }

    /// Return the full path of the current running executable as a
    /// [`NormalizedPath`].
    ///
    /// # Errors
    ///
    /// Returns the underlying `std::env::current_exe` error.
    pub fn current_exe() -> io::Result<Self> {
        std::env::current_exe().map(Self::from_os_boundary)
    }

    /// Return the operating system's temporary directory as a
    /// [`NormalizedPath`].
    #[must_use]
    pub fn temp_dir() -> Self {
        Self::from_os_boundary(std::env::temp_dir())
    }

    /// Canonicalize `path` on the filesystem and return a [`NormalizedPath`].
    ///
    /// # Errors
    ///
    /// Returns the underlying `std::fs::canonicalize` error.
    pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<Self> {
        std::fs::canonicalize(path).map(Self::from_os_boundary)
    }

    /// Read the target of symbolic link `path` as a [`NormalizedPath`].
    ///
    /// # Errors
    ///
    /// Returns the underlying `std::fs::read_link` error.
    pub fn read_link(path: impl AsRef<Path>) -> io::Result<Self> {
        std::fs::read_link(path).map(Self::from_os_boundary)
    }

    /// Make `path` absolute without resolving symlinks and return a
    /// [`NormalizedPath`].
    ///
    /// # Errors
    ///
    /// Returns the underlying `std::path::absolute` error.
    pub fn absolute(path: impl AsRef<Path>) -> io::Result<Self> {
        std::path::absolute(path).map(Self::from_os_boundary)
    }

    /// Split a `PATH`-style environment variable value into normalized paths.
    #[must_use]
    pub fn split_paths(paths: &(impl AsRef<OsStr> + ?Sized)) -> Vec<Self> {
        std::env::split_paths(paths)
            .map(Self::from_os_boundary)
            .collect()
    }

    /// Returns the underlying lexically normalized `&Path`.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.path
    }

    /// Returns the precomputed platform-aware comparison key.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Returns the comparison key as `Option<&str>` for drop-in compatibility
    /// with callers migrating from `zccache-core`.
    #[must_use]
    pub fn case_key(&self) -> Option<&str> {
        Some(&self.key)
    }

    /// Returns the cached 64-bit FNV-1a hash of [`Self::key`].
    #[must_use]
    pub const fn key_hash(&self) -> u64 {
        self.key_hash
    }

    /// Convert back to an owned normalized `PathBuf`.
    ///
    /// Because internal storage is `Arc<Path>`, this allocates a fresh
    /// `PathBuf`. Prefer [`Self::as_path`] when a borrow suffices.
    #[must_use]
    pub fn into_path_buf(self) -> PathBuf {
        self.path.to_path_buf()
    }

    /// Join a path segment onto this normalized path.
    #[must_use]
    pub fn join(&self, path: impl AsRef<Path>) -> Self {
        Self::new(self.path.join(path))
    }

    /// Return a copy of this path with its extension replaced by `extension`.
    #[must_use]
    pub fn with_extension(&self, extension: impl AsRef<OsStr>) -> Self {
        Self::new(self.path.with_extension(extension))
    }

    /// Return a copy of this path with its file name replaced by `file_name`.
    #[must_use]
    pub fn with_file_name(&self, file_name: impl AsRef<OsStr>) -> Self {
        Self::new(self.path.with_file_name(file_name))
    }

    /// Return the parent directory of this path as a [`NormalizedPath`], or
    /// `None` if this path terminates in a root or prefix or is empty.
    #[must_use]
    pub fn parent_normalized(&self) -> Option<Self> {
        self.path.parent().map(Self::new)
    }

    /// Return whether this path is contained beneath `base`, using the same
    /// platform-aware representation as equality and hashing.
    ///
    /// Parsing the normalized keys back into paths preserves component
    /// boundaries, avoiding string-prefix false positives such as `/include2`
    /// beneath `/include`.
    #[must_use]
    pub fn starts_with(&self, base: impl AsRef<Path>) -> bool {
        let base = Self::new(base);
        Path::new(self.key.as_ref()).starts_with(Path::new(base.key.as_ref()))
    }

    /// Remove a normalized component prefix from this path.
    ///
    /// Inherent so callers do not fall through `Deref<Target = Path>` to
    /// `Path::strip_prefix`, which compares raw spelling and disagrees with
    /// case-folding and Windows verbatim-prefix normalization.
    ///
    /// # Errors
    ///
    /// Returns [`StripPrefixError`] if `base` is not a normalized prefix of
    /// `self`.
    pub fn strip_prefix(&self, base: impl AsRef<Path>) -> Result<&Path, StripPrefixError> {
        let base = Self::new(base);
        Path::new(self.key.as_ref()).strip_prefix(Path::new(base.key.as_ref()))
    }
}

impl AsRef<Path> for NormalizedPath {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

impl AsRef<OsStr> for NormalizedPath {
    fn as_ref(&self) -> &OsStr {
        self.as_path().as_os_str()
    }
}

impl Deref for NormalizedPath {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        self.as_path()
    }
}

impl From<&NormalizedPath> for NormalizedPath {
    fn from(path: &NormalizedPath) -> Self {
        path.clone()
    }
}

impl From<NormalizedPath> for OsString {
    fn from(path: NormalizedPath) -> Self {
        path.as_os_str().to_os_string()
    }
}

impl From<PathBuf> for NormalizedPath {
    fn from(path: PathBuf) -> Self {
        Self::new(path)
    }
}

impl From<&PathBuf> for NormalizedPath {
    fn from(path: &PathBuf) -> Self {
        Self::new(path)
    }
}

impl From<&Path> for NormalizedPath {
    fn from(path: &Path) -> Self {
        Self::new(path)
    }
}

impl From<OsString> for NormalizedPath {
    fn from(path: OsString) -> Self {
        Self::new(path)
    }
}

impl From<&OsStr> for NormalizedPath {
    fn from(path: &OsStr) -> Self {
        Self::new(path)
    }
}

impl From<Cow<'_, Path>> for NormalizedPath {
    fn from(path: Cow<'_, Path>) -> Self {
        Self::new(path.as_ref())
    }
}

impl From<String> for NormalizedPath {
    fn from(path: String) -> Self {
        Self::new(path)
    }
}

impl From<&str> for NormalizedPath {
    fn from(path: &str) -> Self {
        Self::new(path)
    }
}

impl From<&String> for NormalizedPath {
    fn from(path: &String) -> Self {
        Self::new(path)
    }
}

impl<P: AsRef<Path>> FromIterator<P> for NormalizedPath {
    fn from_iter<T: IntoIterator<Item = P>>(iter: T) -> Self {
        let mut buf = PathBuf::new();
        for segment in iter {
            buf.push(segment);
        }
        Self::new(buf)
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for NormalizedPath {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.path.serialize(serializer)
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for NormalizedPath {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        PathBuf::deserialize(deserializer).map(Self::new)
    }
}

/// An owned path prepared for a direct native OS / FFI call whose exact
/// spelling must be preserved verbatim.
///
/// On Windows, [`crate::platform::fs::native_call_path`] produces an
/// extended-length `\\?\...` absolute path to escape `MAX_PATH` limits without
/// requiring the final file to exist. Unlike [`NormalizedPath`],
/// `NativeCallPath` never strips `\\?\`, never folds case, and never rewrites
/// separators.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct NativeCallPath {
    path: PathBuf,
}

impl NativeCallPath {
    /// Wrap a raw OS path verbatim without normalization.
    #[allow(dead_code)]
    pub(crate) fn from_raw(path: PathBuf) -> Self {
        Self { path }
    }

    /// Wrap a borrowed path verbatim without normalization.
    #[allow(dead_code)]
    pub(crate) fn from_path(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
        }
    }

    /// Canonicalize `parent` and append `name` verbatim, preserving any
    /// platform extended-length prefix (such as Win32 `\\?\`).
    ///
    /// # Errors
    ///
    /// Returns the underlying `std::fs::canonicalize` error.
    #[allow(dead_code)]
    pub(crate) fn from_canonical_parent_and_name(parent: &Path, name: &OsStr) -> io::Result<Self> {
        Ok(Self {
            path: std::fs::canonicalize(parent)?.join(name),
        })
    }

    /// Borrow the verbatim native path.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.path
    }

    /// Append a child component verbatim without normalizing or stripping
    /// extended-length prefixes.
    #[allow(dead_code)]
    #[must_use]
    pub(crate) fn join(&self, name: impl AsRef<OsStr>) -> Self {
        Self {
            path: self.path.join(name.as_ref()),
        }
    }

    /// Convert this native call path into a [`NormalizedPath`] for application
    /// storage, comparison, or cache keying.
    #[must_use]
    pub fn into_normalized(self) -> NormalizedPath {
        NormalizedPath::from_os_boundary(self.path)
    }
}

impl AsRef<Path> for NativeCallPath {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

impl AsRef<OsStr> for NativeCallPath {
    fn as_ref(&self) -> &OsStr {
        self.as_path().as_os_str()
    }
}

impl Deref for NativeCallPath {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        self.as_path()
    }
}

impl fmt::Display for NativeCallPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.path.display().fmt(f)
    }
}

impl PartialEq<Path> for NativeCallPath {
    fn eq(&self, other: &Path) -> bool {
        self.path.as_path() == other
    }
}

impl PartialEq<&Path> for NativeCallPath {
    fn eq(&self, other: &&Path) -> bool {
        self.path.as_path() == *other
    }
}

impl PartialEq<NativeCallPath> for Path {
    fn eq(&self, other: &NativeCallPath) -> bool {
        self == other.path.as_path()
    }
}

impl PartialEq<NormalizedPath> for NativeCallPath {
    fn eq(&self, other: &NormalizedPath) -> bool {
        self.path.as_path() == other.as_path()
    }
}

impl PartialEq<NativeCallPath> for NormalizedPath {
    fn eq(&self, other: &NativeCallPath) -> bool {
        self.as_path() == other.as_path()
    }
}

fn normalize_pathbuf(path: &Path) -> PathBuf {
    let mut components = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(Component::Normal(_)) = components.last() {
                    components.pop();
                } else {
                    components.push(component);
                }
            }
            _ => components.push(component),
        }
    }
    components.iter().collect()
}

/// Normalize a path by resolving `.` and `..` components without touching the
/// filesystem (no symlink resolution).
///
/// This is intentionally not `canonicalize()`: we avoid filesystem access and
/// symlink resolution for performance and determinism.
#[must_use]
pub fn normalize(path: &Path) -> NormalizedPath {
    NormalizedPath::new(path)
}

/// Normalize a path into a stable string key for hashing and comparisons.
///
/// Avoids filesystem access, strips Windows extended-length prefixes,
/// normalizes separators, and folds case on case-insensitive platforms.
#[must_use]
pub fn normalize_for_key(path: &Path) -> String {
    normalize_for_key_on(path, TargetOs::current())
}

fn normalize_for_key_on(path: &Path, os: TargetOs) -> String {
    let normalized = normalize_pathbuf(path);
    normalize_for_key_from_normalized(&normalized, os)
}

fn normalize_for_key_from_normalized(normalized: &Path, os: TargetOs) -> String {
    if matches!(os, TargetOs::Linux) {
        // Zero-copy `OsString::into_string()` when valid UTF-8.
        normalized
            .to_path_buf()
            .into_os_string()
            .into_string()
            .unwrap_or_else(|os_str| os_str.to_string_lossy().into_owned())
    } else {
        let stripped = strip_verbatim_prefix_on(normalized, os);
        case_fold_on(&stripped, os).to_string_lossy().into_owned()
    }
}

/// Longest Unix socket path every supported host accepts: `sun_path` holds 104
/// bytes on macOS and 108 on Linux. Longer endpoints need a compact path.
pub const PORTABLE_SOCKET_PATH_MAX: usize = 100;

/// Return a compact, stable 16-hex-char identifier for a path.
///
/// Intended for filesystem-derived runtime names such as Windows named pipes
/// where the full normalized path may be too long or contain invalid
/// characters. Not a cryptographic digest.
#[must_use]
pub fn stable_path_id(path: &Path) -> String {
    let key = normalize_for_key(path);
    let hash = fnv1a_64(key.as_bytes());
    format!("{hash:016x}")
}

/// Convert an MSYS2/Git Bash style path to a native Windows path.
///
/// `/c/Users/foo` -> `C:\Users\foo`
///
/// On non-Windows platforms, returns the input unchanged.
/// On Windows, only converts paths matching the MSYS pattern `/<letter>/...`.
/// Already-native paths (e.g., `C:\...`) pass through unchanged.
#[must_use]
pub fn normalize_msys_path(path: &str) -> String {
    normalize_msys_path_on(path, TargetOs::current())
}

fn normalize_msys_path_on(path: &str, os: TargetOs) -> String {
    match from_msys_on(Path::new(path), os) {
        Some(converted) => {
            let mut text = converted.to_string_lossy().into_owned();
            // `from_msys_on` renders the bare-drive form (`/c`) as `C:\`;
            // the historical contract here is `C:` (a drive-relative path).
            if path.len() == 2 {
                text.pop();
            }
            text
        }
        None => path.to_string(),
    }
}

/// Strip Windows extended-length verbatim prefixes (`\\?\` and `\\?\UNC\`).
///
/// On non-Windows platforms, returns `NormalizedPath::new(path)` unchanged.
#[must_use]
pub fn strip_verbatim_prefix(path: &Path) -> NormalizedPath {
    NormalizedPath::from_os_boundary(strip_verbatim_prefix_on(path, TargetOs::current()))
}

fn strip_verbatim_prefix_on(path: &Path, os: TargetOs) -> PathBuf {
    if !matches!(os, TargetOs::Windows) {
        return path.to_path_buf();
    }
    let text = path.to_string_lossy();
    if let Some(stripped) = text.strip_prefix(r"\\?\") {
        let stripped = if let Some(unc) = stripped.strip_prefix("UNC\\") {
            format!(r"\\{unc}")
        } else {
            stripped.to_string()
        };
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

/// Resolve a compiler path whose leading native root separator was omitted.
/// Windows drive-relative paths are deliberately ambiguous and return `None`.
#[must_use]
pub fn system_root_candidate(path: &Path) -> Option<NormalizedPath> {
    system_root_candidate_on(path, TargetOs::current())
}

fn system_root_candidate_on(path: &Path, os: TargetOs) -> Option<NormalizedPath> {
    match os {
        TargetOs::Linux | TargetOs::Macos => Some(NormalizedPath::new(Path::new("/").join(path))),
        TargetOs::Windows | TargetOs::Other(_) => None,
    }
}

fn case_fold_on(path: &Path, os: TargetOs) -> PathBuf {
    match os {
        TargetOs::Windows => PathBuf::from(
            path.to_string_lossy()
                .replace('\\', "/")
                .to_ascii_lowercase(),
        ),
        TargetOs::Macos => PathBuf::from(path.to_string_lossy().to_lowercase()),
        TargetOs::Linux | TargetOs::Other(_) => path.to_path_buf(),
    }
}

fn from_msys_on(path: &Path, os: TargetOs) -> Option<PathBuf> {
    if !matches!(os, TargetOs::Windows) {
        return None;
    }
    let text = path.to_str()?;
    let rest = text.strip_prefix('/')?;
    let mut chars = rest.chars();
    let drive_char = chars.next()?;
    if !drive_char.is_ascii_alphabetic() {
        return None;
    }
    let drive = drive_char.to_ascii_uppercase();
    let remainder: String = chars.collect();
    if remainder.is_empty() {
        Some(PathBuf::from(format!("{drive}:\\")))
    } else {
        remainder
            .strip_prefix('/')
            .map(|rest| PathBuf::from(format!("{drive}:\\{}", rest.replace('/', "\\"))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn normalized_starts_with_preserves_component_boundaries() {
        let path = NormalizedPath::new("/sdk/include/vector");
        assert!(path.starts_with("/sdk/include"));
        assert!(!path.starts_with("/sdk/inc"));
    }

    #[test]
    fn normalized_strip_prefix_preserves_component_boundaries() {
        let path = NormalizedPath::new("/sdk/include/vector");
        assert_eq!(path.strip_prefix("/sdk/include"), Ok(Path::new("vector")));
        assert!(path.strip_prefix("/sdk/inc").is_err());
    }

    #[test]
    fn normalized_strip_prefix_normalizes_dot_components() {
        let path = NormalizedPath::new("/sdk/include/../include/vector");
        assert_eq!(path.strip_prefix("/sdk/./include"), Ok(Path::new("vector")));
    }

    #[test]
    fn windows_normalization_strips_verbatim_and_folds_case() {
        let a = NormalizedPath::new_for_os(
            Path::new(r"\\?\C:\Users\Builder\include\vector"),
            TargetOs::Windows,
        );
        let b = NormalizedPath::new_for_os(
            Path::new("c:/users/BUILDER/include/vector"),
            TargetOs::Windows,
        );
        assert_eq!(a, b);
        assert_eq!(a.key_hash(), b.key_hash());
        assert_eq!(a.key(), "c:/users/builder/include/vector");

        let unc = strip_verbatim_prefix_on(
            Path::new(r"\\?\UNC\server\share\dir\file.o"),
            TargetOs::Windows,
        );
        assert_eq!(unc, PathBuf::from(r"\\server\share\dir\file.o"));
    }

    #[test]
    fn macos_normalization_folds_case_while_linux_preserves_case() {
        let mac_a = NormalizedPath::new_for_os(
            Path::new("/private/var/folders/T/include/vector"),
            TargetOs::Macos,
        );
        let mac_b = NormalizedPath::new_for_os(
            Path::new("/PRIVATE/VAR/FOLDERS/t/include/vector"),
            TargetOs::Macos,
        );
        assert_eq!(mac_a, mac_b);
        assert_eq!(mac_a.key_hash(), mac_b.key_hash());

        let lin_a = NormalizedPath::new_for_os(Path::new("/usr/include/Vector"), TargetOs::Linux);
        let lin_b = NormalizedPath::new_for_os(Path::new("/usr/include/vector"), TargetOs::Linux);
        assert_ne!(lin_a, lin_b);
    }

    #[test]
    fn normalize_removes_dot_and_resolves_dotdot() {
        assert_eq!(normalize(Path::new("a/./b/c")), Path::new("a/b/c"));
        assert_eq!(normalize(Path::new("a/b/../c")), Path::new("a/c"));
    }

    #[test]
    fn msys_path_conversion_for_windows_and_posix() {
        assert_eq!(
            normalize_msys_path_on("/c/Users/foo/bar", TargetOs::Windows),
            r"C:\Users\foo\bar"
        );
        assert_eq!(
            normalize_msys_path_on("/D/project/build", TargetOs::Windows),
            r"D:\project\build"
        );
        assert_eq!(normalize_msys_path_on("/c", TargetOs::Windows), "C:");
        assert_eq!(
            normalize_msys_path_on("/usr/bin/gcc", TargetOs::Windows),
            "/usr/bin/gcc"
        );
        assert_eq!(
            normalize_msys_path_on("/c/Users/foo/bar", TargetOs::Linux),
            "/c/Users/foo/bar"
        );
        assert_eq!(
            normalize_msys_path_on(r"C:\Users\foo\bar", TargetOs::Windows),
            r"C:\Users\foo\bar"
        );
        assert_eq!(
            normalize_msys_path_on("relative/path", TargetOs::Windows),
            "relative/path"
        );
        assert_eq!(normalize_msys_path_on("", TargetOs::Windows), "");
    }

    #[test]
    fn stable_path_id_matches_cached_key_hash() {
        let raw = Path::new("a/./b/../cache");
        let norm = NormalizedPath::new(raw);
        let id = stable_path_id(raw);
        assert_eq!(id.len(), 16);
        assert_eq!(id, format!("{:016x}", norm.key_hash()));
    }

    #[test]
    fn normalized_path_ergonomic_constructors_and_mutators() {
        let p = NormalizedPath::new("/a/b/file.txt");
        assert_eq!(p.with_extension("rs"), Path::new("/a/b/file.rs"));
        assert_eq!(p.with_file_name("other.md"), Path::new("/a/b/other.md"));
        assert_eq!(p.parent_normalized(), Some(NormalizedPath::new("/a/b")));
        assert_eq!(p.join("../c"), Path::new("/a/b/c"));

        let parsed: NormalizedPath = "/x/./y".parse().expect("infallible");
        assert_eq!(parsed, Path::new("/x/y"));
        assert_eq!(parsed.to_string(), "/x/y");
        assert_eq!(NormalizedPath::default(), NormalizedPath::empty());
        assert_eq!(
            NormalizedPath::from(Cow::Borrowed(Path::new("/cow/./path"))),
            Path::new("/cow/path")
        );
        assert_eq!(
            NormalizedPath::from(OsString::from("/os/./str")),
            Path::new("/os/str")
        );
    }

    #[test]
    fn normalized_path_clone_is_cheap_arc_refcount_bump() {
        use std::time::Instant;

        let p = NormalizedPath::new(
            "/usr/include/c++/13/bits/stl_algobase.h/long/path/segment/for/realism",
        );
        let start = Instant::now();
        let mut sink = Vec::with_capacity(600);
        for _ in 0..600 {
            sink.push(p.clone());
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed.as_millis() < 20,
            "600 NormalizedPath clones took {elapsed:?} (expected Arc refcount bumps)"
        );
        assert_eq!(sink.len(), 600);
    }

    #[test]
    fn normalized_path_works_as_hashmap_key_with_cached_hash() {
        let mut map: HashMap<NormalizedPath, u32> = HashMap::new();
        for i in 0..500 {
            map.insert(NormalizedPath::new(format!("/inc/./h{i:04}.h")), i);
        }
        for i in 0..500 {
            let key = NormalizedPath::new(format!("/inc/h{i:04}.h"));
            assert_eq!(map.get(&key).copied(), Some(i));
        }
    }

    #[test]
    fn native_call_path_preserves_extended_length_prefix_verbatim() {
        let verbatim = NativeCallPath::from_raw(PathBuf::from(r"\\?\C:\Very\Long\Path\file.o"));
        assert!(
            verbatim.as_path().to_string_lossy().starts_with(r"\\?\"),
            "NativeCallPath must preserve Win32 \\\\?\\ prefix verbatim"
        );
        assert_eq!(
            verbatim.as_path(),
            Path::new(r"\\?\C:\Very\Long\Path\file.o")
        );
    }

    #[test]
    fn system_root_candidate_follows_target_os_policy() {
        let rel = Path::new("sdk/header.h");
        assert_eq!(
            system_root_candidate_on(rel, TargetOs::Linux),
            Some(NormalizedPath::new("/sdk/header.h"))
        );
        assert_eq!(
            system_root_candidate_on(rel, TargetOs::Macos),
            Some(NormalizedPath::new("/sdk/header.h"))
        );
        assert_eq!(system_root_candidate_on(rel, TargetOs::Windows), None);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn normalized_path_serde_roundtrip() {
        use serde::de::value::{Error as DeError, StrDeserializer};
        use serde::{Deserialize, Serialize};

        // Serialize via `toml` (a dev-dependency) inside a single-field table
        // so `src/path.rs` stays independent of the JSON adapter boundary.
        struct Wrap {
            p: NormalizedPath,
        }
        impl Serialize for Wrap {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("p", &self.p)?;
                map.end()
            }
        }

        let original = NormalizedPath::new("/a/./b/../c/file.rs");
        let encoded = toml::to_string(&Wrap {
            p: original.clone(),
        })
        .expect("serialize");
        assert_eq!(encoded.trim(), "p = \"/a/c/file.rs\"");

        let decoded =
            NormalizedPath::deserialize(StrDeserializer::<DeError>::new("/a/./b/../c/file.rs"))
                .expect("deserialize");
        assert_eq!(decoded, original);
        assert_eq!(decoded.key_hash(), original.key_hash());
    }
}
