#![cfg(feature = "fs")]

use std::io::{Read, Seek, SeekFrom, Write};

use kernal_api::platform::fs::{
    hard_link_count, temporary_file, TemporaryDirectory, TemporaryFile,
};
use kernal_api::NormalizedPath;

// Issue #638: named and anonymous temporary files behind the facade.
#[test]
fn named_file_is_writable_and_removed_on_drop() {
    let parent = TemporaryDirectory::new().unwrap();
    let mut file = TemporaryFile::in_directory(parent.path(), "stage-").unwrap();
    let path = NormalizedPath::new(file.path());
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
    let closed_path = NormalizedPath::new(closed.path());
    assert!(closed_path.is_file());
    closed.close().unwrap();
    assert!(!closed_path.exists());
}

#[test]
fn persist_replaces_an_existing_destination() {
    let parent = TemporaryDirectory::new().unwrap();
    let dest = NormalizedPath::new(parent.path()).join("published");
    std::fs::write(&dest, b"old contents").unwrap();
    let mut staged = TemporaryFile::in_directory(parent.path(), ".publish-").unwrap();
    let staged_path = NormalizedPath::new(staged.path());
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
    let staged_path = NormalizedPath::new(staged.path());
    let failure = staged
        .persist(
            NormalizedPath::new(parent.path())
                .join("missing")
                .join("dest"),
        )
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
        TemporaryFile::in_directory(
            &NormalizedPath::new(parent.path()).join("missing"),
            "stage-"
        )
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

// Issue #662: no-clobber publication, fixed suffixes and TemporaryPath.
#[test]
fn persist_noclobber_refuses_an_existing_destination() {
    let parent = TemporaryDirectory::new().unwrap();
    let dest = NormalizedPath::new(parent.path()).join("published");
    let mut first = TemporaryFile::in_directory(parent.path(), "a-").unwrap();
    first.write_all(b"one").unwrap();
    let mut published = first.persist_noclobber(&dest).unwrap();
    assert_eq!(hard_link_count(&dest).unwrap(), 1);
    published.seek(SeekFrom::Start(0)).unwrap();
    let mut via_handle = Vec::new();
    published.read_to_end(&mut via_handle).unwrap();
    assert_eq!(via_handle, b"one");
    drop(published);

    let mut second = TemporaryFile::in_directory(parent.path(), "b-").unwrap();
    second.write_all(b"two").unwrap();
    let staged_path = NormalizedPath::new(second.path());
    let failure = second.persist_noclobber(&dest).unwrap_err();
    assert_eq!(failure.error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(failure.file.path(), staged_path);
    assert!(staged_path.exists());
    assert_eq!(std::fs::read(&dest).unwrap(), b"one");
    drop(failure);
    assert!(!staged_path.exists());
    assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 1);
}

#[test]
fn concurrent_persist_noclobber_has_exactly_one_winner() {
    const RACERS: usize = 8;
    let parent = TemporaryDirectory::new().unwrap();
    let dest = NormalizedPath::new(parent.path()).join("contested");
    let barrier = std::sync::Barrier::new(RACERS);
    let outcomes: Vec<(usize, std::io::Result<()>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..RACERS)
            .map(|index| {
                let mut staged = TemporaryFile::in_directory(parent.path(), "race-").unwrap();
                staged.write_all(index.to_string().as_bytes()).unwrap();
                let (barrier, dest) = (&barrier, &dest);
                scope.spawn(move || {
                    barrier.wait();
                    let outcome = staged
                        .persist_noclobber(dest)
                        .map(drop)
                        .map_err(std::io::Error::from);
                    (index, outcome)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let winners: Vec<usize> = outcomes
        .iter()
        .filter(|(_, outcome)| outcome.is_ok())
        .map(|(index, _)| *index)
        .collect();
    assert_eq!(winners.len(), 1, "{outcomes:?}");
    for (_, outcome) in &outcomes {
        if let Err(error) = outcome {
            assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        }
    }
    assert_eq!(
        std::fs::read_to_string(&dest).unwrap(),
        winners[0].to_string()
    );
    assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 1);
}

#[test]
fn builder_names_carry_a_fixed_prefix_and_suffix() {
    let parent = TemporaryDirectory::new().unwrap();
    let file = TemporaryFile::builder()
        .prefix("state-")
        .suffix(".json")
        .in_directory(parent.path())
        .unwrap();
    let name = file
        .path()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        name.starts_with("state-") && name.ends_with(".json"),
        "{name}"
    );
    assert_eq!(name.len(), "state-".len() + 16 + ".json".len());
    assert_eq!(file.path().parent(), Some(parent.path()));
    let other = TemporaryFile::builder()
        .prefix("state-")
        .suffix(".json")
        .in_directory(parent.path())
        .unwrap();
    assert_ne!(file.path(), other.path());
    drop((file, other));
    for suffix in ["/x", "a\\b", "..", "bad\0", "C:"] {
        assert_eq!(
            TemporaryFile::builder()
                .suffix(suffix)
                .in_directory(parent.path())
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );
    }
    assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
}

#[test]
fn temporary_path_deletes_on_drop_unless_kept_or_persisted() {
    let parent = TemporaryDirectory::new().unwrap();
    let mut file = TemporaryFile::builder()
        .suffix(".bin")
        .in_directory(parent.path())
        .unwrap();
    file.write_all(b"closed").unwrap();
    let path = file.into_temp_path();
    let owned = NormalizedPath::new(path.path());
    assert_eq!(std::fs::read(&owned).unwrap(), b"closed");
    drop(path);
    assert!(!owned.exists());

    let kept = TemporaryFile::in_directory(parent.path(), "keep-")
        .unwrap()
        .into_temp_path()
        .keep()
        .unwrap();
    assert!(kept.exists());
    std::fs::remove_file(&kept).unwrap();

    let dest = NormalizedPath::new(parent.path()).join("published.bin");
    std::fs::write(&dest, b"old").unwrap();
    let staged = TemporaryFile::in_directory(parent.path(), "p-")
        .unwrap()
        .into_temp_path();
    let failure = staged.persist_noclobber(&dest).unwrap_err();
    assert_eq!(failure.error.kind(), std::io::ErrorKind::AlreadyExists);
    failure.path.persist(&dest).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"");
    std::fs::remove_file(&dest).unwrap();
    let staged = TemporaryFile::in_directory(parent.path(), "q-")
        .unwrap()
        .into_temp_path();
    staged.persist_noclobber(&dest).unwrap();
    assert_eq!(hard_link_count(&dest).unwrap(), 1);
    assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 1);
}
