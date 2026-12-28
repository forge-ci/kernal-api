"""The single required context: fail when any job of this run attempt did not succeed.

It reads the run attempt's full job list instead of ``needs.*.result``: a
reusable-workflow job can end ``cancelled`` while its caller reports success,
and a job added later is covered without editing this gate or the ruleset.
Standard library only; the job-list call retries so a rate limit cannot turn a
green run red.

Superseded-run exception (kernal-api#600 incident): GitHub resolves a required
context by the *latest* check run of that name at the head SHA, so a duplicate
run that is cancelled after a sibling run already went green would otherwise
post a later ``failure`` and block the PR forever. When -- and only when --
every blocking job of this attempt concluded ``cancelled`` AND another run of
this same workflow at the same head SHA already has a ``CI summary`` job that
concluded ``success`` (read from the API, with retries), this gate passes and
names the run it defers to. Any failure, timeout, startup failure or approval
wait still fails, as does a cancellation with no green sibling.

Live-sibling exception (pull_request only): ``gh pr create --label`` fires
``opened`` and ``labeled`` seconds apart, so concurrency cancels one run while
its sibling is still queued or running and has no gate conclusion yet. For a
``pull_request`` run whose only non-success is cancellation, a same-SHA sibling
of this workflow that is ``queued`` or ``in_progress`` also counts: it posts its
own later ``CI summary``, which then wins, so a red sibling still blocks. It is
not extended to ``merge_group`` or ``push``: the merge queue merges on the
first green required context, so an early pass there could merge a commit
before the sibling's verdict exists.

A sibling run that completed with any conclusion other than ``success`` never
counts, even if its gate passed: that gate may itself have deferred to this run,
and two cancelled runs must not vouch for each other.
"""

from __future__ import annotations

import json
import sys
import time
import urllib.error
import urllib.request
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from enum import Enum

try:
    from ci import _env
    from ci._env import EnvKey
except ImportError:  # run as a script: ci/ is sys.path[0]
    import _env
    from _env import EnvKey


class JobConclusion(Enum):
    SUCCESS = "success"
    SKIPPED = "skipped"
    NEUTRAL = "neutral"
    FAILURE = "failure"
    CANCELLED = "cancelled"
    TIMED_OUT = "timed_out"
    STARTUP_FAILURE = "startup_failure"
    ACTION_REQUIRED = "action_required"
    OTHER = "other"


class RunStatus(Enum):
    QUEUED = "queued"
    IN_PROGRESS = "in_progress"
    WAITING = "waiting"
    PENDING = "pending"
    REQUESTED = "requested"
    COMPLETED = "completed"
    OTHER = "other"


class TriggerEvent(Enum):
    PULL_REQUEST = "pull_request"
    OTHER = "other"


BLOCKING_CONCLUSIONS = frozenset(
    {
        JobConclusion.FAILURE,
        JobConclusion.CANCELLED,
        JobConclusion.TIMED_OUT,
        JobConclusion.STARTUP_FAILURE,
        JobConclusion.ACTION_REQUIRED,
    }
)
# Only the gate itself is exempt: it is still running while it reads the job
# list, so it cannot police its own conclusion. Maintenance jobs are not exempt:
# the gate `needs` cache-retention, so a skipped one passes and a failed one
# blocks. The cache janitor must run after this gate (GEN-022), so it is still
# queued here and has no conclusion to judge; it is not hidden by name either.
EXEMPT_PREFIXES = ("CI summary",)
ATTEMPTS = 6
LIVE_STATUSES = frozenset(
    {
        RunStatus.QUEUED,
        RunStatus.IN_PROGRESS,
        RunStatus.WAITING,
        RunStatus.PENDING,
        RunStatus.REQUESTED,
    }
)
LIVE_SIBLING_EVENTS = frozenset({TriggerEvent.PULL_REQUEST})

# Jobs that only judge other jobs of this run under `if: always()`. In a
# cancelled run they see cancelled `needs` and conclude `failure` as a
# consequence, not as independent evidence (observed on run 42372367018).
# They are tolerated in the superseded case only; the green sibling at the same
# SHA has already run its own copy of each to success.
DERIVED_AGGREGATES = frozenset({"Full coverage"})


# stringly: edge
def parse_conclusion(raw: object) -> JobConclusion | None:
    if not isinstance(raw, str):
        return None
    for member in JobConclusion:
        if member is not JobConclusion.OTHER and raw == member.value:
            return member
    return JobConclusion.OTHER


