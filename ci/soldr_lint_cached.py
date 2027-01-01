#!/usr/bin/env python3
"""Client-side zccache fp fingerprint-cached entrypoint for `soldr lint`.

All linting (Rust, Python, shell) runs exclusively through `soldr lint`
(GEN-039, GATE-020). On unchanged local inputs, `zccache fp` short-circuits
in sub-second time (< 1s) via `.cache/soldr-lint-fp.json`; pass `--no-cache`
to bypass the fingerprint cache and execute `soldr lint` unconditionally.
"""

from __future__ import annotations

import argparse
import shlex
import subprocess
import sys
from collections.abc import Sequence
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

DEFAULT_CACHE_FILE = Path(".cache/soldr-lint-fp.json")
PYTHON_CACHE_FILE = Path(".cache/soldr-py-lint-fp.json")

ALL_EXTENSIONS: tuple[str, ...] = ("rs", "toml", "py", "pyi", "sh", "yml", "yaml", "lock")
PYTHON_EXTENSIONS: tuple[str, ...] = ("py", "pyi", "toml")
EXCLUDES: tuple[str, ...] = (
    ".git",
    ".cache",
    ".ci-lint",
    ".extern-repos",
    "target",
    "dist",
    "vendor",
    "share",
    "__pycache__",
)

SUITE_COMMANDS: dict[str, tuple[str, ...]] = {
    "all": ("soldr", "lint", "--host-only", "--check", "--locked", "--all-features"),
    "rust": ("soldr", "lint", "rust", "--host-only", "--check", "--locked", "--all-features"),
    "python": ("soldr", "lint", "python", "--check"),
}

SUITE_CACHE_FILES: dict[str, Path] = {
    "all": DEFAULT_CACHE_FILE,
    "rust": DEFAULT_CACHE_FILE,
    "python": PYTHON_CACHE_FILE,
}

SUITE_EXTENSIONS: dict[str, tuple[str, ...]] = {
    "all": ALL_EXTENSIONS,
    "rust": ALL_EXTENSIONS,
    "python": PYTHON_EXTENSIONS,
}


def build_fp_check_command(
    cache_file: Path,
    root: Path,
    extensions: Sequence[str],
    excludes: Sequence[str] = EXCLUDES,
) -> list[str]:
    command = ["zccache", "fp", "--cache-file", str(cache_file), "check", "--root", str(root)]
    for ext in extensions:
        command.extend(["--ext", ext])
    for pattern in excludes:
        command.extend(["--exclude", pattern])
    return command


def _mark_fp(cache_file: Path, action: str, root: Path) -> None:
    try:
        subprocess.run(
            ["zccache", "fp", "--cache-file", str(cache_file), action],
            cwd=root,
            check=False,
        )
    except OSError:
        pass


def run_cached_command(
    command: Sequence[str],
    *,
    cache_file: Path = DEFAULT_CACHE_FILE,
    extensions: Sequence[str] = ALL_EXTENSIONS,
    root: Path = ROOT,
    no_cache: bool = False,
) -> int:
    """Run a `soldr lint` command guarded by client-side `zccache fp` caching."""
    resolved_cache = cache_file if cache_file.is_absolute() else root / cache_file
    use_fp = not no_cache

    if use_fp:
        resolved_cache.parent.mkdir(parents=True, exist_ok=True)
        check_cmd = build_fp_check_command(resolved_cache, root, extensions)
        try:
            probe = subprocess.run(check_cmd, cwd=root, check=False)
        except OSError:
            print("soldr-lint-cached: zccache unavailable; running soldr lint uncached", flush=True)
            use_fp = False
        else:
            if probe.returncode == 1:
                print(
                    f"soldr-lint-cached: zccache fp hit ({resolved_cache.name}); skipping {shlex.join(command)}",
                    flush=True,
                )
                return 0
            if probe.returncode != 0:
                print(
                    f"soldr-lint-cached: zccache fp check exited {probe.returncode}; running uncached",
                    flush=True,
                )
                use_fp = False

    print(f"soldr-lint-cached: {shlex.join(command)}", flush=True)
    result = subprocess.run(list(command), cwd=root, check=False)
    if use_fp:
        _mark_fp(resolved_cache, "mark-success" if result.returncode == 0 else "mark-failure", root)
    return result.returncode


def run_suite(
    suite: str = "all",
    *,
    cache_file: Path | None = None,
    no_cache: bool = False,
    root: Path = ROOT,
) -> int:
    command = SUITE_COMMANDS[suite]
    target_cache = cache_file if cache_file is not None else SUITE_CACHE_FILES[suite]
    extensions = SUITE_EXTENSIONS[suite]
    return run_cached_command(
        command,
        cache_file=target_cache,
        extensions=extensions,
        root=root,
        no_cache=no_cache,
    )


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--suite",
        choices=("all", "rust", "python"),
        default="all",
        help="soldr lint suite to run (default: all)",
    )
    parser.add_argument(
        "--cache-file",
        type=Path,
        default=None,
        help="override the zccache fp cache file path (default: .cache/soldr-lint-fp.json)",
    )
    parser.add_argument(
        "--no-cache",
        action="store_true",
        help="bypass client-side zccache fp fingerprint caching and run soldr lint directly",
    )
    args = parser.parse_args(argv)
    return run_suite(args.suite, cache_file=args.cache_file, no_cache=args.no_cache)


if __name__ == "__main__":
    sys.exit(main())
