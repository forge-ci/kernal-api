"""Prove the feature graph has the dependency boundaries measured for #3.

The first command in every pair is the RED state: it must *not* find the
optional implementation.  The second is GREEN: enabling its owning feature
must find it.  `cargo tree`, rather than Cargo.lock, is intentional: a lockfile
contains every optional package and therefore cannot prove feature isolation.
Measure normal/build edges: TLS fixtures may use OpenSSL as a dev dependency
without making it part of a default consumer's compilation graph.
"""

from __future__ import annotations

import shlex
import subprocess
import sys
from pathlib import Path

import tomllib

CASES = (
    ("json", "serde_json"),
    ("source-cpp", "tree-sitter"),
    ("source-cpp", "tree-sitter-cpp"),
    ("wasm-sketch-host", "wasmtime"),
    ("ipc", "interprocess"),
    ("tokio-console", "console-subscriber"),
    ("allocator", "mimalloc-pprof"),
    ("crypto-kdf", "hkdf"),
    ("crypto-x25519", "x25519-dalek"),
    ("crypto-aead", "chacha20poly1305"),
    ("secret-bytes", "zeroize"),
    ("http-client", "hyper-tls"),
    ("http-client", "hyper"),
    ("http-client", "openssl-sys"),
    ("http-client-rustls", "hyper-rustls"),
    ("http-client-rustls", "rustls"),
    ("http-client-platform-roots", "rustls-native-certs"),
    ("p2p", "iroh"),
    ("http-server", "hyper"),
    ("http-server", "http-body-util"),
    ("event-stream", "tokio-stream"),
    ("sqlite", "rusqlite"),
    ("lsm-store", "lsm-tree"),
    ("archive", "zip"),
    ("archive", "tar"),
    ("archive", "zstd"),
    ("archive-xz", "lzma-rust2"),
    ("archive-bzip2", "bzip2"),
    ("archive-auth-test-support", "aes"),
    ("http-h2-test-support", "tokio-rustls"),
    ("tauri-webview", "url"),
    ("broker-client", "running-process-protocol"),
    ("broker-client", "interprocess"),
    # The build-script helper's resource compiler is for build scripts only.
    ("build-resources", "embed-resource"),
)

# An application with kernal-api as both a dependency and a build-dependency.
BUILD_RESOURCES_CONSUMER = "tests/build-resources-consumer/Cargo.toml"

SKETCH_AND_WEBVIEW_PACKAGES = {
    "tauri",
    "tauri-runtime",
    "tauri-runtime-wry",
    "wry",
    "webkit2gtk",
    "webview2-com",
    "wasmtime",
    "wasmparser",
    "fp-bindgen",
    "fp-bindgen-support",
    "kernal-api-v1-bindings",
}


def lock_sync_failures() -> list[str]:
    """Catch release bumps before resolving any dependency graphs."""
    manifest = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))["package"]
    paths = subprocess.run(
        ["git", "ls-files", "*Cargo.lock"],
        check=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        capture_output=True,
    ).stdout.splitlines()
    failures = []
    for path in paths:
        packages = tomllib.loads(Path(path).read_text(encoding="utf-8"))["package"]
        for package in packages:
            if package["name"] == manifest["name"] and "source" not in package:
                if package["version"] != manifest["version"]:
                    failures.append(
                        f"dependent lock sync: {path} pins {manifest['name']} {package['version']}; "
                        f"Cargo.toml is {manifest['version']}; run soldr cargo update "
                        f"-p {manifest['name']} --manifest-path {Path(path).with_name('Cargo.toml')}"
                    )
    return failures


def verify_lock_sync() -> None:
    problems = lock_sync_failures()
    if problems:
        raise SystemExit("\n".join(problems))


# Elided third-party runtime crates that must never re-enter `tauri-webview`,
# `gfx-egui`, or `websocket`.
ELIDED_RUNTIME_CRATES = {
    "tauri-webview": {"tao", "wry", "tauri", "tauri-runtime", "tauri-runtime-wry", "gtk", "webkit2gtk"},
    "gfx-egui": {"eframe", "egui-winit", "egui-wgpu", "wgpu", "winit", "xkbcommon-dl"},
    "websocket": {"tokio-tungstenite", "tungstenite"},
    "audio-capture": {"cpal"},
    "fs": {"jwalk", "globset"},
    "fs-watch": {"notify"},
    "system-tray": {"ksni", "zbus"},
    "global-hotkey": {"zbus"},
}


