#!/usr/bin/env python3
"""Typed Stage-1 CI planner for `.github/workflows/ci.yml` (GEN-043 / soldr#5862).

Ingests raw GitHub Actions event context, repository variables, local-gate
attestation skip verdicts, and the optional Signal fleet-route availability
probe once inside the `verify` job, then emits:

- `plan`: compact JSON serialization of the frozen `CiPlan` dataclass consumed
  downstream via `fromJSON(needs.verify.outputs.plan || '{}').<field>`,
- `cache_key_pr`: `pr-<N>` on pull requests or empty string otherwise (for
  `astral-sh/setup-uv`'s `cache-suffix` under `CACHE-013`).
"""

# pyright: strict

from __future__ import annotations

import json
import re
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from enum import Enum
from pathlib import Path
from typing import NewType, TypedDict
from urllib.request import urlopen

try:
    from ci import _env
    from ci._env import EnvKey
except ImportError:  # run as a script: ci/ is sys.path[0]
    import _env
    from _env import EnvKey

MAIN_REF = "refs/heads/main"
QUEUE_TIER_LABEL = "ci-test"
FULL_TIER_LABEL = "ci-full"
SHA_RE = re.compile(r"[0-9a-fA-F]{40}")


class CiModeKind(Enum):
    """Execution tier selected for a CI workflow run."""

    MINIMAL = "minimal"
    TEST = "test"
    FULL = "full"


class CiEventKind(Enum):
    """Normalized GitHub Actions trigger event."""

    PULL_REQUEST = "pull_request"
    PULL_REQUEST_TARGET = "pull_request_target"
    PUSH = "push"
    MERGE_GROUP = "merge_group"
    WORKFLOW_DISPATCH = "workflow_dispatch"
    SCHEDULE = "schedule"
    OTHER = "other"


class ForgePoolMode(Enum):
    """Repository-level override for Forge pool routing."""

    HOSTED = "hosted"
    POOL = "pool"


CiModeWire = NewType("CiModeWire", str)


class CiPlanWire(TypedDict):
    """JSON wire schema serialized for `needs.verify.outputs.plan`."""

    mode: CiModeWire
    sha: str
    is_push: bool
    is_full: bool
    run_fast: bool
    run_lint: bool
    warn_unattested_lint: bool
    run_queue_tier: bool
    run_linux_cache_writer: bool
    run_cache_retention: bool
    run_cache_janitor: bool
    cancel_on_failure: bool
    use_pool: bool
    pool_eligible: bool
    lease_linux: bool
    lease_queue_tier: bool
    lease_lint: bool
    lease_push: bool
    pr_base_sha: str


@dataclass(frozen=True)
class ModeSelection:
    """Selected CI execution tier and exact candidate commit SHA."""

    mode: CiModeKind
    sha: str


@dataclass(frozen=True)
class GitHubEvent:
    """Typed projection of the GitHub Actions event JSON payload."""

    pr_labels: frozenset[str] = frozenset()
    pr_head_sha: str = ""
    pr_base_sha: str = ""
    pr_head_repo_full_name: str = ""
    pr_number: int | None = None
    dispatch_candidate_sha: str | None = None


@dataclass(frozen=True)
class CiPlanInputs:
    """Normalized GitHub Actions inputs ingested once by the Stage-1 planner."""

    event_kind: CiEventKind
    event: GitHubEvent
    github_sha: str
    github_ref: str
    github_repository: str
    skip_fast: bool
    skip_lint: bool
    forge_pool_labels: str
    forge_pool_mode: ForgePoolMode
    forge_pool_lease_class: str
    pool_unavailable: bool


