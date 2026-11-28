"""prooft lanes for `./push` (forge-ci/ci.yml GATE-014/GATE-017, forge-ci/soldr#4278).

    python3 ci/push_gate.py lint   # the [local.gate.lanes.lint] command (host soldr lint)
    python3 ci/push_gate.py gate   # the full local gate: `ci-lint local-gate run`

Both commands come from ci.toml, so the ci-lint pin is the one CI checks out
(`linter`). The full gate amends HEAD's message with the `Local-Gate:` and
`Ci-Attestation:` trailers CI's verify job reads; prooft accepts a
message-only amend. Set CI_LINT_GATE_REMOTE to run the lanes on a fleet host.
"""

from __future__ import annotations

import os
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def _ci_toml() -> dict:
    return tomllib.loads((ROOT / "ci.toml").read_text(encoding="utf-8"))


def lint_argv() -> list[str]:
    return list(_ci_toml()["local"]["gate"]["lanes"]["lint"]["run"])


def gate_argv() -> list[str]:
    repo, sha = _ci_toml()["linter"].split("@", 1)
    ci_lint = ["uvx", "--with", "pyyaml", "--from", f"git+https://github.com/{repo}@{sha}", "ci-lint"]
    return [*ci_lint, "local-gate", "run"]


def main(argv: list[str]) -> None:
    if argv[:1] not in (["lint"], ["gate"]):
        sys.exit("usage: ci/push_gate.py lint|gate")
    command = lint_argv() if argv[0] == "lint" else gate_argv()
    os.chdir(ROOT)
    os.execvp(command[0], [*command, *argv[1:]])


if __name__ == "__main__":
    main(sys.argv[1:])
