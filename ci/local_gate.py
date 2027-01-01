"""Run the minimal Linux tests through bosn's pinned act2 engine; lint on the host.

`--job linux` replays the minimal `linux` workflow job, which holds no
formatting, Clippy, Ruff or Dylint step. `--job lint` runs the lint phase on the
host through `soldr lint` (ci/lint_lane.py): lint never runs under bosn. Full and
other native platform jobs remain remote until their complete coverage has local
evidence.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
from collections.abc import Mapping
from dataclasses import dataclass
from enum import Enum
from pathlib import Path
from typing import TypeVar

if __package__:
    from . import _env  # pylint: disable=relative-beyond-top-level
    from ._env import EnvKey  # pylint: disable=relative-beyond-top-level
    from .platform_host import NativeHost, native_host  # pylint: disable=relative-beyond-top-level
else:
    import _env
    from _env import EnvKey
    from platform_host import NativeHost, native_host

JsonValue = str | int | float | bool | None | list["JsonValue"] | dict[str, "JsonValue"]
ROOT = Path(__file__).resolve().parent.parent
WORKFLOW = ".github/workflows/ci.yml"
# bosn names the repository after the checkout's origin URL. The repository
# moved to forge-ci; checkouts made before the move still say zackees (#436).
REPOSITORIES = frozenset({"forge-ci/kernal-api", "zackees/kernal-api"})
CI_LINT = "ci-lint @ git+https://github.com/forge-ci/ci.yml@80df3bd5d81d5c3ccf9a825f33eeaa7e55e65ba6"
PR_BASE_REF = "refs/remotes/origin/main"


class GateJob(Enum):
    LINUX = "linux"
    LINT = "lint"
    OTHER = "other"


class GateMode(Enum):
    MINIMAL = "minimal"
    TEST = "test"
    FULL = "full"
    OTHER = "other"


class RunState(Enum):
    DONE = "done"
    RUNNING = "running"
    OTHER = "other"


class RunConclusion(Enum):
    SUCCESS = "success"
    FAILURE = "failure"
    OTHER = "other"


class CleanupState(Enum):
    REMOVED = "removed"
    PENDING = "pending"
    FAILED = "failed"
    OTHER = "other"


class RunEngine(Enum):
    ACT = "act"
    OTHER = "other"


class RunTrigger(Enum):
    PR = "pr"
    WORKFLOW_DISPATCH = "workflow_dispatch"
    OTHER = "other"


class RunEvent(Enum):
    PULL_REQUEST = "pull_request"
    PUSH = "push"
    OTHER = "other"


_EnumT = TypeVar("_EnumT", bound=Enum)


# stringly: edge
def _parse_enum(enum_cls: type[_EnumT], raw: str, fallback: _EnumT) -> _EnumT:
    for member in enum_cls:
        if member is not fallback and raw == member.value:
            return member
    return fallback


# stringly: edge
def parse_gate_job(raw: str) -> GateJob:
    return _parse_enum(GateJob, raw, GateJob.OTHER)


# stringly: edge
def parse_gate_mode(raw: str) -> GateMode:
    return _parse_enum(GateMode, raw, GateMode.OTHER)


# stringly: edge
def parse_run_state(raw: str) -> RunState:
    return _parse_enum(RunState, raw, RunState.OTHER)


# stringly: edge
def parse_run_conclusion(raw: str) -> RunConclusion:
    return _parse_enum(RunConclusion, raw, RunConclusion.OTHER)


# stringly: edge
def parse_cleanup_state(raw: str) -> CleanupState:
    return _parse_enum(CleanupState, raw, CleanupState.OTHER)


# stringly: edge
def parse_run_engine(raw: str) -> RunEngine:
    return _parse_enum(RunEngine, raw, RunEngine.OTHER)


# stringly: edge
def parse_run_trigger(raw: str) -> RunTrigger:
    return _parse_enum(RunTrigger, raw, RunTrigger.OTHER)


# stringly: edge
def parse_run_event(raw: str) -> RunEvent:
    return _parse_enum(RunEvent, raw, RunEvent.OTHER)


def _require_str(mapping: Mapping[str, JsonValue], key: str) -> str:
    value = mapping.get(key)
    if not isinstance(value, str):
        raise ValueError("bosn record is missing identity or completion fields")
    return value


def _require_strict_int(mapping: Mapping[str, JsonValue], key: str) -> int:
    value = mapping.get(key)
    if type(value) is not int:
        raise ValueError("bosn record is missing numeric completion evidence")
    return value


def bosn_command(*arguments: str) -> list[str]:
    """Use the latest published bosn and an optional owned state dir.

    Never pin a bosn release here: the machine shares one bosn daemon, and an
    older client is refused by a newer daemon (bosn#509).
    """
    argv = ["uvx", "bosn@latest", *arguments]
    state = _env.get(EnvKey.BOSN_GATE_STATE_DIR)
    if state:
        argv.extend(["--state-dir", str(Path(state).resolve())])
    return argv


def verify_pr_base(ref: str) -> None:
    """A feature branch used as its own base can silently omit diff-gated tests."""
    if ref != PR_BASE_REF:
        raise ValueError("origin/HEAD must name main; run git remote set-head origin -a")


# stringly: edge
def verify_native_host(host: NativeHost) -> None:
    """This lane cannot attest x64 tests through ARM emulation or another OS."""
    if (
        host.system != "Linux"
        or host.machine.lower() not in {"x86_64", "amd64"}
        or host.docker_platform.lower() not in {"linux/x86_64", "linux/amd64"}
    ):
        raise ValueError("minimal Linux attestation requires a native Linux x64 host and Docker daemon")


@dataclass(frozen=True)
class RunProof:
    workspace: Path
    sha: str
    dirty: JsonValue
    engine: RunEngine
    act_version: str
    workflow: str
    job: GateJob
    mode: GateMode
    state: RunState
    conclusion: RunConclusion
    exit_code: int
    total: int
    completed: int
    failed: int
    git_tree: str
    trigger: RunTrigger
    event: RunEvent
    cleanup: CleanupState
    payload_sha256: str

    # stringly: edge
    @classmethod
    def from_json(cls, raw: Mapping[str, JsonValue]) -> RunProof:
        """Validate the wire document before treating it as evidence."""
        schema_version = raw.get("schema_version")
        act_exit_code = raw.get("act_exit_code")
        tree_digest = raw.get("tree_digest")
        if (
            type(schema_version) is not int
            or schema_version != 1
            or raw.get("provider") != "github"
            or raw.get("repository") not in REPOSITORIES
            or type(act_exit_code) is not int
            or act_exit_code != 0
            or not isinstance(tree_digest, str)
            or re.fullmatch(r"[0-9a-f]{64}", tree_digest) is None
        ):
            raise ValueError("bosn record lacks a successful source snapshot identity")
        workspace = _require_str(raw, "workspace")
        sha = _require_str(raw, "sha")
        engine = parse_run_engine(_require_str(raw, "engine"))
        act_version = _require_str(raw, "act_version")
        workflow = _require_str(raw, "workflow")
        job = parse_gate_job(_require_str(raw, "job"))
        mode = parse_gate_mode(_require_str(raw, "mode"))
        state = parse_run_state(_require_str(raw, "state"))
        conclusion = parse_run_conclusion(_require_str(raw, "conclusion"))
        git_tree = _require_str(raw, "git_tree")
        trigger = parse_run_trigger(_require_str(raw, "trigger"))
        event = parse_run_event(_require_str(raw, "event"))
        cleanup = parse_cleanup_state(_require_str(raw, "cleanup"))
        payload_sha256 = _require_str(raw, "payload_sha256")
        jobs = raw.get("jobs")
        if not isinstance(jobs, dict) or "dirty" not in raw:
            raise ValueError("bosn record is missing snapshot or job evidence")
        exit_code = _require_strict_int(raw, "exit_code")
        total = _require_strict_int(jobs, "total")
        completed = _require_strict_int(jobs, "completed")
        failed = _require_strict_int(jobs, "failed")
        return cls(
            Path(workspace).resolve(),
            sha,
            raw["dirty"],
            engine,
            act_version,
            workflow,
            job,
            mode,
            state,
            conclusion,
            exit_code,
            total,
            completed,
            failed,
            git_tree,
            trigger,
            event,
            cleanup,
            payload_sha256,
        )


def verify_run(
    proof: RunProof,
    workspace: Path,
    sha: str,
    git_tree: str,
    *,
    job: GateJob | str = GateJob.LINUX,
) -> None:
    """Reject unrelated, dirty, partial, failed, or upstream-act runs."""
    expected_job = job if isinstance(job, GateJob) else parse_gate_job(job)
    if (
        proof.workspace != workspace.resolve()
        or proof.sha != sha
        or proof.dirty is not None
        or proof.engine is not RunEngine.ACT
        or "-act2." not in proof.act_version
        or proof.workflow != WORKFLOW
        or proof.job is not expected_job
        or proof.mode is not GateMode.MINIMAL
        or proof.git_tree != git_tree
        or re.fullmatch(r"[0-9a-f]{40}", git_tree) is None
        or proof.trigger is not RunTrigger.PR
        or proof.event is not RunEvent.PULL_REQUEST
        or re.fullmatch(r"[0-9a-f]{64}", proof.payload_sha256) is None
    ):
        raise ValueError("bosn run does not prove this clean minimal Linux lane")
    if (
        proof.state is not RunState.DONE
        or proof.conclusion is not RunConclusion.SUCCESS
        or proof.exit_code != 0
        or proof.total < 1
        or proof.completed != proof.total
        or proof.failed != 0
        or proof.cleanup is not CleanupState.REMOVED
    ):
        raise ValueError("bosn run did not complete every selected job successfully")


class CommandFailed(RuntimeError):
    """A gate subprocess failed; carries what it said on stderr (#420)."""


def output(argv: list[str]) -> str:
    """Temporary-file capture avoids pipe-held EOF and capture-then-wait.

    stderr is captured too and replayed, so a failure reports bosn's own
    reason (a daemon version mismatch, say) instead of a bare exit status.
    """
    with (
        tempfile.TemporaryFile(mode="w+", encoding="utf-8") as stream,
        tempfile.TemporaryFile(mode="w+", encoding="utf-8") as errors,
    ):
        completed = subprocess.run(argv, cwd=ROOT, stdout=stream, stderr=errors, check=False)
        errors.seek(0)
        said = errors.read()
        sys.stderr.write(said)
        if completed.returncode != 0:
            tail = "\n".join(said.strip().splitlines()[-40:]) or "(no stderr)"
            raise CommandFailed(
                f"{shlex.join(argv)} exited {completed.returncode}:\n{tail}\n"
                "If another session runs a different bosn release, set BOSN_GATE_STATE_DIR "
                "to a private directory so this gate owns its daemon."
            )
        stream.seek(0)
        return stream.read()


def document(argv: list[str]) -> dict[str, JsonValue]:
    raw = json.loads(output(argv))
    if not isinstance(raw, dict):
        raise TypeError("expected a bosn JSON object")
    return raw


def run_fast_guards() -> None:
    """Catch workflow and source guard failures before paying for an engine."""
    subprocess.run(
        [
            "uv",
            "run",
            "--no-project",
            "--with",
            CI_LINT,
            "--with",
            "pyyaml==6.0.2",
            "--python",
            "3.12",
            "python",
            "-m",
            "unittest",
            "discover",
            "-s",
            "ci",
            "-p",
            "test_*.py",
        ],
        cwd=ROOT,
        check=True,
    )


LINT_COMMAND = (
    "uv",
    "run",
    "--no-project",
    "--with",
    "running-process==4.10.20",
    "--python",
    "3.12",
    "python",
    "ci/lint_lane.py",
)


def run_lint() -> None:
    """RUST-033: the remote lint phase for every target it covers (ci/lint_lane.py).

    The process is replaced rather than spawned, so the lane script owns the
    terminal and its exit status is the lane's verdict.
    """
    os.chdir(ROOT)
    os.execvp(LINT_COMMAND[0], list(LINT_COMMAND))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--job", choices=(GateJob.LINUX.value, GateJob.LINT.value), default=GateJob.LINUX.value)
    args = parser.parse_args()
    selected_job = parse_gate_job(args.job)
    if selected_job is GateJob.LINT:
        run_lint()
    verify_pr_base(output(["git", "symbolic-ref", "refs/remotes/origin/HEAD"]).strip())
    if output(["git", "status", "--porcelain", "--untracked-files=normal"]).strip():
        raise ValueError("commit the worktree before running its local gate")
    run_fast_guards()
    verify_native_host(
        native_host(
            output(["docker", "info", "--format", "{{.OSType}}/{{.Architecture}}"]).strip(),
        )
    )
    sha = output(["git", "rev-parse", "HEAD"]).strip()
    git_tree = output(["git", "rev-parse", "HEAD^{tree}"]).strip()
    submitted = document(
        bosn_command(
            "ci",
            "run",
            "--workspace",
            str(ROOT),
            "--workflow",
            WORKFLOW,
            "--job",
            args.job,
            "--trigger",
            "pr",
            "--mode",
            "minimal",
            "--sha",
            sha,
            "--timeout-secs",
            "7200",
            "--json",
        )
    )
    # bosn >= 0.1.2x returns the run record, keyed by "id".
    run_id = submitted.get("run", submitted.get("id"))
    if not isinstance(run_id, str) or not run_id:
        raise ValueError("bosn did not return a run ID")
    print(f"bosn local gate run: {run_id}", flush=True)
    subprocess.run(bosn_command("ci", "wait", run_id), cwd=ROOT, check=True)
    report = output(bosn_command("ci", "show", run_id, "--json"))
    raw = json.loads(report)
    if not isinstance(raw, dict):
        raise TypeError("expected the original bosn JSON object")
    proof = RunProof.from_json(raw)
    verify_run(proof, ROOT, sha, git_tree, job=selected_job)
    if __package__:
        from .replay_evidence import verify_checks  # pylint: disable=relative-beyond-top-level
    else:
        from replay_evidence import verify_checks
    verify_checks(raw, ROOT, sha, git_tree, args.job)
    if (
        output(["git", "rev-parse", "HEAD"]).strip() != sha
        or output(["git", "status", "--porcelain", "--untracked-files=normal"]).strip()
    ):
        raise ValueError("worktree changed while the local gate ran")
    report_path = _env.get(EnvKey.CI_LINT_GATE_REPLAY_REPORT)
    if report_path:
        Path(report_path).write_text(report, encoding="utf-8")
    print(f"Passed minimal {args.job} on {proof.act_version}: {sha}", flush=True)


if __name__ == "__main__":
    main()
