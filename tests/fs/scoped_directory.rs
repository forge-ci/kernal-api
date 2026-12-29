use kernal_api::fs::{ContextPathKind, ScopedDirectory, ScopedOpenOptions, TemporaryDirectory};
use kernal_api::NormalizedPath;

#[test]
fn a_scoped_directory_rejects_parent_escape() {
    let scratch = TemporaryDirectory::new().unwrap();
    let root = NormalizedPath::new(scratch.path());
    let child = root.join("child");
    std::fs::create_dir(&child).unwrap();
    std::fs::write(root.join("outside"), b"outside").unwrap();

    let directory = ScopedDirectory::open(child).unwrap();
    let mut options = ScopedOpenOptions::new();
    options.write(true).create_new(true).no_follow();
    directory.open_with("inside", &options).unwrap();
    assert_eq!(
        directory.path_kind("inside").unwrap(),
        ContextPathKind::RegularFile
    );

    let mut options = ScopedOpenOptions::new();
    options.read(true).no_follow();
    assert!(directory.open_with("../outside", &options).is_err());
}
