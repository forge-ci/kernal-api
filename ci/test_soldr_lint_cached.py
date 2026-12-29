"""Guard tests for unified `soldr lint` + client-side `zccache fp` caching."""

from __future__ import annotations

import re
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import tomllib

from ci import py_lint, soldr_lint_cached

ROOT = Path(__file__).resolve().parents[1]


class SoldrLintMetadataTests(unittest.TestCase):
    def test_cargo_toml_declares_unified_rust_python_and_shell_steps(self) -> None:
        manifest = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
        lint = manifest["workspace"]["metadata"]["soldr"]["lint"]
        self.assertEqual(lint["steps"], ["fmt", "clippy", "dylint", "python", "shell"])
        self.assertIn(["python3", "ci/env_access_ratchet.py"], lint["extra"])
        self.assertIn(["python3", "ci/env_flag_boundary.py"], lint["extra"])
        self.assertIn(["python3", "ci/lint_stringly.py"], lint["extra"])
        self.assertTrue(any("pyrighter" in cmd for cmd in lint["extra"]))
        self.assertEqual(lint["python"]["ruff"]["version"], "0.16.7")
        self.assertTrue(lint["python"]["ruff"]["check"])
        self.assertTrue(lint["python"]["ruff"]["black"])
        self.assertTrue(lint["python"]["ruff"]["isort"])
        self.assertEqual(lint["python"]["basedpyright"]["mode"], "off")
        self.assertEqual(lint["shell"]["version"], "0.11.0.1")
        self.assertEqual(lint["shell"]["severity"], "info")

    def test_fast_job_runs_soldr_lint_python_and_pyrighter(self) -> None:
        text = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        fast = re.search(r"(?ms)^  fast:\n(.*?)(?=^  [\w-]+:\n|\Z)", text)
        self.assertIsNotNone(fast)
        assert fast is not None
        body = fast.group(1)
        self.assertIn("run: soldr lint python --check", body)
        self.assertIn("pyrighter", body)
        self.assertNotIn("ruff check", body)
        self.assertNotIn("ruff format", body)
        self.assertNotIn("basedpyright", body)

    def test_py_lint_uses_soldr_lint_python_and_pyrighter(self) -> None:
        self.assertEqual(py_lint.COMMAND, ("soldr", "lint", "python", "--check"))
        self.assertIn("pyrighter", py_lint.PYRIGHTER_COMMAND)
        source = (ROOT / "ci/py_lint.py").read_text(encoding="utf-8")
        self.assertNotIn("ruff", source)
        self.assertNotIn("basedpyright", source)


class ZccacheFpCachingTests(unittest.TestCase):
    def test_cache_hit_skips_soldr_lint(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cache = root / ".cache/soldr-lint-fp.json"
            calls: list[list[str]] = []

            def fake_run(cmd: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
                calls.append(cmd)
                return subprocess.CompletedProcess(cmd, returncode=1)

            with patch("ci.soldr_lint_cached.subprocess.run", side_effect=fake_run):
                rc = soldr_lint_cached.run_cached_command(
                    ("soldr", "lint", "--check"),
                    cache_file=cache,
                    root=root,
                )

            self.assertEqual(rc, 0)
            self.assertEqual(len(calls), 1)
            self.assertEqual(calls[0][:5], ["zccache", "fp", "--cache-file", str(cache), "check"])

    def test_cache_miss_runs_soldr_lint_and_marks_success(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cache = root / ".cache/soldr-lint-fp.json"
            calls: list[list[str]] = []

            def fake_run(cmd: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
                calls.append(cmd)
                return subprocess.CompletedProcess(cmd, returncode=0)

            with patch("ci.soldr_lint_cached.subprocess.run", side_effect=fake_run):
                rc = soldr_lint_cached.run_cached_command(
                    ("soldr", "lint", "--check"),
                    cache_file=cache,
                    root=root,
                )

            self.assertEqual(rc, 0)
            self.assertEqual(len(calls), 3)
            self.assertEqual(calls[0][4], "check")
            self.assertEqual(calls[1], ["soldr", "lint", "--check"])
            self.assertEqual(calls[2], ["zccache", "fp", "--cache-file", str(cache), "mark-success"])

    def test_cache_miss_marks_failure_and_propagates_exit_code(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cache = root / ".cache/soldr-lint-fp.json"
            calls: list[list[str]] = []

            def fake_run(cmd: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
                calls.append(cmd)
                rc = 2 if cmd[0] == "soldr" else 0
                return subprocess.CompletedProcess(cmd, returncode=rc)

            with patch("ci.soldr_lint_cached.subprocess.run", side_effect=fake_run):
                rc = soldr_lint_cached.run_cached_command(
                    ("soldr", "lint", "--check"),
                    cache_file=cache,
                    root=root,
                )

            self.assertEqual(rc, 2)
            self.assertEqual(len(calls), 3)
            self.assertEqual(calls[2], ["zccache", "fp", "--cache-file", str(cache), "mark-failure"])

    def test_no_cache_bypasses_zccache_fp(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            calls: list[list[str]] = []

            def fake_run(cmd: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
                calls.append(cmd)
                return subprocess.CompletedProcess(cmd, returncode=0)

            with patch("ci.soldr_lint_cached.subprocess.run", side_effect=fake_run):
                rc = soldr_lint_cached.run_cached_command(
                    ("soldr", "lint", "python", "--check"),
                    cache_file=root / ".cache/soldr-py-lint-fp.json",
                    root=root,
                    no_cache=True,
                )

            self.assertEqual(rc, 0)
            self.assertEqual(calls, [["soldr", "lint", "python", "--check"]])

    def test_missing_zccache_fails_open_to_soldr_lint(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            calls: list[list[str]] = []

            def fake_run(cmd: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
                calls.append(cmd)
                if cmd[0] == "zccache":
                    raise FileNotFoundError("zccache")
                return subprocess.CompletedProcess(cmd, returncode=0)

            with patch("ci.soldr_lint_cached.subprocess.run", side_effect=fake_run):
                rc = soldr_lint_cached.run_cached_command(
                    ("soldr", "lint", "--check"),
                    cache_file=root / ".cache/soldr-lint-fp.json",
                    root=root,
                )

            self.assertEqual(rc, 0)
            self.assertEqual(calls[1], ["soldr", "lint", "--check"])
            self.assertEqual(len(calls), 2)


if __name__ == "__main__":
    unittest.main()