def elided_runtime_failures() -> list[str]:
    failures = []
    for feature, forbidden in ELIDED_RUNTIME_CRATES.items():
        present = sorted(tree(feature) & forbidden)
        if present:
            failures.append(f"--features {feature} unexpectedly pulls elided crates: {', '.join(present)}")
    return failures


def cargo_tree(command: list[str]) -> str:
    """Keep Cargo's diagnostic when a locked graph cannot be resolved."""
    try:
        return subprocess.run(
            command, check=True, text=True, encoding="utf-8", errors="replace", capture_output=True
        ).stdout
    except subprocess.CalledProcessError as error:
        raise SystemExit(
            f"compilation boundary: {shlex.join(command)} failed (exit {error.returncode})\n"
            f"cargo stderr:\n{error.stderr or '(empty)'}"
        ) from None


def packages(
    features: str, *, normal_only: bool = False, target: str | None = None, all_features: bool = False
) -> set[tuple[str, str]]:
    command = [
        "soldr",
        "cargo",
        "tree",
        "--locked",
        "--no-default-features",
        "--edges",
        "normal" if normal_only else "normal,build",
        "--prefix",
        "none",
    ]
    if target:
        command.extend(("--target", target))
    if all_features:
        command.append("--all-features")
    elif features:
        command.extend(("--features", features))
    return {
        (fields[0], fields[1])
        for line in cargo_tree(command).splitlines()
        if len(fields := line.split()) >= 2 and fields[1].startswith("v")
    }


def tree(features: str, *, normal_only: bool = False, target: str | None = None) -> set[str]:
    return {name for name, _ in packages(features, normal_only=normal_only, target=target)}


def platform_dependency_failures() -> list[str]:
    """Check target-specific edges even when CI runs on Linux."""
    failures = []
    for target, feature, expected in (
        ("aarch64-apple-darwin", "snapshot", {"mach2"}),
        ("x86_64-pc-windows-msvc", "ipc", {"widestring", "socket2"}),
        ("x86_64-unknown-linux-gnu", "window-icon", {"png", "x11rb"}),
    ):
        resolved = packages("", target=target)
        default = {name for name, _ in resolved}
        if target.endswith("windows-msvc"):
            for package in sorted(default & {"miniz_oxide", "adler2"}):
                failures.append(f"Windows default includes Unix loader dependency {package}")
            versions = sorted(version for name, version in resolved if name == "windows-sys")
            if len(versions) > 1:
                failures.append(f"Windows default has multiple windows-sys versions: {versions}")
        enabled = tree(feature, target=target)
        for package in sorted(expected & default):
            failures.append(f"{target} default unexpectedly contains {package}")
        for package in sorted(expected - enabled):
            failures.append(f"{target} --features {feature} omits {package}")
    failures.extend(target_scoped_feature_failures())
    return failures


def target_scoped_feature_failures() -> list[str]:
    """Enforce per-OS scoping for window-icon (#743) and framehop (#749)."""
    failures = []
    for target in ("aarch64-apple-darwin", "x86_64-pc-windows-msvc"):
        default = tree("", target=target)
        extra = sorted(tree("window-icon", target=target) - default)
        if extra:
            failures.append(f"{target} --features window-icon adds unused crates: {', '.join(extra)}")
        leaked = sorted(tree("full", target=target) & {"png", "fdeflate"})
        if leaked:
            failures.append(f"{target} --features full unexpectedly contains {', '.join(leaked)}")
    linux_full_leaks = sorted(
        tree("full", target="x86_64-unknown-linux-gnu")
        & {"zerocopy", "zerocopy-derive", "macho-unwind-info", "pe-unwind-info"}
    )
    if linux_full_leaks:
        failures.append(f"x86_64-unknown-linux-gnu --features full unexpectedly contains {', '.join(linux_full_leaks)}")
    for target, forbidden in (
        ("x86_64-unknown-linux-gnu", {"macho-unwind-info", "pe-unwind-info"}),
        ("aarch64-apple-darwin", {"pe-unwind-info"}),
        ("x86_64-pc-windows-msvc", {"macho-unwind-info"}),
    ):
        all_names = {name for name, _ in packages("", target=target, all_features=True)}
        present = sorted(all_names & forbidden)
        if present:
            failures.append(f"{target} --all-features unexpectedly contains {', '.join(present)}")
    return failures


