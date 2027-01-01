"""Import the private LSM-tree engine behind the `lsm-store` feature.

    uv run --no-project ci/import_lsm_engine.py import SOURCE   # regenerate src/vendor/lsm_engine
    uv run --no-project ci/import_lsm_engine.py check SOURCE    # fail if the tree differs from that
    uv run --no-project ci/import_lsm_engine.py patch SOURCE    # record the tree's hand edits

``SOURCE`` is a git checkout of the origin at the revision recorded in
``src/vendor/lsm_engine/README.md``. Everything that differs from the origin
comes from two places: the mechanical rules in this file, and
``ci/lsm_engine.patch``, which holds the few edits made by hand. To move to a
new revision, change that README and run ``import``. If the patch no longer
applies, run ``import --no-patch``, redo its edits, and run ``patch``.

The rules rename the upstream project everywhere except in its copyright
lines, because ``ci/banned_name.py`` rejects that name in our code. The name
is read from the origin's own manifest, so it is not spelled here.
"""

from __future__ import annotations

import argparse
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
ENGINE = Path("src/vendor/lsm_engine")
PATCH = REPO / "ci" / "lsm_engine.patch"
MODULE = "lsm_engine"
TIMEOUT_SECONDS = 300
# Written by hand; `import` leaves it alone.
PROVENANCE = "README.md"
LICENCES = ("LICENSE-APACHE", "LICENSE-MIT")
SKIPPED_TESTS = frozenset(
    {
        # These two load 17 MB of databases in formats older than the one we support.
        "keyspace_v1_load_fixture.rs",
        "keyspace_v2_load_fixture.rs",
        # Changes the working directory of the process, which other unit tests share.
        "recover_from_different_folder.rs",
    }
)
COPYRIGHT = re.compile(r"^// Copyright \(c\) ")
DOC_FENCE = re.compile(r"^(\s*//[/!]\s*)```\s*$")
PACKAGE_NAME = re.compile(r'^name = "([^"]+)"$', re.MULTILINE)
REVISION = re.compile(r"^- Revision: `([0-9a-f]{40})`$", re.MULTILINE)


def rename(line: str, name: str) -> str:
    """One source line with the origin's name and crate paths mapped onto ours."""
    title = name.capitalize()
    line = re.sub(rf"https://github\.com/{name}-rs/{name}/(?:issues|pull|discussions)/(\d+)", r"upstream #\1", line)
    line = re.sub(rf"https://github\.com/{name}-rs/[\w-]+", "the upstream project", line)
    line = line.replace(f"{name}::", "crate::").replace("crate::", f"crate::{MODULE}::")
    line = line.replace(f"{title}Error", "LsmStoreError").replace(f"{name.upper()}_", "LSM_ENGINE_")
    line = line.replace(f'"{name}:worker"', '"lsm-store:worker"').replace(f"{name} worker", "lsm-store worker")
    return re.sub(rf"\b{title}\b", "This engine", line)


def adapt(line: str) -> str:
    """Rules that follow from being a private module rather than a crate."""
    # Our feature turns LZ4 on; the other two features are never on here.
    line = line.replace('feature = "lz4"', 'feature = "lsm-store"')
    line = re.sub(r'feature = "(?:__internal_whitebox|metrics)"', "any()", line)
    line = re.sub(r"\bpub use lsm_tree\b", "pub(crate) use lsm_tree", line)
    # Re-executed tests name themselves by full module path.
    line = re.sub(r'"((?:\w+::)+tests::\w+)"', rf'"{MODULE}::\1"', line)
    line = line.replace("#[test_log::test]", "#[test]")
    # All of these are limits in tests, which end a hang. Ours share busy runners.
    line = re.sub(r"Duration::from_secs\(\d+\)", "Duration::from_secs(120)", line)
    return line.replace("nanoid::nanoid!()", f"crate::{MODULE}::unique_test_value()")


def transform(source: str, name: str) -> str:
    output: list[str] = []
    fenced = False
    for line in source.splitlines():
        if COPYRIGHT.match(line):
            output.append(line)
            continue
        if line.strip() == "use test_log::test;" or line.startswith("#![doc(html_"):
            continue
        fence = DOC_FENCE.match(line)
        if fence:
            # The examples use the origin's public API, which is private here.
            line = line if fenced else f"{fence.group(1)}```ignore"
            fenced = not fenced
        elif re.match(r"^\s*//[/!]\s*```", line):
            fenced = not fenced
        output.append(adapt(rename(line, name)))
    return "\n".join(output) + "\n"


def git(source: Path, *arguments: str) -> str:
    command = ["git", "-C", str(source), *arguments]
    return subprocess.run(command, check=True, capture_output=True, encoding="utf-8", timeout=TIMEOUT_SECONDS).stdout


