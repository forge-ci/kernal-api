#!/usr/bin/env python3
"""Python static lint lane for ci-attestations.yml (GATE-020, GEN-039).

Runs exclusively through `soldr lint python --check` with client-side
`zccache fp` fingerprint caching (`.cache/soldr-py-lint-fp.json`). Pass
`--no-cache` to bypass the fingerprint cache.
"""

from __future__ import annotations

import argparse
import sys
from collections.abc import Sequence
from pathlib import Path

try:
    from ci.soldr_lint_cached import PYTHON_CACHE_FILE, PYTHON_EXTENSIONS, run_cached_command
except ImportError:  # run as a script: ci/ is sys.path[0]
    from soldr_lint_cached import PYTHON_CACHE_FILE, PYTHON_EXTENSIONS, run_cached_command

ROOT = Path(__file__).resolve().parents[1]
PYRIGHTER_WHEEL = "https://github.com/forge-ci/pyrighter/releases/download/v0.3.0/pyrighter-0.3.0-py3-none-any.whl"
COMMAND: tuple[str, ...] = ("soldr", "lint", "python", "--check")
PYRIGHTER_COMMAND: tuple[
    str, ...
] = (  # ci-lint: allow GEN-039 soldr lint python skips pyrighter extra until forge-ci/soldr#5777
    "uv",
    "run",
    "--no-project",
    "--with",
    PYRIGHTER_WHEEL,
    "pyrighter",
    "--threads",
    "4",
    "--baselinemode",
    "lock",
)


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--no-cache",
        action="store_true",
        help="bypass client-side zccache fp fingerprint caching and run soldr lint python directly",
    )
    parser.add_argument(
        "--cache-file",
        type=Path,
        default=PYTHON_CACHE_FILE,
        help="override the zccache fp cache file path (default: .cache/soldr-py-lint-fp.json)",
    )
    args = parser.parse_args(argv)
    rc = run_cached_command(
        COMMAND,
        cache_file=args.cache_file,
        extensions=PYTHON_EXTENSIONS,
        root=ROOT,
        no_cache=args.no_cache,
    )
    if rc != 0:
        return rc
    return run_cached_command(
        PYRIGHTER_COMMAND,
        cache_file=args.cache_file.with_name("pyrighter-fp.json"),
        extensions=PYTHON_EXTENSIONS,
        root=ROOT,
        no_cache=args.no_cache,
    )


if __name__ == "__main__":
    sys.exit(main())
