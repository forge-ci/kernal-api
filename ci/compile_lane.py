"""Mirror the CI feature graphs and link test binaries without executing them."""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import tempfile
from pathlib import Path

import tomllib

from ci import _env, build_steps, gha, linux_steps, native_proof
from ci._env import EnvKey
from ci.lint_lane import (
    CROSS_TARGETS,
    DEFAULT_FACADE_LINT,
    DYLINT_FMT,
    HOST_LINT,
    cross_commands,
    target_features,
)

ROOT = Path(__file__).resolve().parents[1]
CARGO = ["soldr", "cargo"]
ABI = ["--manifest-path", "tools/wasm-abi-generator/Cargo.toml"]


def run(arguments: list[str], cwd: Path = ROOT, env: dict[str, str] | None = None) -> None:
    print(f"compile lane: {' '.join(arguments)}", flush=True)
    subprocess.run(arguments, cwd=cwd, env=env, check=True)


def lint() -> None:
    for command in (HOST_LINT, DEFAULT_FACADE_LINT, DYLINT_FMT):
        run(list(command))


def lint_native() -> None:
    """Clippy on a native runner: the host is the target, so no `--target`.

    Naming the triple would make Soldr link through a zig shim the runner does
    not carry (see the build job in ci.yml).
    """

    run(
        [
            "soldr",
            "lint",
            "rust",
            "--host-only",
            "--only",
            "clippy",
            "--check",
            "--locked",
            "--features",
            target_features(),
        ]
    )


def host() -> None:
    run([*CARGO, "check", "--locked", "--all-targets"])
    run([*CARGO, "test", "--locked", "--all-targets", "--no-run"])
    for feature_set in ("fs", "wasm-sketch-host", "system-tray", "json,serde_json/arbitrary_precision"):
        run([*CARGO, "test", "--locked", "--no-default-features", "--features", feature_set, "--no-run"])
    run([*CARGO, "test", "--locked", "--all-features", "--all-targets", "--no-run"])
    run([*CARGO, "test", "--locked", *ABI, "--no-run"])


def target_env(target: str) -> dict[str, str]:
    """The cross env `soldr build --target` applies, for the plain cargo path.

    `soldr lint rust`, `soldr cargo check` and friends take the legacy cargo
    passthrough, which does not export the target's C compiler, linker or SDK,
    so cc-rs build scripts fell back to the host `cc` (unrecognized
    `--target=arm64-apple-darwin`) and MSVC links to an incompatible flavor.
    `soldr prepare` only exports through `$GITHUB_ENV`, which reaches later
    steps but not later commands in this one.
    """
    output = subprocess.run(
        ["soldr", "env", "--target", target, "--json"],
        cwd=ROOT,
        check=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        stdout=subprocess.PIPE,
    ).stdout
    env = _env.child_env(
        remove=(EnvKey.CARGO_ENCODED_RUSTFLAGS, EnvKey.RUSTUP_TOOLCHAIN),
        extra=json.loads(output)["env"],
    )
    return env


def cross_dylint_env(env: dict[str, str]) -> dict[str, str]:
    """The environment for the cross-target Dylint pass only.

    * SOLDR_DYLINT_TOOLCHAIN names the lint libraries' nightly. It also
      steers rustfmt, so the format checks keep the plain target env.
    * SOLDR_TOOLCHAIN_LOWER is dropped: with the read-only stamped lower,
      soldr checks or marks the target rust-std in a different home from the
      one rustup reports (soldr#4612: "rustup reported success but rust-std
      ... is missing" on fsx, EROFS on jw22). Without it soldr provisions the
      nightly and its targets in the job's writable RUSTUP_HOME.
    * RUSTUP_HOME is repointed at a job-local directory. setup-soldr leaves it
      on the overlay whose toolchains symlink into the read-only lower, so
      dropping the lower alone still failed with "soldr: IO error: Read-only
      file system (os error 30)" when soldr wrote its completeness marker
      (full CI 47565522895, x86_64/aarch64-pc-windows-msvc). The home is
      fresh, so soldr installs and checks the nightly and rust-std in the one
      place rustup writes to.
    """
    dylint = {key: value for key, value in env.items() if key != "SOLDR_TOOLCHAIN_LOWER"}
    # The nested Soldr adds its writable Clang headers. With the lower's
    # resource directory still in ring's Windows MSVC flags, stdint.h includes
    # a second Clang copy via include_next and never reaches the Windows CRT.
    lower = env.get("SOLDR_TOOLCHAIN_LOWER")
    if lower:
        prefix = f"/clang:-resource-dir={lower.rstrip('/')}/"
        for target in ("x86_64_pc_windows_msvc", "aarch64_pc_windows_msvc"):
            for language, compiler in (("CFLAGS", "CC"), ("CXXFLAGS", "CXX")):
                key = f"{language}_{target}"
                flags = dylint.get(key, "").split(" ")
                stale = {flag for flag in flags if flag.startswith(prefix)}
                if not stale:
                    continue
                includes = {f"/imsvc{flag.split('=', 1)[1]}/include" for flag in stale}
                dylint[key] = " ".join(flag for flag in flags if flag not in stale and flag not in includes)
                # Soldr's generated cc-driver embeds the same paths (blake3).
                # Let the nested invocation supply its matching compiler too.
                driver = f"{compiler}_{target}"
                if "/cc-driver/" in dylint.get(driver, ""):
                    del dylint[driver]
    dylint["RUSTUP_HOME"] = str(gha.runner_temp() / "dylint-rustup")
    return {"SOLDR_DYLINT_TOOLCHAIN": dylint_channel(), **dylint}


