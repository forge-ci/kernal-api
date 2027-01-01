//! Windows half of the `lsm-store` feature.

use std::path::Path;

/// Default number of table files the store keeps open.
pub(crate) const CACHED_FILE_LIMIT: usize = 400;

/// Windows offers no way to flush a directory handle opened for reading, so
/// the store relies on the file syncs around it.
#[allow(clippy::unnecessary_wraps)] // One signature on every host.
pub(crate) fn sync_directory(_path: &Path) -> std::io::Result<()> {
    Ok(())
}