@dataclass(frozen=True)
class CiPlan:
    """Typed workflow decision contract for `.github/workflows/ci.yml`."""

    mode: CiModeKind
    sha: str
    is_push: bool
    is_full: bool
    run_fast: bool
    run_lint: bool
    warn_unattested_lint: bool
    run_queue_tier: bool
    run_linux_cache_writer: bool
    run_cache_retention: bool
    run_cache_janitor: bool
    cancel_on_failure: bool
    use_pool: bool
    pool_eligible: bool
    lease_linux: bool
    lease_queue_tier: bool
    lease_lint: bool
    lease_push: bool
    pr_base_sha: str

    # stringly: edge
    def to_wire(self) -> CiPlanWire:
        return CiPlanWire(
            mode=CiModeWire(self.mode.value),
            sha=self.sha,
            is_push=self.is_push,
            is_full=self.is_full,
            run_fast=self.run_fast,
            run_lint=self.run_lint,
            warn_unattested_lint=self.warn_unattested_lint,
            run_queue_tier=self.run_queue_tier,
            run_linux_cache_writer=self.run_linux_cache_writer,
            run_cache_retention=self.run_cache_retention,
            run_cache_janitor=self.run_cache_janitor,
            cancel_on_failure=self.cancel_on_failure,
            use_pool=self.use_pool,
            pool_eligible=self.pool_eligible,
            lease_linux=self.lease_linux,
            lease_queue_tier=self.lease_queue_tier,
            lease_lint=self.lease_lint,
            lease_push=self.lease_push,
            pr_base_sha=self.pr_base_sha,
        )

    def to_compact_json(self) -> str:
        return json.dumps(self.to_wire(), separators=(",", ":"), sort_keys=True)


# stringly: edge
def parse_ci_mode(raw: str) -> CiModeKind:
    cleaned = raw.strip().lower()
    for member in CiModeKind:
        if member.value == cleaned:
            return member
    raise ValueError(f"unsupported CI mode: {raw!r}")


# stringly: edge
def parse_ci_event(raw: str) -> CiEventKind:
    cleaned = raw.strip().lower()
    for member in CiEventKind:
        if member is not CiEventKind.OTHER and member.value == cleaned:
            return member
    return CiEventKind.OTHER


# stringly: edge
def parse_forge_pool_mode(raw: str) -> ForgePoolMode:
    if raw.strip().lower() == ForgePoolMode.HOSTED.value:
        return ForgePoolMode.HOSTED
    return ForgePoolMode.POOL


# stringly: edge
# pyrighter: edge
def _parse_pr_labels(pr_obj: dict[object, object]) -> frozenset[str]:
    raw_labels: object = pr_obj.get("labels")
    if not isinstance(raw_labels, list):
        return frozenset()
    names: set[str] = set()
    for entry in raw_labels:  # pyright: ignore[reportUnknownVariableType]
        if isinstance(entry, dict):
            name: object = entry.get("name")  # pyright: ignore[reportUnknownMemberType,reportUnknownVariableType]
            if isinstance(name, str):
                names.add(name)
    return frozenset(names)


# stringly: edge
# pyrighter: edge
def _parse_nested_str(parent: dict[object, object], key: str, subkey: str) -> str:
    child: object = parent.get(key)
    if not isinstance(child, dict):
        return ""
    value: object = child.get(subkey)  # pyright: ignore[reportUnknownMemberType,reportUnknownVariableType]
    return value if isinstance(value, str) else ""


# stringly: edge
# pyrighter: edge
def _parse_pr_head_repo(pr_obj: dict[object, object]) -> str:
    head: object = pr_obj.get("head")
    if not isinstance(head, dict):
        return ""
    repo: object = head.get("repo")  # pyright: ignore[reportUnknownMemberType,reportUnknownVariableType]
    if not isinstance(repo, dict):
        return ""
    full_name: object = repo.get("full_name")  # pyright: ignore[reportUnknownMemberType,reportUnknownVariableType]
    return full_name if isinstance(full_name, str) else ""


# stringly: edge
# pyrighter: edge
def parse_github_event(raw_json: str) -> GitHubEvent:
    """Parse raw GitHub Actions event JSON into a frozen `GitHubEvent` record."""
    loaded: object = json.loads(raw_json)
    if not isinstance(loaded, dict):
        raise ValueError("GITHUB_EVENT_PATH must contain a JSON object")

    dispatch_sha = _parse_nested_str(loaded, "inputs", "candidate_sha") or None  # pyright: ignore[reportUnknownArgumentType]
    pr_obj: object = loaded.get("pull_request")  # pyright: ignore[reportUnknownMemberType,reportUnknownVariableType]
    if not isinstance(pr_obj, dict):
        return GitHubEvent(dispatch_candidate_sha=dispatch_sha)

    num_obj: object = pr_obj.get("number")  # pyright: ignore[reportUnknownMemberType,reportUnknownVariableType]
    pr_number = num_obj if isinstance(num_obj, int) and not isinstance(num_obj, bool) and num_obj > 0 else None
    return GitHubEvent(
        pr_labels=_parse_pr_labels(pr_obj),  # pyright: ignore[reportUnknownArgumentType]
        pr_head_sha=_parse_nested_str(pr_obj, "head", "sha"),  # pyright: ignore[reportUnknownArgumentType]
        pr_base_sha=_parse_nested_str(pr_obj, "base", "sha"),  # pyright: ignore[reportUnknownArgumentType]
        pr_head_repo_full_name=_parse_pr_head_repo(pr_obj),  # pyright: ignore[reportUnknownArgumentType]
        pr_number=pr_number,
        dispatch_candidate_sha=dispatch_sha,
    )


