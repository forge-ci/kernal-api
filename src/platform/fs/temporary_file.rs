//! Owned native temporary files with atomic rename-into-place publication.

use std::{
    fmt,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use super::temporary::validate_prefix;

/// A newly created, exclusively owned regular file that is deleted on drop.
///
/// Creation uses the private temporary-file backend: the file is created
/// exclusively (never overwriting a live entry) with a 16-character generated
/// suffix, at most 65536 collision attempts, and owner-only `0600`
/// permissions on Unix (subject to umask). The open handle stays readable,
/// writable and seekable through [`Self::as_file`], [`Self::as_file_mut`] or
/// the `Read`/`Write`/`Seek` implementations.
///
/// [`Self::persist`] renames the file over a destination atomically on Linux,
/// macOS and Windows; [`Self::keep`] transfers the path to the caller without
/// renaming. Dropping the guard removes the file best-effort; use
/// [`Self::close`] to observe the removal error.
///
/// The selected parent must be trusted. This is not a filesystem sandbox, and
/// temporary names are collision avoidance, not security tokens.
pub struct TemporaryFile {
    inner: tempfile::NamedTempFile,
}

impl fmt::Debug for TemporaryFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TemporaryFile")
            .field("path", &self.path())
            .finish_non_exhaustive()
    }
}

impl TemporaryFile {
    /// Create under the operating system's temporary directory.
    ///
    /// # Errors
    /// Reports native creation failures. No existing file is overwritten.
    pub fn new() -> io::Result<Self> {
        Self::in_directory(&std::env::temp_dir(), "kernal-")
    }

    /// Create directly under an existing caller-selected parent, so a later
    /// [`Self::persist`] stays a same-filesystem rename. Relative parents
    /// become absolute at creation. Prefix rules match
    /// [`super::TemporaryDirectory::in_directory`]: UTF-8, at most 128 bytes,
    /// no separators, NUL, control characters or Windows filename/drive
    /// metacharacters. Empty prefixes are allowed.
    ///
    /// # Errors
    /// Invalid prefixes fail with `InvalidInput` before any filesystem
    /// operation. Native errors, including a missing parent, are returned
    /// unchanged.
    pub fn in_directory(parent: &Path, prefix: &str) -> io::Result<Self> {
        validate_prefix(prefix, "invalid temporary-file prefix")?;
        let parent = std::path::absolute(parent)?;
        let inner = tempfile::Builder::new()
            .prefix(prefix)
            .rand_bytes(16)
            .tempfile_in(parent)?;
        Ok(Self { inner })
    }

    /// Create an anonymous temporary file under the operating system's
    /// temporary directory. See [`temporary_file`].
    ///
    /// # Errors
    /// Reports native creation failures.
    pub fn anonymous() -> io::Result<File> {
        temporary_file()
    }

    /// Create an anonymous temporary file directly under `parent`. See
    /// [`temporary_file`] for the per-host removal guarantee.
    ///
    /// # Errors
    /// Reports native creation failures, including a missing parent.
    pub fn anonymous_in_directory(parent: &Path) -> io::Result<File> {
        tempfile::tempfile_in(parent)
    }

    /// The absolute owned file path. Do not replace or rename it while this
    /// guard owns cleanup.
    pub fn path(&self) -> &Path {
        self.inner.path()
    }

    /// The open read/write handle.
    pub fn as_file(&self) -> &File {
        self.inner.as_file()
    }

    /// The open read/write handle, mutably.
    pub fn as_file_mut(&mut self) -> &mut File {
        self.inner.as_file_mut()
    }

    /// Rename the file to `dest`, atomically replacing an existing regular
    /// file there: `rename(2)` on Linux and macOS, `MoveFileExW` with
    /// `MOVEFILE_REPLACE_EXISTING` on Windows. Readers observe either the old
    /// or the new contents, never a partial file. `dest` must be on the same
    /// filesystem; create the guard with [`Self::in_directory`] beside it.
    /// The returned handle refers to the published file. Flush or
    /// `sync_all` before persisting if durability matters.
    ///
    /// # Errors
    /// On failure the guard is returned inside the error, still owning
    /// cleanup, so the caller can retry or drop it.
    pub fn persist(self, dest: &Path) -> Result<File, TemporaryFilePersistError> {
        self.inner
            .persist(dest)
            .map_err(|failure| TemporaryFilePersistError {
                error: failure.error,
                file: Self {
                    inner: failure.file,
                },
            })
    }

    /// Close the handle and transfer the existing path to the caller,
    /// disabling automatic cleanup.
    ///
    /// # Errors
    /// On failure the guard is returned inside the error, still owning
    /// cleanup.
    pub fn keep(self) -> Result<PathBuf, TemporaryFilePersistError> {
        match self.inner.keep() {
            Ok((file, path)) => {
                drop(file);
                Ok(path)
            }
            Err(failure) => Err(TemporaryFilePersistError {
                error: failure.error,
                file: Self {
                    inner: failure.file,
                },
            }),
        }
    }

    /// Close the handle and remove the file, reporting native errors.
    ///
    /// # Errors
    /// Reports filesystem removal errors.
    pub fn close(self) -> io::Result<()> {
        self.inner.close()
    }
}

impl AsRef<Path> for TemporaryFile {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

impl Read for TemporaryFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.as_file_mut().read(buf)
    }
}

impl Write for TemporaryFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.as_file_mut().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.as_file_mut().flush()
    }
}

impl Seek for TemporaryFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.as_file_mut().seek(pos)
    }
}

/// A failed [`TemporaryFile::persist`] or [`TemporaryFile::keep`]: the native
/// error plus the guard, which still owns cleanup.
#[derive(Debug)]
pub struct TemporaryFilePersistError {
    /// The native error.
    pub error: io::Error,
    /// The guard that was not published; dropping it removes the file.
    pub file: TemporaryFile,
}

impl fmt::Display for TemporaryFilePersistError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "failed to persist temporary file {}: {}",
            self.file.path().display(),
            self.error
        )
    }
}

impl std::error::Error for TemporaryFilePersistError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

impl From<TemporaryFilePersistError> for io::Error {
    fn from(failure: TemporaryFilePersistError) -> Self {
        failure.error
    }
}

/// Create an anonymous temporary file under the operating system's temporary
/// directory. It has no name a caller can rely on and disappears when the
/// last handle closes.
///
/// On Linux it is created with `O_TMPFILE` where the filesystem supports it,
/// otherwise created and unlinked immediately, as on macOS; it never has a
/// visible directory entry after this returns. On Windows a name cannot be
/// removed while open, so the file is opened delete-on-close and the entry
/// lingers until the handle is dropped.
///
/// # Errors
/// Reports native creation failures.
pub fn temporary_file() -> io::Result<File> {
    tempfile::tempfile()
}