def dylint_channel(root: Path = ROOT) -> str:
    """The one nightly every lint library's rust-toolchain.toml declares.

    `soldr cargo dylint` once derived a nightly from the workspace's then
    stable pin, which has no catalogued driver and whose bare name the local
    driver build cannot parse (full CI 47508816819). Naming it explicitly
    selects the declared channel.
    """
    channels = {
        tomllib.loads(path.read_text(encoding="utf-8"))["toolchain"]["channel"]
        for path in sorted(root.glob("dylints/*/rust-toolchain.toml"))
    }
    if len(channels) != 1:
        raise gha.StepError(f"lint libraries must declare exactly one nightly; found {sorted(channels)}")
    return channels.pop()


def cross(target: str) -> None:
    features = target_features()
    target_args = ["--target", target]
    prepare, *lints = cross_commands(target, features)
    run(prepare)
    env = target_env(target)
    for command in lints:
        run(command, env=env)
    # This is the cross pass emitted by soldr lint --cross-dylint.
    # Run it directly to avoid repeating the workspace's host lint and extras.
    run(
        [  # ci-lint: allow GEN-039 cross-target dylint pass only; host lint and extras run in lint job
            *CARGO,
            "dylint",
            "--all",
            "--",
            "--workspace",
            "--locked",
            "--features",
            features,
            "--all-targets",
            *target_args,
        ],
        env=cross_dylint_env(env),
    )
    run([*CARGO, "check", "--locked", "--features", features, *target_args, "--all-targets"], env=env)
    run([*CARGO, "check", "--locked", *ABI, *target_args], env=env)
    run([*CARGO, "test", "--locked", "--features", features, *target_args, "--all-targets", "--no-run"], env=env)
    if target.endswith("-pc-windows-msvc"):
        build_steps.embed_resources(target)


def static() -> None:
    linux_steps.dependency_boundary()
    linux_steps.external_consumers()
    linux_steps.feature_isolation()
    linux_steps.python_package_check()
    run(["uv", "run", "--no-project", "ci/check_wasm_abi_generation.py"])
    toolchain = ROOT / "dylints/kernal_api_platform_boundary/rust-toolchain.toml"
    channel = tomllib.loads(toolchain.read_text(encoding="utf-8"))["toolchain"]["channel"]
    run(
        ["uv", "run", "--no-project", "ci/dylint_freshness.py"],
        env=_env.child_env({EnvKey.DYLINT_TOOLCHAIN: channel}),
    )


def guests() -> None:
    directory = ROOT / "target/prepush-guests"
    directory.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=directory) as out:
        native_proof.guests(Path(out), directory / "work")


def lint_libraries() -> None:
    for manifest in sorted(ROOT.glob("dylints/*/rust-toolchain.toml")):
        channel = tomllib.loads(manifest.read_text(encoding="utf-8"))["toolchain"]["channel"]
        run([*CARGO, "test", "--no-run"], manifest.parent, _env.child_env({EnvKey.RUSTUP_TOOLCHAIN: channel}))


def main() -> None:
    lanes = {
        "lint": lint,
        "lint-native": lint_native,
        "host": host,
        "static": static,
        "guests": guests,
        "lint-libraries": lint_libraries,
    }
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lane", choices=(*lanes, *CROSS_TARGETS))
    lane = parser.parse_args().lane
    gha.drop_global_target_rustflags()
    os.chdir(ROOT)
    if lane in lanes:
        lanes[lane]()
    else:
        cross(lane)


if __name__ == "__main__":
    main()
