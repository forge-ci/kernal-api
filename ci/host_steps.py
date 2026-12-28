#!/usr/bin/env python3
"""The multi-command steps of ci.yml's `test` job (GEN-005). Nothing compiles.

``run-tests --target T``    replay this host's prebuilt nextest archive,
                            teeing the output to nextest-output.txt.
``prove-own-code``          fail unless this host ran its own platform tree.
``macos-widget --target T`` run the Linux-built AppKit widget proof.
"""

from __future__ import annotations

import argparse
import stat
import sys
from collections.abc import Mapping
from pathlib import Path

try:
    from ci import _env, gha
    from ci._env import EnvKey
except ImportError:  # run as a script: ci/ is sys.path[0]
    import _env
    import gha
    from _env import EnvKey

OUTPUT = Path("nextest-output.txt")
JUNIT_OUTPUT = Path("target/nextest/ci/junit-ci.xml")
MARKERS = {"Linux": "platform_linux::", "macOS": "platform_macos::", "Windows": "platform_win::"}


# Set, this makes the live ConPTY sidecar test skip, so CI must never set it:
# the host jobs are the only place that download path runs.
OFFLINE_VAR = "KERNAL_API_CONPTY_OFFLINE"


def check_offline_guard(env: Mapping[str, str]) -> None:
    """Fail when CI would silently skip the live sidecar download test."""
    if env.get(EnvKey.CI.value) and OFFLINE_VAR in env:
        raise gha.StepError(f"{OFFLINE_VAR} must not be set in CI: it skips the live ConPTY sidecar fetch test")


def run_tests(target: str) -> int:
    check_offline_guard(_env.snapshot())
    # The filter expression is one argument: `not test(...)` must reach
    # nextest whole. Source-inspection tests read the Linux builder's tree.
    nextest_filter = ["-E", "not test(/^source_policy::/)"] if _env.get(EnvKey.RUNNER_OS) != "Linux" else []
    result = gha.read(
        [
            "cargo-nextest",
            "nextest",
            "run",
            "--profile",
            "ci",
            "--archive-file",
            f"kernal-tests-{target}.tar.zst",
            "--workspace-remap",
            ".",
            "--no-fail-fast",
            *nextest_filter,
        ],
        echo=True,
        merge_stderr=True,
    )
    OUTPUT.write_text(result.text + "\n", encoding="utf-8")
    if result.returncode != 0:
        raise gha.StepError(f"cargo-nextest exited {result.returncode}")
    return 0


def prove_own_code() -> int:
    marker = MARKERS.get(_env.get_str(EnvKey.RUNNER_OS), "")
    # Under `--profile ci`, passing tests are suppressed from stdout and recorded in JUnit XML.
    sources = [path for path in (OUTPUT, JUNIT_OUTPUT) if path.is_file()]
    if not marker or not any(marker in path.read_text(encoding="utf-8", errors="replace") for path in sources):
        raise gha.StepError(f"no {marker} test ran: this host did not execute its own code")
    return 0


def macos_widget(target: str) -> int:
    binary = Path("target") / target / "debug" / "kernal-tauri-smoke"
    binary.chmod(binary.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    gha.run([str(binary), "widget"])
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="ci.yml test job steps")
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("run-tests").add_argument("--target", required=True)
    sub.add_parser("prove-own-code")
    sub.add_parser("macos-widget").add_argument("--target", required=True)
    args = parser.parse_args(sys.argv[1:])
    if args.command == "run-tests":
        return run_tests(args.target)
    if args.command == "macos-widget":
        return macos_widget(args.target)
    return prove_own_code()


if __name__ == "__main__":
    gha.main_guard(main)
