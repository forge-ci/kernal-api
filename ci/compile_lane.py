"""Mirror the CI feature graphs and link test binaries without executing them."""

from __future__ import annotations

import argparse
import os
import subprocess
import tempfile
from pathlib import Path

import tomllib

from ci import build_steps, linux_steps, native_proof
from ci.lint_lane import CROSS_TARGETS, DEFAULT_FACADE_LINT, DYLINT_FMT, HOST_LINT, cross_commands, target_features

ROOT = Path(__file__).resolve().parents[1]
CARGO = ["soldr", "cargo"]
ABI = ["--manifest-path", "tools/wasm-abi-generator/Cargo.toml"]


def run(arguments: list[str], cwd: Path = ROOT, env: dict[str, str] | None = None) -> None:
    print(f"compile lane: {' '.join(arguments)}", flush=True)
    subprocess.run(arguments, cwd=cwd, env=env, check=True)


def lint() -> None:
    for command in (HOST_LINT, DEFAULT_FACADE_LINT, DYLINT_FMT):
        run(list(command))


def host() -> None:
    run([*CARGO, "check", "--locked", "--all-targets"])
    run([*CARGO, "test", "--locked", "--all-targets", "--no-run"])
    for feature_set in ("fs", "wasm-sketch-host", "system-tray", "json,serde_json/arbitrary_precision"):
        run([*CARGO, "test", "--locked", "--no-default-features", "--features", feature_set, "--no-run"])
    run([*CARGO, "test", "--locked", "--all-features", "--all-targets", "--no-run"])
    run([*CARGO, "test", "--locked", *ABI, "--no-run"])


def cross(target: str) -> None:
    features = target_features()
    target_args = ["--target", target]
    for command in cross_commands(target, features):
        run(command)
    # This is the cross pass emitted by soldr lint --cross-dylint.
    # Run it directly to avoid repeating the workspace's host lint and extras.
    run(
        [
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
        ]
    )
    run([*CARGO, "check", "--locked", "--features", features, *target_args, "--all-targets"])
    run([*CARGO, "check", "--locked", *ABI, *target_args])
    run([*CARGO, "test", "--locked", "--features", features, *target_args, "--all-targets", "--no-run"])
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
    run(["uv", "run", "--no-project", "ci/dylint_freshness.py"], env=dict(os.environ, DYLINT_TOOLCHAIN=channel))


def guests() -> None:
    directory = ROOT / "target/prepush-guests"
    directory.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=directory) as out:
        native_proof.guests(Path(out), directory / "work")


def lint_libraries() -> None:
    for manifest in sorted(ROOT.glob("dylints/*/rust-toolchain.toml")):
        channel = tomllib.loads(manifest.read_text(encoding="utf-8"))["toolchain"]["channel"]
        run(["soldr", "rustup", "run", channel, "soldr", "cargo", "test", "--no-run"], manifest.parent)


def main() -> None:
    lanes = {"lint": lint, "host": host, "static": static, "guests": guests, "lint-libraries": lint_libraries}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lane", choices=(*lanes, *CROSS_TARGETS))
    lane = parser.parse_args().lane
    os.chdir(ROOT)
    if lane in lanes:
        lanes[lane]()
    else:
        cross(lane)


if __name__ == "__main__":
    main()
