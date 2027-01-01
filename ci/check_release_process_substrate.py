#!/usr/bin/env python3
"""Block release packaging until `running-process` has its released source.

Run with:

    uv run --no-project --with tomli==2.2.1 python ci/check_release_process_substrate.py

Python 3.11+ supplies :mod:`tomllib`; Python 3.10 uses the explicit ``tomli``
dependency supplied by the command above. The check deliberately reads only
tracked Cargo manifests, so a release checkout cannot accidentally rely on a
developer's sister checkout or silently substitute a registry crate.
"""

from __future__ import annotations

import argparse
import subprocess
import sys
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path

try:
    import tomllib
except ModuleNotFoundError:  # Python 3.10
    import tomli as tomllib  # pyright: ignore[reportMissingImports]


DEPENDENCY_TABLES = ("dependencies", "build-dependencies", "dev-dependencies")
REQUIRED_RUNNING_PROCESS_VERSION = "=4.10.22"
SUBSTRATE_PACKAGE = "running-process"


@dataclass(frozen=True)
class ReleaseIssue:
    """One manifest path and its release-policy violation."""

    manifest: str
    violation: str


@dataclass(frozen=True)
class DependencySpec:
    """Typed Cargo dependency entry parsed at the TOML boundary."""

    name: str
    package: str | None = None
    workspace: bool = False
    has_path: bool = False
    has_git: bool = False
    version: str | None = None

    @classmethod
    def from_toml(cls, name: str, value: object) -> DependencySpec:
        if isinstance(value, Mapping):
            package = value.get("package")
            version = value.get("version")
            return cls(
                name=name,
                package=package if isinstance(package, str) else None,
                workspace=value.get("workspace") is True,
                has_path="path" in value,
                has_git="git" in value,
                version=version if isinstance(version, str) else None,
            )
        return cls(name=name, version=value if isinstance(value, str) else None)


@dataclass(frozen=True)
class DependencyTable:
    """One named Cargo dependency table (`dependencies`, `patch.*`, etc.)."""

    context: str
    replacement: bool
    entries: tuple[DependencySpec, ...]


@dataclass(frozen=True)
class CargoManifest:
    """Typed subset of a Cargo.toml manifest relevant to release substrate checks."""

    tables: tuple[DependencyTable, ...]


def is_running_process_name(name: str) -> bool:
    """Whether a Cargo key names the package or a `replace` package id."""

    return name == SUBSTRATE_PACKAGE or name.startswith(f"{SUBSTRATE_PACKAGE}:")


def is_running_process_dependency(spec: DependencySpec) -> bool:
    """Identify direct and renamed dependency entries for the substrate."""

    return is_running_process_name(spec.name) or spec.package == SUBSTRATE_PACKAGE


def dependency_release_violation(spec: DependencySpec, context: str, *, replacement: bool) -> str | None:
    """Return one release-policy violation for a process-substrate binding."""

    if not is_running_process_dependency(spec):
        return None

    location = f"{context}.{spec.name}" if context else spec.name
    if replacement:
        return f"{location}: running-process patch/replacement is forbidden"
    if spec.workspace:
        # Member manifests inherit their source/version from the workspace
        # table, which is inspected independently.
        return None
    if spec.has_path:
        return f"{location}: local path for running-process"
    if spec.has_git:
        return f"{location}: non-registry Git source for running-process"
    if spec.version != REQUIRED_RUNNING_PROCESS_VERSION:
        return f"{location}: running-process must use exact registry version {REQUIRED_RUNNING_PROCESS_VERSION}"
    return None


def _parse_table(table: Mapping[str, object], context: str, *, replacement: bool) -> DependencyTable:
    entries = tuple(DependencySpec.from_toml(str(key), value) for key, value in table.items())
    return DependencyTable(context=context, replacement=replacement, entries=entries)


def _parse_dependency_tables_at(scope: Mapping[str, object], context: str) -> list[DependencyTable]:
    tables: list[DependencyTable] = []
    for table_name in DEPENDENCY_TABLES:
        table = scope.get(table_name)
        if isinstance(table, Mapping):
            location = f"{context}.{table_name}" if context else table_name
            tables.append(_parse_table(table, location, replacement=False))
    return tables