def _validate_sha(value: str | None) -> str:
    if value is None or SHA_RE.fullmatch(value) is None:
        raise ValueError("candidate SHA must be 40 hexadecimal characters")
    return value.lower()


def select_mode_and_sha(event_kind: CiEventKind, event: GitHubEvent, github_sha: str) -> ModeSelection:
    """Select the CI execution tier and exact candidate commit SHA (mirrors `ci/ci_mode.py`)."""
    if event_kind is CiEventKind.WORKFLOW_DISPATCH:
        return ModeSelection(CiModeKind.FULL, _validate_sha(event.dispatch_candidate_sha))
    if event_kind is CiEventKind.SCHEDULE:
        return ModeSelection(CiModeKind.FULL, _validate_sha(github_sha))
    if event_kind in (CiEventKind.PUSH, CiEventKind.MERGE_GROUP):
        return ModeSelection(CiModeKind.TEST, _validate_sha(github_sha))
    if event_kind is CiEventKind.PULL_REQUEST:
        # `ci-full` cannot select full mode: Windows and macOS are nightly and
        # release only (GEN-050).
        if event.pr_labels & {FULL_TIER_LABEL, QUEUE_TIER_LABEL}:
            mode = CiModeKind.TEST
        else:
            mode = CiModeKind.MINIMAL
        return ModeSelection(mode, _validate_sha(event.pr_head_sha))
    raise ValueError(f"unsupported CI event: {event_kind!r}")


def pr_cache_key(event: GitHubEvent) -> str:
    """Return `pr-<N>` when the event carries a pull request number, else empty string."""
    if event.pr_number is not None and event.pr_number > 0:
        return f"pr-{event.pr_number}"
    return ""


def compute_check_pool(
    event_kind: CiEventKind,
    event: GitHubEvent,
    github_repository: str,
    forge_pool_labels: str,
    forge_pool_mode: ForgePoolMode,
) -> bool:
    """True when this run is trusted and configured to probe/use the Forge pool."""
    if not forge_pool_labels.strip():
        return False
    if forge_pool_mode is ForgePoolMode.HOSTED:
        return False
    if event_kind is CiEventKind.PULL_REQUEST_TARGET:
        return False
    if event_kind is CiEventKind.PULL_REQUEST:
        return bool(github_repository) and event.pr_head_repo_full_name == github_repository
    return True


def build_plan(inputs: CiPlanInputs) -> CiPlan:
    """Compute the complete typed CI decision plan from normalized inputs."""
    selection = select_mode_and_sha(inputs.event_kind, inputs.event, inputs.github_sha)
    mode = selection.mode
    sha = selection.sha

    is_push = inputs.event_kind is CiEventKind.PUSH
    is_pull_request = inputs.event_kind is CiEventKind.PULL_REQUEST
    is_full = mode is CiModeKind.FULL
    is_main_push = is_push and inputs.github_ref == MAIN_REF

    run_fast = not inputs.skip_fast
    run_lint = not inputs.skip_lint
    warn_unattested_lint = is_pull_request and run_lint
    run_queue_tier = (not is_pull_request) or bool(inputs.event.pr_labels & {FULL_TIER_LABEL, QUEUE_TIER_LABEL})
    run_linux_cache_writer = is_push
    run_cache_retention = is_main_push
    run_cache_janitor = inputs.event_kind not in (
        CiEventKind.PULL_REQUEST,
        CiEventKind.WORKFLOW_DISPATCH,
        CiEventKind.SCHEDULE,
    )
    cancel_on_failure = is_pull_request and (not is_full)

    check_pool = compute_check_pool(
        inputs.event_kind,
        inputs.event,
        inputs.github_repository,
        inputs.forge_pool_labels,
        inputs.forge_pool_mode,
    )
    use_pool = check_pool and (not inputs.pool_unavailable)
    has_lease_class = bool(inputs.forge_pool_lease_class.strip())
    pool_eligible = use_pool and has_lease_class

    return CiPlan(
        mode=mode,
        sha=sha,
        is_push=is_push,
        is_full=is_full,
        run_fast=run_fast,
        run_lint=run_lint,
        warn_unattested_lint=warn_unattested_lint,
        run_queue_tier=run_queue_tier,
        run_linux_cache_writer=run_linux_cache_writer,
        run_cache_retention=run_cache_retention,
        run_cache_janitor=run_cache_janitor,
        cancel_on_failure=cancel_on_failure,
        use_pool=use_pool,
        pool_eligible=pool_eligible,
        lease_linux=pool_eligible and (not is_full),
        lease_queue_tier=pool_eligible and run_queue_tier,
        lease_lint=pool_eligible and run_lint,
        lease_push=pool_eligible and is_push,
        pr_base_sha=inputs.event.pr_base_sha if is_pull_request else "",
    )


