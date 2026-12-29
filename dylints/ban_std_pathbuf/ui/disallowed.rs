// edition:2021
#![allow(unused)]

use std::io;
use std::path::{Path, PathBuf};

// 1. Explicit PathBuf in type annotation, struct field, and fn signature.
struct Holder {
    direct: PathBuf,
}

fn explicit_sig(input: PathBuf) -> PathBuf {
    let local: PathBuf = input;
    local
}

// 2. Generic / nested PathBuf.
fn nested_generics(
    a: Vec<PathBuf>,
    b: Option<PathBuf>,
    c: Result<PathBuf, io::Error>,
    d: (String, PathBuf),
) {
    let _ = (a, b, c, d);
}

// 3. Type alias and functions returning aliased PathBuf.
type Reg = PathBuf;
type RegList = Vec<PathBuf>;

fn returns_alias(r: Reg) -> Reg {
    r
}

struct AliasField {
    items: RegList,
}

// 4. Inferred method producers.
fn inferred_methods(dir: &Path, entry: std::fs::DirEntry) {
    let a = dir.to_path_buf();
    let b = dir.join("x");
    let c = dir.with_extension("o");
    let d = dir.with_file_name("f");
    let e = entry.path();
    let _ = (a, b, c, d, e);
}

// 5. Inferred std function producers.
fn inferred_std_producers(p: &Path) -> io::Result<()> {
    let a = std::env::current_dir()?;
    let b = std::env::current_exe()?;
    let c = std::env::temp_dir();
    let d = std::fs::canonicalize(p)?;
    let e = std::fs::read_link(p)?;
    let _ = (a, b, c, d, e);
    Ok(())
}

// 6. Pattern bindings and partially inferred collections.
fn pattern_bindings(p: &Path) {
    if let Ok(resolved) = std::fs::canonicalize(p) {
        let _ = resolved;
    }
    let v: Vec<_> = vec![p.join("child")];
    let _ = v;
}

// Associated PathBuf paths & constructors.
fn pathbuf_constructors() {
    let _ = PathBuf::new();
    let _ = PathBuf::from("abc");
    let f: fn(&'static str) -> PathBuf = PathBuf::from;
    let _ = f;
}

fn main() {}
