"""Every target `[workspace.metadata.soldr]` declares is linted in some CI mode."""

from __future__ import annotations

import unittest
from pathlib import Path

import tomllib
import yaml

from ci.lint_lane import CROSS_TARGETS, NATIVE_TARGETS

ROOT = Path(__file__).resolve().parent.parent
HOST = "x86_64-unknown-linux-gnu"


class LintTargetsTest(unittest.TestCase):
    def test_every_declared_target_is_linted(self) -> None:
        manifest = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
        declared = set(manifest["workspace"]["metadata"]["soldr"]["targets"])
        self.assertEqual(declared - {HOST, *CROSS_TARGETS, *NATIVE_TARGETS}, set())

    def test_ci_runs_the_cross_and_native_lints(self) -> None:
        jobs = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8"))["jobs"]
        cross = {row["target"] for row in jobs["cross_checks"]["strategy"]["matrix"]["include"]}
        self.assertEqual(set(CROSS_TARGETS) - cross, set())
        built = {row["target"] for row in jobs["build"]["strategy"]["matrix"]["include"]}
        self.assertEqual(set(NATIVE_TARGETS) - built, set())
        native = [s for s in jobs["build"]["steps"] if "ci.compile_lane lint-native" in str(s.get("run"))]
        self.assertEqual([s["if"] for s in native], [f"matrix.target == '{target}'" for target in NATIVE_TARGETS])


if __name__ == "__main__":
    unittest.main()