def probe_pool_unavailable(fleet_route_url: str) -> bool:
    """Run the pinned `fleet_route.py` probe in an isolated output file; fail open to pool."""
    if not fleet_route_url.strip():
        return False
    try:
        with tempfile.TemporaryDirectory(prefix="kernal-fleet-route-") as directory:
            script = Path(directory) / "fleet_route.py"
            probe_out = Path(directory) / "probe.out"
            probe_out.write_text("", encoding="utf-8")
            with urlopen(fleet_route_url, timeout=10) as response:
                script.write_bytes(response.read())
            completed = subprocess.run(
                [sys.executable, str(script)],
                env=_env.child_env({EnvKey.GITHUB_OUTPUT: str(probe_out)}),
                check=False,
            )
            if completed.returncode != 0:
                print("::warning::Signal probe exited non-zero; queueing on forge-pool")
                return False
            recorded: dict[str, str] = {}
            for line in probe_out.read_text(encoding="utf-8").splitlines():
                if "=" in line:
                    key, val = line.split("=", 1)
                    recorded[key] = val
            return _env.is_on_value(recorded.get("pool-unavailable"))
    except OSError:
        print("::warning::Signal status unknown; queueing on forge-pool")
        return False


def main() -> None:
    event_kind = parse_ci_event(_env.require(EnvKey.GITHUB_EVENT_NAME))
    event = parse_github_event(Path(_env.require(EnvKey.GITHUB_EVENT_PATH)).read_text(encoding="utf-8"))
    github_sha = _env.require(EnvKey.GITHUB_SHA)
    github_ref = _env.get_str(EnvKey.GITHUB_REF)
    github_repository = _env.get_str(EnvKey.GITHUB_REPOSITORY)
    forge_pool_labels = _env.get_str(EnvKey.FORGE_POOL_LABELS)
    forge_pool_mode = parse_forge_pool_mode(_env.get_str(EnvKey.FORGE_POOL_MODE))
    forge_pool_lease_class = _env.get_str(EnvKey.FORGE_POOL_LEASE_CLASS)

    should_probe = compute_check_pool(
        event_kind,
        event,
        github_repository,
        forge_pool_labels,
        forge_pool_mode,
    )
    pool_unavailable = probe_pool_unavailable(_env.get_str(EnvKey.FLEET_ROUTE_URL)) if should_probe else False

    plan = build_plan(
        CiPlanInputs(
            event_kind=event_kind,
            event=event,
            github_sha=github_sha,
            github_ref=github_ref,
            github_repository=github_repository,
            skip_fast=_env.flag(EnvKey.SKIP_FAST),
            skip_lint=_env.flag(EnvKey.SKIP_LINT),
            forge_pool_labels=forge_pool_labels,
            forge_pool_mode=forge_pool_mode,
            forge_pool_lease_class=forge_pool_lease_class,
            pool_unavailable=pool_unavailable,
        )
    )
    cache_key = pr_cache_key(event)
    encoded = plan.to_compact_json()
    with Path(_env.require(EnvKey.GITHUB_OUTPUT)).open("a", encoding="utf-8") as output:
        output.write(f"plan={encoded}\ncache_key_pr={cache_key}\n")
    print(f"CI plan: mode={plan.mode.value} sha={plan.sha} use_pool={plan.use_pool} pool_eligible={plan.pool_eligible}")


if __name__ == "__main__":
    try:
        main()
    except (KeyError, ValueError) as error:
        print(f"::error::{error}", file=sys.stderr)
        raise SystemExit(1) from error
