use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The symbol and snapshot APIs identify Linux ELF artifacts by their GNU
    // build ID. Managed clang/lld does not add the distro GCC default, so make
    // this artifact contract explicit for the requested target (not the host).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg=-Wl,--build-id=sha1");
        if std::env::var_os("CARGO_FEATURE_TAURI_WEBVIEW").is_some() {
            link_linux_webkitgtk();
        }
    }
    // Names this build's REL-009 release sidecar (#649).
    println!(
        "cargo:rustc-env=KERNAL_API_BUILD_TARGET={}",
        std::env::var("TARGET").expect("cargo always sets TARGET for build.rs")
    );
    let manifest_path = Path::new(
        &std::env::var_os("CARGO_MANIFEST_DIR")
            .expect("cargo always sets CARGO_MANIFEST_DIR for build.rs"),
    )
    .join("conpty-sidecar.sha256.toml");
    println!("cargo:rerun-if-changed={}", manifest_path.display());
    let rendered = render_hash_table(&read_manifest(&manifest_path));
    let out_dir = std::env::var_os("OUT_DIR").expect("cargo always sets OUT_DIR for build.rs");
    std::fs::write(
        Path::new(&out_dir).join("conpty_sidecar_hashes.rs"),
        rendered,
    )?;
    Ok(())
}

fn link_linux_webkitgtk() {
    let host = std::env::var("HOST").unwrap_or_default();
    let target = std::env::var("TARGET").unwrap_or_default();
    let same_target = host == target || std::env::var_os("PKG_CONFIG_ALLOW_CROSS").is_some();
    if same_target {
        if let Ok(output) = std::process::Command::new("pkg-config")
            .args(["--libs", "gtk+-3.0", "webkit2gtk-4.1"])
            .output()
        {
            if output.status.success() {
                let flags = String::from_utf8_lossy(&output.stdout);
                for token in flags.split_whitespace() {
                    if let Some(dir) = token.strip_prefix("-L") {
                        println!("cargo:rustc-link-search=native={dir}");
                    } else if let Some(lib) = token.strip_prefix("-l") {
                        println!("cargo:rustc-link-lib={lib}");
                    }
                }
                return;
            }
        }
    }
    for lib in [
        "webkit2gtk-4.1",
        "gtk-3",
        "gdk-3",
        "cairo",
        "gio-2.0",
        "gobject-2.0",
        "glib-2.0",
    ] {
        println!("cargo:rustc-link-lib={lib}");
    }
}

#[derive(Default)]
struct ParsedManifest {
    x64: Option<(String, u64)>,
    arm64: Option<(String, u64)>,
    x86: Option<(String, u64)>,
    arm: Option<(String, u64)>,
}

fn read_manifest(path: &Path) -> ParsedManifest {
    std::fs::read_to_string(path)
        .map(|raw| parse_manifest(&raw))
        .unwrap_or_default()
}

/// Parses the generated `[asset.<arch>]` / `key = value` manifest with `std`
/// only, so consumers never compile a TOML parser for the build script.
fn parse_manifest(raw: &str) -> ParsedManifest {
    let mut parsed = ParsedManifest::default();
    let mut section: Option<&str> = None;
    let mut sha: Option<String> = None;
    let mut size: u64 = 0;
    let mut flush = |section: Option<&str>, sha: &mut Option<String>, size: &mut u64| {
        let slot = match section {
            Some("x64") => &mut parsed.x64,
            Some("arm64") => &mut parsed.arm64,
            Some("x86") => &mut parsed.x86,
            Some("arm") => &mut parsed.arm,
            _ => return,
        };
        if let Some(sha) = sha.take() {
            *slot = Some((sha, *size));
        }
        *size = 0;
    };
    for line in raw.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            flush(section, &mut sha, &mut size);
            section = header.trim().strip_prefix("asset.");
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "sha256" => {
                sha = value
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .map(str::to_owned);
            }
            "size_bytes" => size = value.parse().unwrap_or_default(),
            _ => {}
        }
    }
    flush(section, &mut sha, &mut size);
    parsed
}

fn render_hash_table(parsed: &ParsedManifest) -> String {
    let mut output = String::from(
        "pub(super) struct ExpectedAsset {\n    pub sha256_hex: &'static str,\n    pub size_bytes: u64,\n}\n\n",
    );
    for (name, value) in [
        ("EXPECTED_X64", &parsed.x64),
        ("EXPECTED_ARM64", &parsed.arm64),
        ("EXPECTED_X86", &parsed.x86),
        ("EXPECTED_ARM", &parsed.arm),
    ] {
        let body = value.as_ref().map_or_else(
            || "None".to_owned(),
            |(sha, size)| {
                format!("Some(ExpectedAsset {{ sha256_hex: \"{sha}\", size_bytes: {size} }})")
            },
        );
        output.push_str(&format!(
            "#[allow(dead_code)]\npub(super) const {name}: Option<ExpectedAsset> = {body};\n"
        ));
    }
    output
}
