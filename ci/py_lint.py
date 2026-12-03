#!/usr/bin/env python3
"""Python static lint lane for ci-attestations.yml (GATE-020)."""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

COMMANDS: tuple[tuple[str, ...], ...] = (
    ("uv", "run", "--no-project", "--with", "ruff==0.16.7", "ruff", "check", "."),
    ("uv", "run", "--no-project", "--with", "ruff==0.16.7", "ruff", "format", "--check", "."),
    ("uv", "run", "--no-project", "--with", "basedpyright==1.40.2", "basedpyright"),
)


def main() -> int:
    for command in COMMANDS:
        print(f"py-static: {' '.join(command)}", flush=True)
        result = subprocess.run(command, cwd=ROOT, check=False)
        if result.returncode != 0:
            return result.returncode
    return 0


if __name__ == "__main__":
    sys.exit(main())
