// edition:2021
#![allow(unused)]

use std::path::Path;

fn uses_borrowed_path(p: &Path) -> Option<&Path> {
    let _ = p.file_name();
    let _ = p.extension();
    let _ = p.display();
    p.parent()
}

fn uses_path_new() -> &'static Path {
    Path::new("/usr/bin")
}

fn main() {}
