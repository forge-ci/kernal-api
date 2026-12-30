#!/usr/bin/env python3
"""The multi-command steps of ci.yml's `dylints` job (GEN-005).

``select-compiler``
    Point RUSTC/RUSTUP_TOOLCHAIN at the pinned Dylint nightly
    (`--toolchain "$DYLINT_TOOLCHAIN"`) and put ci/dylint-shim on PATH.

``lint-libs-decision --mode M``
    Whether the lint libraries' own suites must run. Each is a ~70 s uncached
    nightly compile, so an ordinary PR that leaves the lints alone skips them.
    Main pushes, full mode, and any PR touching the lints, their shim, or this
    workflow run them. Any failure to fetch or diff keeps `run=true`: a stale
    base only widens the diff, so it errs toward running.

``lanes``
    The required Dylint aggregate (#363). The workspace pass always runs; when
    RUN_LINT_LIBRARY_TESTS is true the two lint libraries' suites run beside it
    (they share no target directory). Each lane logs to its own file, printed
    in a group once all finish, and every failing lane is named.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from dataclasses import dataclass
from enum import Enum
from pathlib import Path

try:
    from ci import _env, gha
    from ci._env import EnvKey
except ImportError:  # run as a script: ci/ is sys.path[0]
    import _env
    import gha
    from _env import EnvKey

LINT_SURFACES = re.compile(r"^(dylints/|ci/dylint-shim/|\.github/workflows/ci\.yml$)")


class DylintCommand(Enum):
    SELECT_COMPILER = "select-compiler"
    LINT_LIBS_DECISION = "lint-libs-decision"
    LANES = "lanes"


class CiModeKind(Enum):
    MINIMAL = "minimal"
    TEST = "test"
    FULL = "full"
    OTHER = "other"


class GithubEventKind(Enum):
    PULL_REQUEST = "pull_request"
    OTHER = "other"


# stringly: edge
def parse_mode(raw: str) -> CiModeKind:
    for member in (CiModeKind.MINIMAL, CiModeKind.TEST, CiModeKind.FULL):
        if raw == member.value:
            return member
    return CiModeKind.OTHER


# stringly: edge
def parse_event(raw: str | None) -> GithubEventKind:
    if raw == GithubEventKind.PULL_REQUEST.value:
        return GithubEventKind.PULL_REQUEST
    return GithubEventKind.OTHER


# stringly: edge
def parse_command(raw: str) -> DylintCommand:
    return DylintCommand(raw)


@dataclass(frozen=True)
class Lane:
    """One concurrently running Dylint lane."""

    name: str
    command: tuple[str, ...]
    cwd: str | None = None


def select_compiler() -> int:
    toolchain = _env.require(EnvKey.DYLINT_TOOLCHAIN)
    rustc = gha.stdout_of(["soldr", "rustup", "which", "--toolchain", toolchain, "rustc"])
    gha.set_env(EnvKey.RUSTC.value, rustc)
    gha.set_env(EnvKey.RUSTUP_TOOLCHAIN.value, toolchain)
    workspace = _env.get(EnvKey.GITHUB_WORKSPACE)
    base = Path(workspace) if workspace is not None else gha.REPO
    gha.add_path(str(base / "ci" / "dylint-shim"))
    return 0


def lint_libraries_unchanged(base_sha: str) -> bool:
    """True only when the PR diff provably leaves every lint surface alone."""
    if not base_sha:
        return False
    if gha.run(["git", "fetch", "--quiet", "--depth=1", "origin", base_sha], check=False) != 0:
        return False
    diff = gha.read(["git", "diff", "--name-only", base_sha, "HEAD"])
    if diff.returncode != 0:
        return False
    return not any(LINT_SURFACES.match(path) for path in diff.lines)


def lint_libs_decision(mode: str) -> int:
    run = True
    event = parse_event(_env.get(EnvKey.GITHUB_EVENT_NAME))
    parsed_mode = parse_mode(mode)
    if event is GithubEventKind.PULL_REQUEST and parsed_mode is not CiModeKind.FULL:
        run = not lint_libraries_unchanged(_env.get_str(EnvKey.BASE_SHA))
    value = "true" if run else "false"
    gha.set_output("run", value)
    print(f"lint-library tests: {value}")
    return 0


def lanes_to_run() -> list[Lane]:
    toolchain = _env.require(EnvKey.DYLINT_TOOLCHAIN)
    selected: list[Lane] = []
    if _env.flag(EnvKey.RUN_LINT_LIBRARY_TESTS):
        # Run from each crate so its .cargo/config.toml applies (RUST-016).
        # `soldr cargo +<nightly>`, not `soldr rustup run`: the latter can
        # inherit a stable rustc through PATH (soldr#4601), so rustc-dev
        # crates are not found (E0463 rustc_driver).
        selected += [
            Lane(
                "facade-boundary-tests",
                ("soldr", "cargo", f"+{toolchain}", "test"),
                "dylints/kernal_api_boundary",
            ),
            Lane(
                "platform-boundary-tests",
                ("soldr", "cargo", f"+{toolchain}", "test"),
                "dylints/kernal_api_platform_boundary",
            ),
        ]
    if not _env.flag(EnvKey.SKIP_WORKSPACE_DYLINT):
        selected.append(
            Lane(
                "workspace-dylint",
                (  # ci-lint: allow GEN-039 legacy lane; ci.yml runs soldr lint and sets SKIP_WORKSPACE_DYLINT=true
                    "soldr",
                    "cargo",
                    "dylint",
                    "--all",
                    "--workspace",
                    "--",
                    "--all-features",
                    "--all-targets",
                ),
            )
        )
    return selected


def lanes() -> int:
    logs = gha.runner_temp() / "dylint-lanes"
    logs.mkdir(parents=True, exist_ok=True)
    running: list[tuple[Lane, object, subprocess.Popen[bytes]]] = []
    if _env.flag(EnvKey.RUN_LINT_LIBRARY_TESTS):
        # `+<nightly>` skips the crates' rust-toolchain.toml component
        # install, and a persistent RUSTUP_HOME may hold a minimal nightly
        # without rustc-dev (E0463 rustc_driver), so install them here.
        gha.run(
            [
                "soldr",
                "rustup",
                "toolchain",
                "install",
                _env.require(EnvKey.DYLINT_TOOLCHAIN),
                "--profile",
                "minimal",
                "--component",
                "rustc-dev,llvm-tools-preview,rust-src",
            ]
        )
    opened: list[tuple[Lane, object, subprocess.Popen[bytes]]] = []
    for lane in lanes_to_run():
        log = (logs / f"{lane.name}.log").open("w", encoding="utf-8")
        gha.show(list(lane.command))
        opened.append(
            (lane, log, subprocess.Popen(lane.command, cwd=lane.cwd, stdout=log, stderr=subprocess.STDOUT))  # pylint: disable=consider-using-with
        )
    running = opened
    failed: list[str] = []
    for lane, log, process in running:
        if process.wait() != 0:
            failed.append(lane.name)
        getattr(log, "close")()
        gha.group(lane.name)
        print((logs / f"{lane.name}.log").read_text(encoding="utf-8", errors="replace"), flush=True)
        gha.endgroup()
    # This step is the required Dylint aggregate: it fails when any lane
    # fails, and the workspace pass always runs.
    if failed:
        raise gha.StepError(f"Dylint lanes failed: {' '.join(failed)}")
    workspace_log = logs / "workspace-dylint.log"
    if not _env.flag(EnvKey.SKIP_WORKSPACE_DYLINT) and (
        not workspace_log.is_file() or workspace_log.stat().st_size == 0
    ):
        raise gha.StepError("the workspace Dylint pass logged nothing")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="ci.yml dylints job steps")
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser(DylintCommand.SELECT_COMPILER.value)
    sub.add_parser(DylintCommand.LINT_LIBS_DECISION.value).add_argument("--mode", required=True)
    sub.add_parser(DylintCommand.LANES.value)
    args = parser.parse_args(sys.argv[1:])
    command = parse_command(args.command)
    if command is DylintCommand.SELECT_COMPILER:
        return select_compiler()
    if command is DylintCommand.LINT_LIBS_DECISION:
        return lint_libs_decision(args.mode)
    return lanes()


if __name__ == "__main__":
    gha.main_guard(main)
