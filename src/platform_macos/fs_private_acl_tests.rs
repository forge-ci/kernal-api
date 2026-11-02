//! Native tests for the held-file ACL query.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::time::Duration;

fn grant_acl(path: &Path, acl: &str) {
    let spec = crate::SpawnSpec::new("/bin/chmod")
        .arg("+a")
        .arg(acl)
        .arg(path.as_os_str());
    let output = crate::run_bounded_command(spec, Duration::from_secs(5), 8192)
        .expect("chmod must finish within the deadline");
    assert!(output.exit.is_success(), "chmod did not add the ACL");
}

#[test]
fn open_file_acl_rejects_grants_and_stays_bound_after_replacement() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let original_path = directory.path().join("artifact");
    let original = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&original_path)
        .expect("create original");
    super::ensure_no_extended_acl(&original).expect("original without ACL");

    std::fs::rename(&original_path, directory.path().join("moved")).expect("rename original");
    let replacement = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&original_path)
        .expect("create replacement");
    grant_acl(&original_path, "everyone allow read");
    super::ensure_no_extended_acl(&original).expect("original handle remains ACL-free");
    assert_eq!(
        super::ensure_no_extended_acl(&replacement)
            .expect_err("replacement ACL must be rejected")
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
}

#[test]
fn open_file_acl_rejects_inherited_grants() {
    let directory = tempfile::tempdir().expect("temporary directory");
    grant_acl(
        directory.path(),
        "everyone allow list,search,file_inherit,directory_inherit",
    );
    let child = directory.path().join("child");
    std::fs::create_dir(&child).expect("create child");
    let held = File::open(&child).expect("open child");
    let Err(error) = super::ensure_no_extended_acl(&held) else {
        // Passes on hosted Intel and Apple Silicon runners; when it does not,
        // say what the filesystem actually recorded so the host can be judged.
        panic!(
            "inherited ACL must be rejected; {}",
            acl_listing(directory.path(), &child)
        );
    };
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
}

/// `ls -lde` of the parent and child plus the effective uid, for failures.
fn acl_listing(parent: &Path, child: &Path) -> String {
    let spec = crate::SpawnSpec::new("/bin/ls")
        .arg("-lde")
        .arg(parent.as_os_str())
        .arg(child.as_os_str());
    let listing = crate::run_bounded_command(spec, Duration::from_secs(5), 8192)
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_else(|error| format!("ls failed: {error}"));
    // SAFETY: geteuid has no preconditions and only reads process credentials.
    let euid = unsafe { libc::geteuid() };
    format!("euid {euid}; filesystem reports:\n{listing}")
}
