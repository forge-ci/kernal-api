#![cfg(feature = "fs")]

//! The walkdir-parity traversal controls of a directory walk: post-order,
//! pruning while iterating, bounded open handles, sorted order and a minimum
//! depth (kernal-api#673).

use std::fs;
use std::path::Path;

use kernal_api::platform::fs::{DirectoryWalk, DirectoryWalkIter, DirectoryWalkParallelism};
use kernal_api::NormalizedPath;

/// `root/{a/{x, y/{z}}, b, c/{w}}`
fn tree(root: &NormalizedPath) {
    fs::create_dir_all(root.join("a/y")).unwrap();
    fs::create_dir_all(root.join("c")).unwrap();
    fs::write(root.join("a/x"), "x").unwrap();
    fs::write(root.join("a/y/z"), "z").unwrap();
    fs::write(root.join("b"), "b").unwrap();
    fs::write(root.join("c/w"), "w").unwrap();
}

fn spell(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap().to_string_lossy();
    if relative.is_empty() {
        ".".to_owned()
    } else {
        relative.replace('\\', "/")
    }
}

fn order(root: &Path, walk: DirectoryWalkIter) -> Vec<String> {
    walk.map(|item| spell(root, item.unwrap().path())).collect()
}

const MODES: [DirectoryWalkParallelism; 3] = [
    DirectoryWalkParallelism::Sequential,
    DirectoryWalkParallelism::SharedPool,
    DirectoryWalkParallelism::DedicatedPool { threads: 2 },
];

#[test]
fn sorted_walks_are_deterministic_pre_order_in_every_mode() {
    let dir = tempfile::tempdir().unwrap();
    let root = NormalizedPath::new(dir.path());
    tree(&root);
    for mode in MODES {
        let walk = DirectoryWalk::new(root.clone())
            .parallelism(mode)
            .sort_by_file_name()
            .walk();
        assert_eq!(
            order(&root, walk),
            [".", "a", "a/x", "a/y", "a/y/z", "b", "c", "c/w"],
            "{mode:?}"
        );
    }
}

#[test]
fn contents_first_yields_each_directory_after_its_contents() {
    let dir = tempfile::tempdir().unwrap();
    let root = NormalizedPath::new(dir.path());
    tree(&root);
    // contents_first runs depth-first whatever the parallelism says.
    for mode in MODES {
        let walk = DirectoryWalk::new(root.clone())
            .parallelism(mode)
            .sorted(true)
            .contents_first(true)
            .walk();
        assert_eq!(
            order(&root, walk),
            ["a/x", "a/y/z", "a/y", "a", "b", "c/w", "c", "."],
            "{mode:?}"
        );
    }
}

#[test]
fn min_depth_omits_shallow_entries_but_still_descends() {
    let dir = tempfile::tempdir().unwrap();
    let root = NormalizedPath::new(dir.path());
    tree(&root);
    for mode in MODES {
        let walk = DirectoryWalk::new(root.clone())
            .parallelism(mode)
            .sorted(true)
            .min_depth(2)
            .walk();
        assert_eq!(
            order(&root, walk),
            ["a/x", "a/y", "a/y/z", "c/w"],
            "{mode:?}"
        );
    }
    let walk = DirectoryWalk::new(root.clone())
        .sorted(true)
        .contents_first(true)
        .min_depth(1)
        .walk();
    assert_eq!(
        order(&root, walk),
        ["a/x", "a/y/z", "a/y", "a", "b", "c/w", "c"]
    );
}

/// Walk sorted, calling `skip_current_dir` right after yielding any path in
/// `skip_after`.
fn skipping(root: &Path, walk: DirectoryWalk, skip_after: &[&str]) -> Vec<String> {
    let mut walk = walk.sorted(true).walk();
    let mut seen = Vec::new();
    while let Some(item) = walk.next() {
        let path = spell(root, item.unwrap().path());
        if skip_after.contains(&path.as_str()) {
            walk.skip_current_dir();
        }
        seen.push(path);
    }
    seen
}

#[test]
fn skip_current_dir_after_a_directory_prunes_its_subtree() {
    let dir = tempfile::tempdir().unwrap();
    let root = NormalizedPath::new(dir.path());
    tree(&root);
    for mode in MODES {
        let walk = DirectoryWalk::new(root.clone()).parallelism(mode);
        assert_eq!(
            skipping(&root, walk, &["a"]),
            [".", "a", "b", "c", "c/w"],
            "{mode:?}"
        );
    }
}

#[test]
fn skip_current_dir_after_a_file_skips_the_rest_of_its_parent() {
    let dir = tempfile::tempdir().unwrap();
    let root = NormalizedPath::new(dir.path());
    tree(&root);
    for mode in MODES {
        let walk = DirectoryWalk::new(root.clone()).parallelism(mode);
        assert_eq!(
            skipping(&root, walk, &["a/x"]),
            [".", "a", "a/x", "b", "c", "c/w"],
            "{mode:?}"
        );
    }
}

#[test]
fn skip_current_dir_under_contents_first_still_yields_the_directory() {
    let dir = tempfile::tempdir().unwrap();
    let root = NormalizedPath::new(dir.path());
    tree(&root);
    let walk = DirectoryWalk::new(root.clone()).contents_first(true);
    // After `a/x`, the rest of `a` (the whole `a/y` subtree) is skipped, but
    // `a` itself is still owed.
    assert_eq!(
        skipping(&root, walk, &["a/x"]),
        ["a/x", "a", "b", "c/w", "c", "."]
    );
}

#[test]
fn max_open_bounds_handles_without_changing_the_walk() {
    let dir = tempfile::tempdir().unwrap();
    let root = NormalizedPath::new(dir.path());
    let mut deep = root.clone();
    for level in 0..6 {
        deep = deep.join(format!("d{level}"));
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("file"), "f").unwrap();
    }
    let unbounded = order(
        &root,
        DirectoryWalk::new(root.clone())
            .parallelism(DirectoryWalkParallelism::Sequential)
            .sorted(true)
            .walk(),
    );
    for open in [0, 1, 2, 3] {
        let bounded = order(
            &root,
            DirectoryWalk::new(root.clone())
                .sorted(true)
                .max_open(open)
                .walk(),
        );
        assert_eq!(bounded, unbounded, "max_open({open})");
    }
    assert_eq!(unbounded.len(), 13);
}

#[test]
fn an_unreadable_root_is_one_error_item() {
    let dir = tempfile::tempdir().unwrap();
    let missing = NormalizedPath::new(dir.path()).join("missing");
    for mode in MODES {
        let items: Vec<_> = DirectoryWalk::new(missing.clone())
            .parallelism(mode)
            .walk()
            .collect();
        assert_eq!(items.len(), 1, "{mode:?}");
        let error = items.into_iter().next().unwrap().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound, "{mode:?}");
    }
}
