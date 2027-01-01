"""RUST-033 lint lane: the remote lint phase, every target it covers, locally.

Mirrors CI exactly rather than being stricter than it:

* host (x86_64 Linux): ``soldr lint rust --host-only --check --all-features``
  -- formatting, Clippy with ``--all-targets -D warnings``, the host Dylint
  pass and the ``extra`` command of ``[workspace.metadata.soldr.lint]``
  (Ruff), then the standalone Dylint crates' formatting: the scope of
  ci.yml's ``dylints`` job, "Lint every target" included.
* host, default features: ``soldr lint rust --host-only --check``, the
  feature graph of that job's "Lint the default facade" Clippy.

Lint never runs under bosn; ``soldr lint`` on the host only.
* each Linux-hosted cross target of ci.yml's ``build`` matrix:
  ``soldr prepare --target <t>`` (what setup-soldr's ``cross-targets`` does)
  then ``soldr cargo clippy --locked --features <target graph> --all-targets
  --target <t> -- --deny warnings`` with ``ci/target_features.py``'s graph,
  the same flags as that job's "Lint this target" step.

``aarch64-unknown-linux-gnu`` needs the distribution's own WebKitGTK ABI, and a
Linux x64 host has no target pkg-config sysroot for it, so this lane does not
lint or attest it (forge-ci/kernal-api#516). CI runs Clippy for it natively, in
the ARM row of ci.yml's ``build`` job (full mode only; no Dylint pass there).

Run through ``ci/local_gate.py --job lint``; processes go through
running-process, never ``subprocess``.
"""

from __future__ import annotations

import argparse
import shlex
import sys
from collections.abc import Sequence
from pathlib import Path

try:
    from ci.soldr_lint_cached import ALL_EXTENSIONS, DEFAULT_CACHE_FILE, build_fp_check_command
    from ci.target_features import target_features as _target_features
except ImportError:  # run as a script: ci/ is sys.path[0]
    from soldr_lint_cached import ALL_EXTENSIONS, DEFAULT_CACHE_FILE, build_fp_check_command
    from target_features import target_features as _target_features

ROOT = Path(__file__).resolve().parent.parent
HOST_LINT = ("soldr", "lint", "rust", "--host-only", "--check", "--all-features")
DEFAULT_FACADE_LINT = ("soldr", "lint", "rust", "--host-only", "--check")
DYLINT_FMT = ("python3", "ci/linux_steps.py", "dylint-fmt")
CROSS_TARGETS = (
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
)
# Linted natively by CI on an ARM runner, never by this lane.
NATIVE_TARGETS = ("aarch64-unknown-linux-gnu",)


def target_features() -> str:
    return ",".join(_target_features())


def cross_commands(target: str, features: str) -> list[list[str]]:
    return [
        ["soldr", "prepare", "--target", target],
        [
            "soldr",
            "lint",
            "rust",
            "--check",
            "--locked",
            "--features",
            features,
            "--target",
            target,
        ],
    ]


def commands(features: str) -> list[list[str]]:
    plan = [list(HOST_LINT), list(DEFAULT_FACADE_LINT), list(DYLINT_FMT)]
    for target in CROSS_TARGETS:
        plan.extend(cross_commands(target, features))
    return plan


LANE_CACHE_FILE = Path(".cache/soldr-lint-lane-fp.json")


def main(argv: Sequence[str] | None = None) -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--no-cache",
        action="store_true",
        help="bypass client-side zccache fp fingerprint caching and run the lint lane directly",
    )
    parser.add_argument(
        "--cache-file",
        type=Path,
        default=LANE_CACHE_FILE,
        help="override the zccache fp cache file path",
    )
    args = parser.parse_args(argv)

    # Imported here so the CI guard suite can import this module without it; the
    # lane installs it (uv --with running-process), the Pylint job does not.
    from running_process import (  # pyright: ignore[reportMissingImports]
        RunningProcess,  # pylint: disable=import-outside-toplevel,import-error
    )

    cache_file = args.cache_file if args.cache_file.is_absolute() else ROOT / args.cache_file
    use_fp = not args.no_cache
    if use_fp:
        cache_file.parent.mkdir(parents=True, exist_ok=True)
        try:
            probe = RunningProcess.run(
                build_fp_check_command(cache_file, ROOT, ALL_EXTENSIONS),
                cwd=ROOT,
                check=False,
            )
        except OSError:
            print("lint lane: zccache unavailable; running uncached", flush=True)
            use_fp = False
        else:
            if probe.returncode == 1:
                print(f"lint lane: zccache fp hit ({cache_file.name}); skipping", flush=True)
                return
            if probe.returncode != 0:
                use_fp = False

    try:
        for cmd in commands(target_features()):
            print(f"lint lane: {shlex.join(cmd)}", flush=True)
            RunningProcess.run(cmd, cwd=ROOT, check=True)
    except Exception:
        if use_fp:
            RunningProcess.run(
                ["zccache", "fp", "--cache-file", str(cache_file), "mark-failure"], cwd=ROOT, check=False
            )
        raise
    if use_fp:
        RunningProcess.run(["zccache", "fp", "--cache-file", str(cache_file), "mark-success"], cwd=ROOT, check=False)


if __name__ == "__main__":
    main()