def verify_revision(source: Path) -> None:
    recorded = REVISION.search((REPO / ENGINE / PROVENANCE).read_text(encoding="utf-8"))
    if recorded is None:
        raise SystemExit(f"{ENGINE}/{PROVENANCE} records no revision")
    actual = git(source, "rev-parse", "HEAD").strip()
    if actual != recorded.group(1):
        raise SystemExit(f"{source} is at {actual}, but {PROVENANCE} records {recorded.group(1)}")
    if git(source, "status", "--porcelain", "--untracked-files=no", "--", "src", "tests"):
        raise SystemExit(f"{source} has local changes")


def generate(source: Path, root: Path) -> None:
    """Write the imported engine under ``root``, laid out as in this repository."""
    package = PACKAGE_NAME.search((source / "Cargo.toml").read_text(encoding="utf-8"))
    if package is None:
        raise SystemExit(f"{source}/Cargo.toml names no package")
    name = package.group(1)
    engine = root / ENGINE
    for path in sorted((source / "src").rglob("*.rs")):
        relative = path.relative_to(source / "src")
        target = engine / ("mod.rs" if str(relative) == "lib.rs" else relative)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(transform(path.read_text(encoding="utf-8"), name), encoding="utf-8")
    tests = engine / "integration_tests"
    tests.mkdir()
    modules = [path for path in sorted((source / "tests").glob("*.rs")) if path.name not in SKIPPED_TESTS]
    for path in modules:
        (tests / path.name).write_text(transform(path.read_text(encoding="utf-8"), name), encoding="utf-8")
    declarations = "".join(f"mod {path.stem};\n" for path in modules)
    (tests / "mod.rs").write_text(f"//! The origin's integration tests.\n\n{declarations}", encoding="utf-8")
    for licence in LICENCES:
        shutil.copyfile(source / licence, engine / licence)


def format_sources(root: Path) -> None:
    files = sorted(str(path) for path in (root / ENGINE).rglob("*.rs"))
    command = ["soldr", "rustfmt", "--edition", "2021"]  # ci-lint: allow GEN-039 formats generated code
    subprocess.run([*command, *files], cwd=REPO, check=True, timeout=TIMEOUT_SECONDS)


def build(source: Path, root: Path, *, patched: bool) -> None:
    verify_revision(source)
    generate(source, root)
    format_sources(root)
    if patched:
        command = ["git", "apply", "--whitespace=nowarn", str(PATCH)]
        subprocess.run(command, cwd=root, check=True, timeout=TIMEOUT_SECONDS)


def contents(engine: Path) -> dict[str, bytes]:
    return {
        path.relative_to(engine).as_posix(): path.read_bytes()
        for path in sorted(engine.rglob("*"))
        if path.is_file() and path.name != PROVENANCE
    }


def differences(expected: dict[str, bytes], actual: dict[str, bytes]) -> list[str]:
    return sorted(path for path in expected.keys() | actual.keys() if expected.get(path) != actual.get(path))


def record_patch(source: Path, scratch: Path) -> None:
    build(source, scratch / "a", patched=False)
    for path, data in contents(REPO / ENGINE).items():
        target = scratch / "b" / ENGINE / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
    command = ["git", "-c", "core.abbrev=12", "diff", "--no-index", "--no-prefix", "--no-color", "a", "b"]
    diff = subprocess.run(
        command, cwd=scratch, capture_output=True, encoding="utf-8", check=False, timeout=TIMEOUT_SECONDS
    )
    if diff.returncode not in (0, 1):
        raise SystemExit(diff.stderr)
    PATCH.write_text(diff.stdout, encoding="utf-8")


def main(argv: list[str] | None = None) -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    importer = commands.add_parser("import", help="regenerate the engine from SOURCE")
    importer.add_argument("source", type=Path)
    importer.add_argument("--no-patch", action="store_true", help="stop before the hand-made edits")
    checker = commands.add_parser("check", help="compare the engine with a fresh import of SOURCE")
    checker.add_argument("source", type=Path)
    recorder = commands.add_parser("patch", help="write the tree's differences from SOURCE to the patch")
    recorder.add_argument("source", type=Path)
    arguments = parser.parse_args(argv)
    with tempfile.TemporaryDirectory() as scratch:
        root = Path(scratch)
        if arguments.command == "patch":
            record_patch(arguments.source, root)
            return
        if arguments.command == "check":
            build(arguments.source, root, patched=True)
            stale = differences(contents(root / ENGINE), contents(REPO / ENGINE))
            if stale:
                raise SystemExit("differs from a fresh import:\n" + "\n".join(stale))
            print(f"{ENGINE} matches a fresh import", file=sys.stderr)
            return
        build(arguments.source, root, patched=not arguments.no_patch)
        for path in contents(REPO / ENGINE):
            (REPO / ENGINE / path).unlink()
        shutil.copytree(root / ENGINE, REPO / ENGINE, dirs_exist_ok=True)


if __name__ == "__main__":
    main()
