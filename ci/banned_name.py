#!/usr/bin/env python3
"""Lint: keep the upstream name of the vendored LSM-tree engine out of our code.

We call the store what it is, `lsm-store`. The upstream project's name may
appear only where it credits that project. This check covers the contents and
paths of every tracked file, in any letter case, and fails on a new use and on
an exception that no longer matches anything.

Usage:
    python3 ci/banned_name.py          # check; exit 1 on a violation
    python3 ci/banned_name.py --list   # print every allowed occurrence, exit 0
"""

from __future__ import annotations

import argparse
import subprocess
import sys
from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NAME = b"fjall"
ENGINE = "src/vendor/lsm_engine/"


@dataclass(frozen=True)
class Exemption:
    """Where the name may stand: one file, or every file under a directory.

    ``line`` narrows it to lines with exactly that text.
    """

    path: str
    why: str
    line: bytes | None = None

    def covers(self, path: str, line: bytes) -> bool:
        in_scope = path.startswith(self.path) if self.path.endswith("/") else path == self.path
        return in_scope and (self.line is None or line.strip() == self.line)


EXEMPTIONS = (
    Exemption("NOTICE", "credits the upstream project in the published package"),
    Exemption(f"{ENGINE}LICENSE-MIT", "the upstream licence text names its copyright holder"),
    Exemption(f"{ENGINE}README.md", "records the origin, revision and local changes"),
    Exemption(ENGINE, "upstream copyright headers must be kept", b"// Copyright (c) 2024-present, " + NAME + b"-rs"),
    Exemption("ci/banned_name.py", "the pattern this check looks for", b'NAME = b"' + NAME + b'"'),
)


@dataclass(frozen=True, order=True)
class Occurrence:
    path: str
    # 0 when the name is in the path itself.
    line_number: int
    text: str


@dataclass(frozen=True)
class Report:
    violations: tuple[Occurrence, ...]
    allowed: tuple[Occurrence, ...]
    unused: tuple[Exemption, ...]


def scan(files: Mapping[str, bytes], exemptions: Iterable[Exemption]) -> Report:
    exemptions = tuple(exemptions)
    violations: list[Occurrence] = []
    allowed: list[Occurrence] = []
    used: set[Exemption] = set()
    for path, data in files.items():
        if NAME.decode() in path.lower():
            violations.append(Occurrence(path, 0, path))
        if NAME not in data.lower():
            continue
        for number, line in enumerate(data.split(b"\n"), start=1):
            if NAME not in line.lower():
                continue
            occurrence = Occurrence(path, number, line.decode("utf-8", "replace").strip()[:160])
            matching = [exemption for exemption in exemptions if exemption.covers(path, line)]
            used.update(matching)
            (allowed if matching else violations).append(occurrence)
    unused = tuple(exemption for exemption in exemptions if exemption not in used)
    return Report(tuple(sorted(violations)), tuple(sorted(allowed)), unused)


def tracked_files(root: Path) -> dict[str, bytes]:
    listing = subprocess.run(["git", "ls-files", "-z"], cwd=root, check=True, capture_output=True).stdout
    paths = [path for path in listing.decode("utf-8").split("\0") if path]
    return {path: (root / path).read_bytes() for path in paths if (root / path).is_file()}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--list", action="store_true", help="print every allowed occurrence and exit 0")
    arguments = parser.parse_args(argv)
    report = scan(tracked_files(ROOT), EXEMPTIONS)
    if arguments.list:
        for found in report.allowed:
            print(f"{found.path}:{found.line_number}: {found.text}")
        return 0
    for found in report.violations:
        print(f"{found.path}:{found.line_number}: banned name; say `lsm-store`: {found.text}", file=sys.stderr)
    for exemption in report.unused:
        print(f"unused exemption for {exemption.path} ({exemption.why}); delete it", file=sys.stderr)
    return 1 if report.violations or report.unused else 0


if __name__ == "__main__":
    sys.exit(main())
