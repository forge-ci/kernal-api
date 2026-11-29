#![cfg(feature = "fs")]

use std::io::{Read, Seek, SeekFrom, Write};

use kernal_api::platform::fs::{temporary_file, TemporaryDirectory, TemporaryFile};

// Issue #638: named and anonymous temporary files behind the facade.
#[test]
fn named_file_is_writable_and_removed_on_drop() {
    let parent = TemporaryDirectory::new().unwrap();
    let mut file = TemporaryFile::in_directory(parent.path(), "stage-").unwrap();
    let path = file.path().to_path_buf();
    assert!(path.is_absolute());
    assert_eq!(path.parent(), Some(parent.path()));
    assert!(path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("stage-"));
    file.write_all(b"payload").unwrap();
    file.flush().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"payload");
    file.as_file_mut().seek(SeekFrom::Start(0)).unwrap();
    let mut read_back = String::new();
    file.as_file().read_to_string(&mut read_back).unwrap();
    assert_eq!(read_back, "payload");
    drop(file);
    assert!(!path.exists());

    let closed = TemporaryFile::new().unwrap();
    let closed_path = closed.path().to_path_buf();
    assert!(closed_path.is_file());
    closed.close().unwrap();
    assert!(!closed_path.exists());
}

#[test]
fn persist_replaces_an_existing_destination() {
    let parent = TemporaryDirectory::new().unwrap();
    let dest = parent.path().join("published");
    std::fs::write(&dest, b"old contents").unwrap();
    let mut staged = TemporaryFile::in_directory(parent.path(), ".publish-").unwrap();
    let staged_path = staged.path().to_path_buf();
    staged.write_all(b"new").unwrap();
    staged.as_file().sync_all().unwrap();
    let mut published = staged.persist(&dest).unwrap();
    assert!(!staged_path.exists());
    assert_eq!(std::fs::read(&dest).unwrap(), b"new");
    published.seek(SeekFrom::Start(0)).unwrap();
    let mut via_handle = Vec::new();
    published.read_to_end(&mut via_handle).unwrap();
    assert_eq!(via_handle, b"new");
    drop(published);
    assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 1);
}

#[test]
fn failed_persist_returns_a_guard_that_still_cleans_up() {
    let parent = TemporaryDirectory::new().unwrap();
    let staged = TemporaryFile::in_directory(parent.path(), "stage-").unwrap();
    let staged_path = staged.path().to_path_buf();
    let failure = staged
        .persist(&parent.path().join("missing").join("dest"))
        .unwrap_err();
    assert_eq!(failure.error.kind(), std::io::ErrorKind::NotFound);
    assert_eq!(failure.file.path(), staged_path);
    assert!(staged_path.exists());
    drop(failure);
    assert!(!staged_path.exists());
}

#[test]
fn keep_transfers_the_path_without_deleting() {
    let parent = TemporaryDirectory::new().unwrap();
    let mut file = TemporaryFile::in_directory(parent.path(), "keep-").unwrap();
    file.write_all(b"kept").unwrap();
    let path = file.keep().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"kept");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn creation_never_reuses_a_name_and_validates_input() {
    let parent = TemporaryDirectory::new().unwrap();
    let first = TemporaryFile::in_directory(parent.path(), "stage-").unwrap();
    let second = TemporaryFile::in_directory(parent.path(), "stage-").unwrap();
    assert_ne!(first.path(), second.path());
    drop((first, second));
    for prefix in ["../escape", "a/b", "a\\b", "..", ".", "bad\0name", "C:"] {
        assert_eq!(
            TemporaryFile::in_directory(parent.path(), prefix)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );
    }
    assert!(TemporaryFile::in_directory(parent.path(), &"x".repeat(129)).is_err());
    assert_eq!(
        TemporaryFile::in_directory(&parent.path().join("missing"), "stage-")
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
}

#[test]
fn anonymous_files_are_usable_and_leave_nothing_behind() {
    let mut file = temporary_file().unwrap();
    file.write_all(b"scratch").unwrap();
    file.seek(SeekFrom::Start(0)).unwrap();
    let mut read_back = Vec::new();
    file.read_to_end(&mut read_back).unwrap();
    assert_eq!(read_back, b"scratch");
    drop(file);
    drop(TemporaryFile::anonymous().unwrap());

    let parent = TemporaryDirectory::new().unwrap();
    let anonymous = TemporaryFile::anonymous_in_directory(parent.path()).unwrap();
    drop(anonymous);
    assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
}