# stringly: edge
def parse_status(raw: object) -> RunStatus | None:
    if not isinstance(raw, str):
        return None
    for member in RunStatus:
        if member is not RunStatus.OTHER and raw == member.value:
            return member
    return RunStatus.OTHER


# stringly: edge
def parse_event(raw: object) -> TriggerEvent:
    if raw == TriggerEvent.PULL_REQUEST.value:
        return TriggerEvent.PULL_REQUEST
    return TriggerEvent.OTHER


@dataclass(frozen=True)
class WorkflowJob:
    """Typed view of one GitHub Actions job record."""

    name: str
    conclusion: JobConclusion | None
    status: RunStatus | None = None
    html_url: str = ""
    raw_conclusion: str | None = None
    raw_status: str | None = None

    @classmethod
    def from_json(cls, raw: Mapping[str, object]) -> WorkflowJob:
        raw_conclusion = raw.get("conclusion")
        raw_status = raw.get("status")
        url = raw.get("html_url")
        return cls(
            name=str(raw["name"]),
            conclusion=parse_conclusion(raw_conclusion),
            status=parse_status(raw_status),
            html_url=url if isinstance(url, str) else "",
            raw_conclusion=raw_conclusion if isinstance(raw_conclusion, str) else None,
            raw_status=raw_status if isinstance(raw_status, str) else None,
        )

    @property
    def label(self) -> str:
        return self.raw_conclusion or self.raw_status or "pending"


@dataclass(frozen=True)
class WorkflowRun:
    """Typed view of one GitHub Actions workflow run record."""

    run_id: str
    workflow_id: str
    head_sha: str
    event: TriggerEvent
    run_attempt: str
    status: RunStatus | None
    conclusion: JobConclusion | None
    html_url: str
    raw_status: str | None = None

    @classmethod
    def from_json(cls, raw: Mapping[str, object]) -> WorkflowRun:
        run_id = str(raw.get("id", ""))
        raw_status = raw.get("status")
        html_url = raw.get("html_url")
        return cls(
            run_id=run_id,
            workflow_id=str(raw.get("workflow_id", "")),
            head_sha=str(raw.get("head_sha", "")),
            event=parse_event(raw.get("event")),
            run_attempt=str(raw.get("run_attempt", 1)),
            status=parse_status(raw_status),
            conclusion=parse_conclusion(raw.get("conclusion")),
            html_url=html_url if isinstance(html_url, str) else run_id,
            raw_status=raw_status if isinstance(raw_status, str) else None,
        )


def _coerce_job(item: WorkflowJob | Mapping[str, object]) -> WorkflowJob:
    return item if isinstance(item, WorkflowJob) else WorkflowJob.from_json(item)


def fetch(url: str, token: str) -> dict[str, object]:
    """GET one page, retrying transient and rate-limit failures with backoff."""
    request = urllib.request.Request(
        url,
        headers={
            "Accept": "application/vnd.github+json",
            "Authorization": f"Bearer {token}",
            "X-GitHub-Api-Version": "2022-11-28",
        },
    )
    for attempt in range(1, ATTEMPTS + 1):
        try:
            with urllib.request.urlopen(request, timeout=30) as response:
                payload = json.load(response)
                if not isinstance(payload, dict):
                    raise ValueError("expected JSON object from GitHub API")
                return payload
        except (urllib.error.URLError, TimeoutError, json.JSONDecodeError) as error:
            if attempt == ATTEMPTS:
                raise
            delay = min(2**attempt, 60)
            print(f"job list call failed ({error}); retry {attempt}/{ATTEMPTS - 1} in {delay}s", flush=True)
            time.sleep(delay)
    raise AssertionError("unreachable")


def _extract_jobs(payload: Mapping[str, object]) -> list[WorkflowJob]:
    raw_jobs = payload.get("jobs")
    if not isinstance(raw_jobs, list):
        return []
    return [WorkflowJob.from_json(item) for item in raw_jobs if isinstance(item, Mapping)]


