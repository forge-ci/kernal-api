"""Select a CI tier and the exact source commit for each event."""

import json
import os
import re
import subprocess
import sys
import urllib.error
import urllib.request
from pathlib import Path


def _sha(value):
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-fA-F]{40}", value):
        raise ValueError("candidate SHA must be 40 hexadecimal characters")
    return value.lower()


def select(event_name, event, github_sha):
    if event_name == "workflow_dispatch":
        return "full", _sha(event.get("inputs", {}).get("candidate_sha"))
    if event_name == "push":
        # The expensive tier: a main push re-proves main with the full matrix
        # (hosted macOS included) and Full coverage.
        return "full", _sha(github_sha)
    if event_name == "merge_group":
        # The queue proves the exact merge commit on the Linux-only standard
        # lane. Hosted macOS runners can sit queued past the ruleset's
        # check_response_timeout (run 41534759807 waited ~87 min on one), so
        # they stay off the queue path; main push, dispatch and `ci-full` keep them.
        return "test", _sha(github_sha)
    if event_name == "pull_request":
        pr = event["pull_request"]
        labels = {label["name"] for label in pr.get("labels", [])}
        mode = "full" if "ci-full" in labels else "test" if "ci-test" in labels else "minimal"
        return mode, _sha(pr["head"]["sha"])
    raise ValueError(f"unsupported CI event: {event_name}")


def current_pr_event(event, repository, token):
    """Read labels again on re-runs without changing the validated candidate."""
    pr = event["pull_request"]
    number = event["number"]
    if (
        not token
        or not re.fullmatch(r"[\w.-]+/[\w.-]+", repository)
        or not isinstance(number, int)
        or isinstance(number, bool)
        or number <= 0
        or pr["base"]["repo"]["full_name"] != repository
    ):
        raise ValueError("current PR labels require a token and the original base repository")
    request = urllib.request.Request(
        f"https://api.github.com/repos/{repository}/pulls/{number}",
        headers={
            "Authorization": f"Bearer {token}",
            "Accept": "application/vnd.github+json",
            "Cache-Control": "no-cache",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=20) as response:
            current = json.load(response)
    except (OSError, ValueError) as error:
        raise ValueError("cannot read current PR labels; re-run all jobs when the API is available") from error
    if (
        not isinstance(current, dict)
        or current.get("number") != number
        or current.get("state") != "open"
        or current.get("base", {}).get("repo", {}).get("full_name") != repository
        or current.get("head", {}).get("sha") != pr["head"]["sha"]
        or not isinstance(current.get("labels"), list)
        or any(not isinstance(label, dict) or not isinstance(label.get("name"), str) for label in current["labels"])
    ):
        raise ValueError("PR identity or labels changed; validate the current head")
    return {**event, "pull_request": current}


def pr_event_for_run(event):
    """Hosted runs use the API; bosn's unpublished candidate uses its bound fixture."""
    source = os.environ.get("CI_MODE_EVENT_SOURCE", "github")
    if source == "github":
        return current_pr_event(event, os.environ.get("GITHUB_REPOSITORY", ""), os.environ.get("GITHUB_TOKEN", ""))
    if source != "bosn":
        raise ValueError("unknown CI mode event source")
    event_path = Path(os.environ.get("GITHUB_EVENT_PATH", "")).resolve()
    if os.environ.get("ACT") != "true" or not event_path.is_relative_to(Path("/var/run/act").resolve()):
        raise ValueError("bosn event source requires the local act runner's event fixture")
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    if event["pull_request"]["head"]["sha"] != head:
        raise ValueError("bosn PR fixture does not match the checked-out candidate")
    return event


def main():
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text(encoding="utf-8"))
    if os.environ["GITHUB_EVENT_NAME"] == "pull_request":
        event = pr_event_for_run(event)
    mode, sha = select(os.environ["GITHUB_EVENT_NAME"], event, os.environ["GITHUB_SHA"])
    with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8") as output:
        output.write(f"mode={mode}\nsha={sha}\n")
    print(f"CI mode: {mode}; source SHA: {sha}")


if __name__ == "__main__":
    try:
        main()
    except (KeyError, ValueError) as error:
        print(f"::error::{error}", file=sys.stderr)
        raise SystemExit(1) from error
