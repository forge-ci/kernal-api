"""prooft's `lint` lane for `./push` (forge-ci/ci.yml GATE-014/017/019).

Runs `ci-lint local-gate run` -- the lint-only local gate
(ci.toml [local.gate]: the CI guards and host `soldr lint`, never bosn) -- with ci.toml's `linter`
pin, the one CI checks out. The gate amends HEAD's message with the
tree-bound `Local-Gate:` and per-gate `Ci-Attestation:` trailers CI's verify
job checks; prooft accepts a message-only amend. Tests are not run here: CI
runs them (owner directive 2026-11-28).

prooft then stamps this lane's own gates (`lane: lint` in
ci-attestations.yml). A gate attested twice is invalid (ci-lint `duplicate`),
so the gate's records for that lane are dropped from the message first;
prooft's record replaces them.
"""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
from pathlib import Path

import tomllib

ROOT = Path(__file__).resolve().parents[1]
PROOFT_LANE = "lint"
TRAILER = "Ci-Attestation: "


def ci_lint_url() -> str:
    linter = tomllib.loads((ROOT / "ci.toml").read_text(encoding="utf-8"))["linter"]
    repo, sha = linter.split("@", 1)
    return f"git+https://github.com/{repo}@{sha}"


def gate_argv() -> list[str]:
    return [
        *("uvx", "--with", "pyyaml", "--from", ci_lint_url()),
        *("ci-lint", "local-gate", "run"),
    ]


def _lane_of(line: str) -> str | None:
    if not line.startswith(TRAILER):
        return None
    try:
        record = json.loads(line[len(TRAILER) :])
    except json.JSONDecodeError:
        return None
    lane = record.get("lane") if isinstance(record, dict) else None
    return lane if isinstance(lane, str) else None


def without_lane(message: str, lane: str = PROOFT_LANE) -> str:
    """`message` minus the `Ci-Attestation:` records of `lane`."""
    kept = [line for line in message.splitlines() if _lane_of(line) != lane]
    return "\n".join(kept) + "\n"


def _git(*args: str) -> None:
    subprocess.run(["git", *args], cwd=ROOT, check=True)


def main() -> int:
    code = subprocess.run(gate_argv(), cwd=ROOT, check=False).returncode
    if code != 0:
        return code
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "message"
        _git("log", "-1", "--format=%B", f"--output={path}")
        message = path.read_text(encoding="utf-8")
        trimmed = without_lane(message)
        if trimmed != message:
            path.write_text(trimmed, encoding="utf-8")
            _git("commit", "--amend", "--no-verify", "--allow-empty", "-F", str(path))
    return 0


if __name__ == "__main__":
    sys.exit(main())
