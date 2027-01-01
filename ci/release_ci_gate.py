"""Require a successful exact-SHA full CI dispatch before publication."""

from __future__ import annotations

import json
import re
import sys
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from typing import Any
from urllib.request import Request, urlopen

try:
    from ci import _env
    from ci._env import EnvKey
except ImportError:  # run as a script: ci/ is sys.path[0]
    import _env
    from _env import EnvKey

REQUIRED_JOBS = (
    ("Full coverage", "Full coverage sentinel did not pass"),
    ("Lint", "Lint did not pass in the full CI run"),
    ("Python lint", "Python lint did not pass in the full CI run"),
)


@dataclass(frozen=True)
class JobResult:
    name: str
    conclusion: str


def parse_job(job: Mapping[str, Any]) -> JobResult:  # pyrighter: edge
    return JobResult(str(job.get("name")), str(job.get("conclusion")))


def failures(
    run: Mapping[str, Any],
    jobs: Sequence[Mapping[str, Any]],
    candidate_sha: str,
    run_id: str,
) -> list[str]:
    errors: list[str] = []
    if not re.fullmatch(r"[0-9a-fA-F]{40}", candidate_sha):
        errors.append("candidate SHA is not a 40-character commit ID")
    if run.get("id") != int(run_id):
        errors.append("CI run ID mismatch")
    if str(run.get("head_sha", "")).lower() != candidate_sha.lower():
        errors.append("CI run tested a different SHA")
    if run.get("event") != "workflow_dispatch" or not str(run.get("path", "")).split("@", 1)[0].endswith(
        ".github/workflows/ci.yml"
    ):
        errors.append("CI run is not an explicit full candidate dispatch")
    if run.get("status") != "completed" or run.get("conclusion") != "success":
        errors.append("CI run did not complete successfully")
    # PR and merge-queue heads may skip lint on a proof; a dispatch never does.
    for name, missing in REQUIRED_JOBS:
        found = [job for job in map(parse_job, jobs) if job.name == name]
        if len(found) != 1 or found[0].conclusion != "success":
            errors.append(missing)
    return errors


def get_json(url: str) -> dict[str, Any]:
    request = Request(
        url,
        headers={
            "Authorization": f"Bearer {_env.require(EnvKey.GITHUB_TOKEN)}",
            "Accept": "application/vnd.github+json",
        },
    )
    with urlopen(request, timeout=30) as response:
        return json.load(response)


def main() -> int:
    api = _env.get_str(EnvKey.GITHUB_API_URL, "https://api.github.com").rstrip("/")
    repo = _env.require(EnvKey.GITHUB_REPOSITORY)
    run_id = _env.require(EnvKey.FULL_CI_RUN_ID)
    candidate_sha = _env.require(EnvKey.CANDIDATE_SHA)
    if not re.fullmatch(r"[1-9][0-9]*", run_id):
        raise ValueError("full CI run ID must be a positive integer")
    base = f"{api}/repos/{repo}/actions/runs/{run_id}"
    run = get_json(base)
    jobs: list[dict[str, Any]] = []
    page = 1
    while True:
        batch = get_json(f"{base}/jobs?per_page=100&page={page}")["jobs"]
        jobs.extend(batch)
        if len(batch) < 100:
            break
        page += 1
    errors = failures(run, jobs, candidate_sha, run_id)
    for error in errors:
        print(f"::error::release CI gate: {error}", file=sys.stderr)
    if errors:
        return 1
    print(f"Exact-SHA full CI passed: {run_id} at {candidate_sha}")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (KeyError, OSError, ValueError) as error:
        print(f"::error::release CI gate: {error}", file=sys.stderr)
        raise SystemExit(1) from error
