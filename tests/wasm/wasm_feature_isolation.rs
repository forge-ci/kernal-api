//! Structural manifest guard: ordinary users must not inherit the sketch host.
//! Parses `Cargo.toml` with the `toml` dev-dependency so the check does not
//! depend on formatting, and so `build.rs` stays free of build-dependencies.

use toml::Value;

fn manifest() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let raw = std::fs::read_to_string(&path).expect("read Cargo.toml");
    toml::from_str(&raw).expect("parse Cargo.toml")
}

#[test]
fn wasm_engine_is_opt_in_and_not_part_of_full() {
    let manifest = manifest();
    let features = manifest
        .get("features")
        .and_then(Value::as_table)
        .expect("Cargo.toml is missing [features]");
    let sketch_host = features
        .get("wasm-sketch-host")
        .and_then(Value::as_array)
        .expect("wasm-sketch-host must be an array feature");
    let has = |name| sketch_host.iter().any(|value| value.as_str() == Some(name));
    assert!(
        has("dep:wasmtime") && has("dep:wasmparser"),
        "wasm-sketch-host must opt into wasmtime and wasmparser"
    );
    let full_has_host = features
        .get("full")
        .and_then(Value::as_array)
        .is_some_and(|full| {
            full.iter()
                .any(|value| value.as_str() == Some("wasm-sketch-host"))
        });
    assert!(!full_has_host, "full must not opt into wasm-sketch-host");

    let dependencies = manifest
        .get("dependencies")
        .and_then(Value::as_table)
        .expect("Cargo.toml is missing [dependencies]");
    assert!(
        !dependencies.contains_key("wasmtime-wasi"),
        "ambient wasmtime-wasi must not be a direct dependency"
    );
    let wasmtime = dependencies
        .get("wasmtime")
        .and_then(Value::as_table)
        .expect("wasmtime must be an optional table dependency");
    assert!(
        wasmtime.get("version").and_then(Value::as_str) == Some("=48.0.11")
            && wasmtime.get("default-features").and_then(Value::as_bool) == Some(false)
            && wasmtime.get("optional").and_then(Value::as_bool) == Some(true),
        "wasmtime must remain exact-pinned, optional, and defaults-disabled"
    );
}
