"""Select a CI tier and the exact source commit for each event."""

import json
import re
import sys
from pathlib import Path

try:
    from ci import _env
    from ci._env import EnvKey
except ImportError:  # run as a script: ci/ is sys.path[0]
    import _env
    from _env import EnvKey


def _sha(value):
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-fA-F]{40}", value):
        raise ValueError("candidate SHA must be 40 hexadecimal characters")
    return value.lower()


def select(event_name, event, github_sha):
    if event_name == "workflow_dispatch":
        return "full", _sha(event.get("inputs", {}).get("candidate_sha"))
    if event_name == "schedule":
        return "full", _sha(github_sha)
    if event_name in ("push", "merge_group"):
        # A main push and the queue prove the exact commit on the Linux-only
        # standard lane. Hosted macOS runners are a scarce org-wide pool: a
        # full matrix per merge queued other repos' release smoke jobs behind
        # it, and the queue can outwait the ruleset's check_response_timeout
        # (run 41534759807 waited ~87 min on one). The full matrix and Full
        # coverage run only nightly and on an exact-SHA dispatch (the release
        # gate, ci/release_ci_gate.py).
        return "test", _sha(github_sha)
    if event_name == "pull_request":
        pr = event["pull_request"]
        labels = {label["name"] for label in pr.get("labels", [])}
        mode = "test" if labels & {"ci-full", "ci-test"} else "minimal"
        return mode, _sha(pr["head"]["sha"])
    raise ValueError(f"unsupported CI event: {event_name}")


def main():
    event = json.loads(Path(_env.require(EnvKey.GITHUB_EVENT_PATH)).read_text(encoding="utf-8"))
    mode, sha = select(_env.require(EnvKey.GITHUB_EVENT_NAME), event, _env.require(EnvKey.GITHUB_SHA))
    with Path(_env.require(EnvKey.GITHUB_OUTPUT)).open("a", encoding="utf-8") as output:
        output.write(f"mode={mode}\nsha={sha}\n")
    print(f"CI mode: {mode}; source SHA: {sha}")


if __name__ == "__main__":
    try:
        main()
    except (KeyError, ValueError) as error:
        print(f"::error::{error}", file=sys.stderr)
        raise SystemExit(1) from error