def trimmed_feature_failures() -> list[str]:
    """Enforce trimmed default features on clap, serde, and tree-sitter (#751)."""
    failures = []
    clap_bloat = sorted(
        tree("command-schema", target="all")
        & {
            "anstream",
            "anstyle-parse",
            "anstyle-query",
            "anstyle-wincon",
            "colorchoice",
            "is_terminal_polyfill",
            "once_cell_polyfill",
            "strsim",
            "utf8parse",
        }
    )
    if clap_bloat:
        failures.append(f"command-schema unexpectedly pulls default clap crates: {', '.join(clap_bloat)}")
    for feature in ("json", "profile"):
        if "serde_derive" in tree(feature):
            failures.append(f"--features {feature} unexpectedly contains serde_derive")
    if "aho-corasick" in tree("source-cpp"):
        failures.append("--features source-cpp unexpectedly contains aho-corasick")
    if "png" in tree("tauri-webview-test-support"):
        failures.append("--features tauri-webview-test-support unexpectedly contains png in normal graph")
    return failures


def wasm_fs_decoupling_failures() -> list[str]:
    """Prove wasm-sketch-host and wasm-sketch-worker do not pull fs crates (#725)."""
    failures = []
    host_forbidden = {
        "cap-std",
        "cap-fs-ext",
        "cap-primitives",
        "io-lifetimes",
        "dirs",
        "reflink-copy",
        "tempfile",
        "filetime",
        "jwalk",
        "globset",
    }
    host_leaks = sorted(tree("wasm-sketch-host", target="all") & host_forbidden)
    if host_leaks:
        failures.append(f"wasm-sketch-host unexpectedly pulls fs crates: {', '.join(host_leaks)}")
    worker_forbidden = {
        "cap-std",
        "cap-fs-ext",
        "cap-primitives",
        "io-lifetimes",
        "dirs",
        "reflink-copy",
        "filetime",
    }
    worker_leaks = sorted(tree("wasm-sketch-worker", target="all") & worker_forbidden)
    if worker_leaks:
        failures.append(f"wasm-sketch-worker unexpectedly pulls fs crates: {', '.join(worker_leaks)}")
    return failures


def compression_boundary_failures() -> list[str]:
    """Enforce zero C zstd-sys in full/symbolize-worker and zero tar in conpty-sidecar/full (#744)."""
    failures = []
    for feature in ("full", "symbolize-worker", "conpty-sidecar"):
        leaked = sorted(tree(feature, target="all") & {"zstd", "zstd-safe", "zstd-sys"})
        if leaked:
            failures.append(f"--features {feature} unexpectedly includes C zstd crates: {', '.join(leaked)}")
    for feature in ("full", "conpty-sidecar"):
        if "tar" in tree(feature, target="all"):
            failures.append(f"--features {feature} unexpectedly contains tar")
    return failures


def protocol_dependency_failures() -> list[str]:
    """Measure all target edges so a target-specific CLI leak cannot hide."""
    failures = []
    extra = packages("daemon-frame-v1", target="all") - packages("", target="all")
    if len(extra) > 4:
        failures.append(f"daemon-frame-v1 adds more than four packages: {sorted(extra)}")
    for feature in ("broker-client", "broker-v2"):
        graph = tree(feature, target="all")
        for package in sorted(graph & {"clap", "anyhow", "toml", "prost-build", "protox", "prost-derive"}):
            failures.append(f"{feature} unexpectedly includes {package}")
    generators = {
        "protox",
        "protox-parse",
        "prost-build",
        "prost-reflect",
        "petgraph",
        "logos",
        "logos-codegen",
        "logos-derive",
        "miette",
        "miette-derive",
    }
    for name, version in sorted(packages("", target="all", all_features=True)):
        if name in generators or (name, version) in {("hashbrown", "v0.15.5"), ("foldhash", "v0.1.5")}:
            failures.append(f"all-features unexpectedly includes {name} {version}")
    return failures


def consumer_features(edges: str, *extra: str) -> set[str]:
    """kernal-api's resolved features on one edge kind of the fixture consumer."""
    command = [
        "soldr",
        "cargo",
        "tree",
        "--locked",
        "--manifest-path",
        BUILD_RESOURCES_CONSUMER,
        "--edges",
        edges,
        "--depth",
        "1",
        "--prefix",
        "depth",
        "--format",
        "{p}|{f}",
        *extra,
    ]
    stdout = cargo_tree(command)
    rows = [line[1:].split("|", 1) for line in stdout.splitlines() if line.startswith("1kernal-api ")]
    if len(rows) != 1:
        raise SystemExit(f"expected one kernal-api {edges} edge, found {len(rows)}")
    return {feature for feature in rows[0][1].split(",") if feature}


