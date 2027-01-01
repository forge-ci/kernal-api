//! macOS half of the `lsm-store` feature.

use std::path::Path;

/// Default number of table files the store keeps open.
pub(crate) const CACHED_FILE_LIMIT: usize = 150;

/// Makes a directory's entries durable.
pub(crate) fn sync_directory(path: &Path) -> std::io::Result<()> {
    std::fs::File::open(path)?.sync_all()
}