def list_jobs(repo: str, run_id: str, attempt: str, token: str) -> list[WorkflowJob]:
    """Every job of one terminal attempt; the page count is fixed by the first page."""
    base = f"https://api.github.com/repos/{repo}/actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100"
    first = fetch(f"{base}&page=1", token)
    jobs = _extract_jobs(first)
    total_raw = first.get("total_count", 0)
    total = total_raw if isinstance(total_raw, int) else 0
    pages = -(-total // 100)
    for page in range(2, pages + 1):
        jobs.extend(_extract_jobs(fetch(f"{base}&page={page}", token)))
    return jobs


def blocking_jobs(jobs: Sequence[WorkflowJob | Mapping[str, object]]) -> list[WorkflowJob]:
    typed = [_coerce_job(job) for job in jobs]
    return [job for job in typed if not job.name.startswith(EXEMPT_PREFIXES) and job.conclusion in BLOCKING_CONCLUSIONS]


def only_cancellations(blocked: Sequence[WorkflowJob | Mapping[str, object]]) -> bool:
    """True when the attempt's only non-success is its own cancellation."""
    typed = [_coerce_job(job) for job in blocked]
    cancelled = [job for job in typed if job.conclusion is JobConclusion.CANCELLED]
    derived = [job for job in typed if job.name in DERIVED_AGGREGATES and job.conclusion is JobConclusion.FAILURE]
    return bool(cancelled) and len(cancelled) + len(derived) == len(typed)


def green_summary(jobs: Sequence[WorkflowJob | Mapping[str, object]]) -> WorkflowJob | None:
    for item in jobs:
        job = _coerce_job(item)
        if job.name.startswith(EXEMPT_PREFIXES) and job.conclusion is JobConclusion.SUCCESS:
            return job
    return None


def superseding_run(repo: str, run_id: str, token: str) -> str | None:
    """Return a description of the sibling run at this head SHA that this cancelled run defers to.

    Siblings are runs of the same workflow file at the same head SHA. Creation
    order is not used: duplicate runs can share a creation second (#600's two
    runs were both created 08:20:44Z). A sibling qualifies when its gate has
    already concluded success, or (pull_request only) when it is still live and
    will publish its own, later, ``CI summary``. A completed sibling that did
    not conclude ``success`` never qualifies.
    """
    own = WorkflowRun.from_json(fetch(f"https://api.github.com/repos/{repo}/actions/runs/{run_id}", token))
    allow_live = own.event in LIVE_SIBLING_EVENTS
    url = (
        f"https://api.github.com/repos/{repo}/actions/workflows/{own.workflow_id}/runs"
        f"?head_sha={own.head_sha}&per_page=100"
    )
    payload = fetch(url, token)
    raw_runs = payload.get("workflow_runs")
    if not isinstance(raw_runs, list):
        return None
    for raw_run in raw_runs:
        if not isinstance(raw_run, Mapping):
            continue
        run = WorkflowRun.from_json(raw_run)
        if run.run_id == str(run_id) or run.head_sha != own.head_sha:
            continue
        if run.status is RunStatus.COMPLETED and run.conclusion is not JobConclusion.SUCCESS:
            continue
        summary = green_summary(list_jobs(repo, run.run_id, run.run_attempt, token))
        if summary is not None:
            return f"green {run.html_url} ({summary.html_url})"
        if allow_live and run.status in LIVE_STATUSES:
            status_label = run.raw_status or (run.status.value if run.status is not None else "")
            return f"live ({status_label}) run {run.run_id} {run.html_url}, whose own CI summary will follow"
    return None


def main() -> int:
    repo = _env.require(EnvKey.GITHUB_REPOSITORY)
    run_id = _env.require(EnvKey.GITHUB_RUN_ID)
    attempt = _env.require(EnvKey.GITHUB_RUN_ATTEMPT)
    token = _env.require(EnvKey.GITHUB_TOKEN)
    jobs = list_jobs(repo, run_id, attempt, token)
    for job in jobs:
        print(f"{job.label:>16}  {job.name}")
    blocked = blocking_jobs(jobs)
    if only_cancellations(blocked):
        sibling = superseding_run(repo, run_id, token)
        if sibling is not None:
            print(f"\nCI summary: this run was cancelled, but it is superseded by {sibling}; passing")
            return 0
    if blocked:
        print(f"\nCI summary blocked by {len(blocked)} job(s):")
        for job in blocked:
            print(f"::error title=CI summary::{job.name} concluded {job.label} ({job.html_url})")
        return 1
    print(f"\nCI summary: {len(jobs)} job(s), none unsuccessful")
    return 0


if __name__ == "__main__":
    sys.exit(main())
