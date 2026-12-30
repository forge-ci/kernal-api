"""Shared helpers for the workflow-step scripts (GEN-005: no shell in `run:`).

Every workflow `run:` step is one line calling a `ci/*.py` script; the control
flow those steps used to carry inline lives in the scripts, built on these
helpers. Standard library only.
"""

from __future__ import annotations

import io
import subprocess
import sys
from collections.abc import Callable, MutableMapping
from dataclasses import dataclass
from pathlib import Path

try:
    from ci import _env
    from ci._env import EnvKey
except ImportError:  # run as a script: ci/ is sys.path[0]
    import _env
    from _env import EnvKey

REPO = Path(__file__).resolve().parent.parent


class StepError(RuntimeError):
    """A step failed; the message is printed as a GitHub `::error::`."""


@dataclass(frozen=True)
class Output:
    """A finished command's exit status and stdout lines."""

    returncode: int
    lines: tuple[str, ...]

    @property
    def text(self) -> str:
        return "\n".join(self.lines)


def drop_global_target_rustflags(
    env: MutableMapping[str, str] | None = None,
) -> MutableMapping[str, str]:
    """Remove soldr's job-wide `CARGO_ENCODED_RUSTFLAGS` (soldr#4597).

    `soldr prepare --target` (setup-soldr `cross-targets`) and `soldr env`
    export the target's link flags both target-scoped
    (`CARGO_TARGET_<TRIPLE>_RUSTFLAGS`) and in the global
    `CARGO_ENCODED_RUSTFLAGS`, which host rustc probes and build scripts also
    read: `-C linker-flavor=lld-link` then fails every host probe. The
    target-scoped copy alone carries the flags for `--target` builds.
    """
    return _env.pop_key(EnvKey.CARGO_ENCODED_RUSTFLAGS, env)


def show(arguments: list[str]) -> None:
    print("+ " + " ".join(arguments), flush=True)


def run(
    arguments: list[str],
    *,
    cwd: Path | None = None,
    env: dict[str, str] | None = None,
    check: bool = True,
) -> int:
    """Run a command with inherited stdio; raise on failure when `check`."""
    show(arguments)
    returncode = subprocess.run(arguments, cwd=cwd, env=env, check=False).returncode
    if check and returncode != 0:
        raise StepError(f"{' '.join(arguments)} exited {returncode}")
    return returncode


def read(
    arguments: list[str],
    *,
    cwd: Path | None = None,
    env: dict[str, str] | None = None,
    echo: bool = False,
    merge_stderr: bool = False,
) -> Output:
    """Run a command and collect its stdout by iterating the live pipe."""
    show(arguments)
    with subprocess.Popen(
        arguments,
        cwd=cwd,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT if merge_stderr else None,
        text=True,
        encoding="utf-8",
        errors="replace",
    ) as process:
        assert process.stdout is not None
        lines = []
        for line in process.stdout:
            if echo:
                sys.stdout.write(line)
                sys.stdout.flush()
            lines.append(line.rstrip("\r\n"))
    return Output(process.returncode, tuple(lines))


def stdout_of(arguments: list[str], *, cwd: Path | None = None, env: dict[str, str] | None = None) -> str:
    """The stripped stdout of a command that must succeed."""
    output = read(arguments, cwd=cwd, env=env)
    if output.returncode != 0:
        raise StepError(f"{' '.join(arguments)} exited {output.returncode}")
    return output.text.strip()


def _append(key: EnvKey, line: str) -> None:
    path = _env.get(key)
    if not path:
        raise StepError(f"{key.value} is not set; run this inside a GitHub Actions step")
    with open(path, "a", encoding="utf-8") as handle:
        handle.write(line + "\n")


def set_env(name: str, value: str) -> None:
    """Export `name=value` to every later step of this job (GITHUB_ENV)."""
    _append(EnvKey.GITHUB_ENV, f"{name}={value}")


def set_output(name: str, value: str) -> None:
    """Export `name=value` as a step output (GITHUB_OUTPUT)."""
    _append(EnvKey.GITHUB_OUTPUT, f"{name}={value}")


def add_path(directory: str) -> None:
    """Prepend `directory` to PATH for subsequent steps (GITHUB_PATH)."""
    _append(EnvKey.GITHUB_PATH, directory)


def runner_temp() -> Path:
    return Path(_env.get(EnvKey.RUNNER_TEMP) or _env.get(EnvKey.TMPDIR) or "/tmp")


def group(title: str) -> None:
    print(f"::group::{title}", flush=True)


def endgroup() -> None:
    print("::endgroup::", flush=True)


def main_guard(function: Callable[[], int | None]) -> None:
    """Run `function()`, turning a StepError into `::error::` and exit 1."""
    # Redirected Windows stdout can default to CP1252. Actions expects UTF-8,
    # including nextest's Unicode progress lines echoed by read().
    if isinstance(sys.stdout, io.TextIOWrapper) and not sys.stdout.isatty():
        sys.stdout.reconfigure(encoding="utf-8")
    try:
        code = function()
    except StepError as error:
        print(f"::error::{error}", flush=True)
        sys.exit(1)
    sys.exit(code or 0)
