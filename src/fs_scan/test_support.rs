use std::io;
use std::path::Path;

use crate::NormalizedPath;

pub(crate) fn scratch(label: &str) -> io::Result<NormalizedPath> {
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let root = NormalizedPath::current_dir()?
        .join("target/test-fixtures")
        .join(format!("fs-scan-{label}-{}-{time}", std::process::id()));
    std::fs::create_dir_all(&root)?;
    Ok(root)
}

pub(crate) fn paths(root: &Path) -> Result<Vec<NormalizedPath>, super::ScanError> {
    let root = NormalizedPath::new(root);
    let mut result = Vec::new();
    super::scan_stream(&root, &Default::default(), |entry| {
        result.push(root.join(entry.relative_name));
        true
    })?;
    Ok(result)
}