def build_resources_consumer_failures() -> list[str]:
    """RED/GREEN for the documented build-dependency shape.

    A capability enabled in the application's `[dependencies]` entry must not
    reach its build script, and `build-resources` must not reach the runtime.
    A `kernal-api/<feature>` entry in the application's own feature table
    does reach the build script -- Cargo applies it to every dependency with
    that name -- and the documentation says so; this pins that behaviour.
    """
    failures = []
    runtime = consumer_features("normal")
    build = consumer_features("build")
    if "window-icon" not in runtime or "build-resources" in runtime:
        failures.append(f"consumer runtime kernal-api features are {sorted(runtime)}")
    if build != {"build-resources"}:
        failures.append(f"consumer build-script kernal-api features are {sorted(build)}")
    forwarded = consumer_features("build", "--features", "forwarded")
    if "text-similarity" not in forwarded:
        failures.append(
            "a forwarded kernal-api/<feature> no longer reaches the build-dependency; "
            "update the build-resources documentation"
        )
    return failures


def rustls_client_failures() -> list[str]:
    """`http-client-rustls` exists so a consumer can ship without OpenSSL (#427).

    It also needs no system trust store and no second crypto provider: ring
    and the bundled webpki roots only.
    """
    graph = tree("http-client-rustls")
    native = sorted(
        graph
        & {
            "openssl",
            "openssl-sys",
            "native-tls",
            "aws-lc-rs",
            "aws-lc-sys",
            "rustls-platform-verifier",
            "rustls-native-certs",
            "reqwest",
        }
    )
    return [f"http-client-rustls graph contains {', '.join(native)}"] if native else []


def fs_scan_failures(default_graph: set[str]) -> list[str]:
    """The scan feature must activate no dependency beyond the default HAL."""
    if tree("fs-scan") != default_graph:
        return ["fs-scan unexpectedly changes the default dependency graph"]
    return []


def main() -> int:  # noqa: C901 -- Existing dependency-boundary checks; ratchet complexity 13.
    verify_lock_sync()
    default_graph = tree("")
    failures: list[str] = []
    # build.rs is std-only, so TOML must be absent from the whole default graph.
    if "toml" in default_graph:
        failures.append("default graph unexpectedly contains toml")
    if "toml" not in tree("config-toml"):
        failures.append("config-toml runtime graph omits toml")
    for label, graph in (("default", default_graph), ("full", tree("full"))):
        unexpected = sorted(graph & SKETCH_AND_WEBVIEW_PACKAGES)
        if unexpected:
            failures.append(f"{label} graph unexpectedly contains {', '.join(unexpected)}")
    failures.extend(fs_scan_failures(default_graph))
    for zero_dep in ("pty", "text-similarity", "command-arguments", "hash-sha256"):
        if tree(zero_dep) != default_graph:
            failures.append(f"{zero_dep} unexpectedly changes the default dependency graph")
    if "portable-pty" in tree("terminal-input"):
        failures.append("terminal-input unexpectedly enables PTY process spawning")
    enabled_graphs: dict[str, set[str]] = {}
    # getrandom already occurs transitively in the host substrate. Prove this
    # capability activates the backend without importing unrelated facilities;
    # default absence of the package would be a false claim.
    entropy_graph = tree("secure-random")
    if "getrandom" not in entropy_graph:
        failures.append("secure-random graph omits its OS entropy backend")
    unexpected_entropy = sorted(
        (entropy_graph - default_graph)
        & (SKETCH_AND_WEBVIEW_PACKAGES | {"crash-handler", "console-subscriber", "mimalloc-pprof", "framehop"})
    )
    if unexpected_entropy:
        failures.append(f"secure-random adds unrelated facilities: {', '.join(unexpected_entropy)}")
    failures.extend(build_resources_consumer_failures())
    failures.extend(rustls_client_failures())
    failures.extend(elided_runtime_failures())
    failures.extend(platform_dependency_failures())
    failures.extend(wasm_fs_decoupling_failures())
    failures.extend(trimmed_feature_failures())
    failures.extend(compression_boundary_failures())
    failures.extend(protocol_dependency_failures())
    for feature, package in CASES:
        if package in default_graph:
            failures.append(f"RED failed: default graph unexpectedly contains {package}")
        if feature not in enabled_graphs:
            enabled_graphs[feature] = tree(feature)
        enabled_graph = enabled_graphs[feature]
        if package not in enabled_graph:
            failures.append(f"GREEN failed: --features {feature} omits {package}")
    if failures:
        print("\n".join(failures), file=sys.stderr)
        return 1
    print("dependency isolation RED -> GREEN checks passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
