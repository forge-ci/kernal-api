"""Unit tests for ./push GATE-014 thin delegate and paired remote attestation handoff."""

from __future__ import annotations

import os
import runpy
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent.parent
PUSH_SCRIPT = ROOT / "push"


class PushScriptTests(unittest.TestCase):
    def test_gate_014_thin_delegate_line_budget(self):
        lines = PUSH_SCRIPT.read_text(encoding="utf-8").splitlines()
        self.assertLessEqual(len(lines), 25, f"./push must stay <= 25 LOC per GATE-014 (found {len(lines)})")
        self.assertIn("a129070b29dfc05fddd4efe39fb151e584c03451", "\n".join(lines))

    def _run_push(self, argv: list[str], env: dict[str, str]) -> tuple[str, list[str], dict[str, str]]:
        captured: list[tuple[str, list[str], dict[str, str]]] = []

        def fake_execvpe(file: str, args: list[str], child_env: dict[str, str]) -> None:
            captured.append((file, list(args), dict(child_env)))

        with (
            patch.object(os, "execvpe", side_effect=fake_execvpe),
            patch.dict(os.environ, env, clear=True),
            patch("sys.argv", [str(PUSH_SCRIPT), *argv]),
        ):
            runpy.run_path(str(PUSH_SCRIPT), run_name="__main__")
        self.assertEqual(len(captured), 1)
        return captured[0]

    def test_sets_soldr_remote_build_when_paired(self):
        with tempfile.TemporaryDirectory() as tmp:
            soldr_home = Path(tmp)
            (soldr_home / "forge-ci-registration").write_text("ok", encoding="utf-8")
            exe, args, env = self._run_push(
                ["--no-pr"],
                {"SOLDR_HOME": str(soldr_home), "SOLDR_PORCELAIN": "1"},
            )
            self.assertEqual(exe, "uvx")
            self.assertEqual(args[3:], ["prooft", "--push", "--no-pr"])
            self.assertEqual(env.get("SOLDR_REMOTE_BUILD"), "1")
            self.assertNotIn("SOLDR_PORCELAIN", env)

    def test_local_flag_bypasses_remote_build_and_is_stripped(self):
        with tempfile.TemporaryDirectory() as tmp:
            soldr_home = Path(tmp)
            (soldr_home / "forge-ci-registration").write_text("ok", encoding="utf-8")
            _, args, env = self._run_push(
                ["--local", "--no-pr"],
                {"SOLDR_HOME": str(soldr_home)},
            )
            self.assertEqual(args[3:], ["prooft", "--push", "--no-pr"])
            self.assertNotIn("SOLDR_REMOTE_BUILD", env)

    def test_unpaired_host_does_not_force_remote_build(self):
        with tempfile.TemporaryDirectory() as tmp:
            _, args, env = self._run_push([], {"SOLDR_HOME": tmp})
            self.assertEqual(args[3:], ["prooft", "--push"])
            self.assertNotIn("SOLDR_REMOTE_BUILD", env)


if __name__ == "__main__":
    unittest.main()