# stringly: edge
def parse_manifest(raw: Mapping[str, object]) -> CargoManifest:  # noqa: C901 -- Existing release bindings scan; ratchet complexity 12.
    """Parse raw TOML manifest tables into typed `CargoManifest`."""

    tables: list[DependencyTable] = []
    for scope_name, scope in raw.items():
        if scope_name in DEPENDENCY_TABLES and isinstance(scope, Mapping):
            tables.append(_parse_table(scope, str(scope_name), replacement=False))
        elif scope_name == "workspace" and isinstance(scope, Mapping):
            tables.extend(_parse_dependency_tables_at(scope, "workspace"))
        elif scope_name == "target" and isinstance(scope, Mapping):
            for target_name, target in scope.items():
                if isinstance(target, Mapping):
                    tables.extend(_parse_dependency_tables_at(target, f"target.{target_name}"))
        elif scope_name == "patch" and isinstance(scope, Mapping):
            for source, patch_table in scope.items():
                if isinstance(patch_table, Mapping):
                    tables.append(_parse_table(patch_table, f"patch.{source}", replacement=True))
        elif scope_name == "replace" and isinstance(scope, Mapping):
            tables.append(_parse_table(scope, "replace", replacement=True))
    return CargoManifest(tables=tuple(tables))


def running_process_release_violations(manifest: CargoManifest | Mapping[str, object]) -> list[str]:
    """Return every non-release-ready `running-process` manifest binding."""

    typed = manifest if isinstance(manifest, CargoManifest) else parse_manifest(manifest)
    findings: list[str] = []
    for table in typed.tables:
        for spec in table.entries:
            violation = dependency_release_violation(spec, table.context, replacement=table.replacement)
            if violation is not None:
                findings.append(violation)
    return findings


def load_manifest(path: Path) -> CargoManifest:
    with path.open("rb") as handle:
        parsed = tomllib.load(handle)
    if not isinstance(parsed, Mapping):
        raise ValueError(f"{path}: Cargo manifest root is not a TOML table")
    return parse_manifest(parsed)


def tracked_cargo_manifests(repository: Path) -> list[Path]:
    """Return all tracked Cargo manifests without walking untracked content."""

    result = subprocess.run(
        [
            "git",
            "-C",
            str(repository),
            "ls-files",
            "-z",
            "--",
            "Cargo.toml",
            ":(glob)**/Cargo.toml",
        ],
        check=False,
        capture_output=True,
    )
    if result.returncode != 0:
        detail = result.stderr.decode(errors="replace").strip()
        raise RuntimeError(f"cannot list tracked Cargo manifests: {detail}")

    return [repository / Path(raw.decode()) for raw in result.stdout.split(b"\0") if raw]


def release_blockers(manifests: Iterable[Path]) -> list[ReleaseIssue]:
    """Report every tracked manifest that cannot use the released substrate."""

    blockers: list[ReleaseIssue] = []
    for manifest_path in manifests:
        for violation in running_process_release_violations(load_manifest(manifest_path)):
            blockers.append(ReleaseIssue(manifest=str(manifest_path), violation=violation))
    return blockers


def parse_args(arguments: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--repo",
        type=Path,
        default=Path(__file__).resolve().parents[1],
        help="repository whose tracked Cargo.toml files are checked",
    )
    return parser.parse_args(arguments)


def main(arguments: Sequence[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if arguments is None else arguments)
    repository = args.repo.resolve()
    try:
        blockers = release_blockers(tracked_cargo_manifests(repository))
    except (OSError, RuntimeError, ValueError, tomllib.TOMLDecodeError) as error:
        print(f"release guard could not inspect Cargo manifests: {error}", file=sys.stderr)
        return 2

    if not blockers:
        return 0

    print("release blocked: running-process is not the exact released registry dependency", file=sys.stderr)
    for issue in blockers:
        print(f"  {issue.manifest}: {issue.violation}", file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
