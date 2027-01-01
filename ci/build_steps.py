#!/usr/bin/env python3
"""The multi-command steps of ci.yml's `build` job (GEN-005).

``archive --target T [--cross C]``
    Archive every test binary for one target. A native lane (`--cross` empty)
    builds for the host WITHOUT `--target`: naming the triple makes Soldr link
    through a zig shim the runner does not carry. Windows keeps debug info in
    a `.pdb` beside the `.exe`, and nextest archives the executable without
    it; `kernal-symbolize`'s tests read their own binary's PDB.
    `archive.include` takes paths, not globs, and the name carries a build
    hash, so build first, name the PDB, archive with it. Only that one:
    `deps` is half a gigabyte for one binary.

``embed-resources --target T``
    `build-resources` as it is meant to run: in an application's build script
    on this (Linux) host, compiling resources for the Windows target.
    embed-resource invokes `llvm-rc` for an MSVC target and reads the
    documented `RC_<target>` override, which is how a host that carries only
    versioned LLVM binaries names its own. Resolve one rather than assume the
    plain name is on PATH; failing to compile resources stays a real failure.
"""

from __future__ import annotations

import argparse
import glob
import re
import shutil
import sys
from pathlib import Path

try:
    from ci import _env, gha
    from ci._env import EnvKey
    from ci.runner_setup import NEXTEST_VERSION
except ImportError:  # run as a script: ci/ is sys.path[0]
    import _env
    import gha
    from _env import EnvKey
    from runner_setup import NEXTEST_VERSION


def features() -> str:
    value = _env.get_str(EnvKey.KERNAL_TARGET_FEATURES)
    if not value:
        raise gha.StepError("KERNAL_TARGET_FEATURES is not set; run `ci/target_features.py --github-env` first")
    return value


def archive_config(target: str) -> Path:
    """A nextest config that ships the kernal-symbolize PDB in the archive."""
    pdbs = sorted(glob.glob(f"target/{target}/debug/deps/kernal_symbolize-*.pdb"))
    if not pdbs:
        raise gha.StepError("the kernal-symbolize test build produced no PDB")
    config = gha.runner_temp() / "nextest-archive.toml"
    shutil.copyfile(".config/nextest.toml", config)
    entries = "".join(
        f'  {{ path = "{pdb.removeprefix("target/")}", relative-to = "target", on-missing = "error" }},\n'
        for pdb in pdbs
    )
    with config.open("a", encoding="utf-8") as handle:
        handle.write(f"\n[profile.default.archive]\ninclude = [\n{entries}]\n")
    return config


PROBE_DEADLINE_VAR = "SOLDR_COMMAND_OUTPUT_TIMEOUT_SECS"
PROBE_DEADLINE_SECONDS = "600"


def archive(target: str, cross: str) -> int:
    # Test runners install this exact release to read the archive format.
    nextest_env = _env.child_env({EnvKey.SOLDR_FORCE_MANAGED_CARGO_SUBCOMMANDS: "1"})
    producer = gha.stdout_of(["soldr", "cargo", "nextest", "--version"], env=nextest_env)
    if f"release: {NEXTEST_VERSION}" not in producer.splitlines():
        raise gha.StepError(f"archive producer must be cargo-nextest {NEXTEST_VERSION}; got {producer}")
    target_args = ["--target", cross] if cross else []
    config_args: list[str] = []
    if target.endswith("-pc-windows-msvc"):
        # soldr's managed-OpenSSL probe runs `cargo metadata` under a 60 s
        # no-output deadline. When it expires soldr skips the managed OpenSSL
        # and openssl-src tries (and fails) to build OpenSSL for MSVC from
        # Linux (soldr#4610). Fetch first, and give the probe the budget a
        # loaded runner needs: it timed out even after the fetch (full CI
        # 47537676726).
        nextest_env = _env.child_env(
            {
                EnvKey.SOLDR_FORCE_MANAGED_CARGO_SUBCOMMANDS: "1",
                EnvKey.SOLDR_COMMAND_OUTPUT_TIMEOUT_SECS: PROBE_DEADLINE_SECONDS,
            }
        )
        gha.run(["soldr", "cargo", "fetch", "--locked"])
        gha.run(
            ["soldr", "cargo", "test", "--locked", "--features", features(), *target_args, "--no-run"],
            env=nextest_env,
        )
        config_args = ["--config-file", str(archive_config(target))]
    gha.run(
        [
            "soldr",
            "cargo",
            "nextest",
            "archive",
            "--locked",
            "--features",
            features(),
            *target_args,
            *config_args,
            "--archive-file",
            f"kernal-tests-{target}.tar.zst",
        ],
        env=nextest_env,
    )
    return 0


def version_key(path: str) -> list[int]:
    return [int(number) for number in re.findall(r"\d+", path)]


def find_rc() -> str:
    found = shutil.which("llvm-rc")
    if found:
        return found
    candidates = glob.glob("/usr/lib/llvm-*/bin/llvm-rc") + glob.glob("/usr/bin/llvm-rc-*")
    return max(candidates, key=version_key) if candidates else ""


def embed_resources(target: str) -> int:
    rc = find_rc()
    if not rc:
        gha.run(["sudo", "apt-get", "update"])
        gha.run(["sudo", "apt-get", "install", "--yes", "llvm"])
        rc = find_rc()
    if not rc:
        raise gha.StepError(f"no llvm-rc on this host; embed-resource cannot target {target}")
    print(f"resource compiler: {rc}")
    env = _env.child_env(extra={f"RC_{target.replace('-', '_')}": rc})
    gha.run(
        [
            "soldr",
            "cargo",
            "check",
            "--locked",
            "--manifest-path",
            "tests/build-resources-consumer/Cargo.toml",
            "--target",
            target,
        ],
        env=env,
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="ci.yml build job steps")
    sub = parser.add_subparsers(dest="command", required=True)
    archive_parser = sub.add_parser("archive")
    archive_parser.add_argument("--target", required=True)
    archive_parser.add_argument("--cross", default="")
    sub.add_parser("embed-resources").add_argument("--target", required=True)
    args = parser.parse_args(sys.argv[1:])
    gha.drop_global_target_rustflags()
    if args.command == "archive":
        return archive(args.target, args.cross)
    return embed_resources(args.target)


if __name__ == "__main__":
    gha.main_guard(main)
