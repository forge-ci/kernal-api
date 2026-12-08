"""Unit tests for ./push Dell remote-gate offload and prooft handoff."""

from __future__ import annotations

import importlib.machinery
import importlib.util
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parent.parent


def _load_push() -> ModuleType:
    loader = importlib.machinery.SourceFileLoader("kernal_push_script", str(ROOT / "push"))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    assert spec is not None
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


push_mod = _load_push()


class PushOffloadTests(unittest.TestCase):
    def _make_tree(self, tmp: str) -> tuple[Path, Path]:
        base = Path(tmp)
        repo = base / "kernal-api"
        repo.mkdir()
        gate = base / "gh-runner" / "scripts" / "remote-gate.py"
        gate.parent.mkdir(parents=True)
        gate.write_text("#!/usr/bin/env python3\n", encoding="utf-8")
        return repo, gate

    def test_offloads_to_remote_gate_then_hands_off_to_prooft(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, gate = self._make_tree(tmp)
            ran: list[list[str]] = []
            handed: list[list[str]] = []
            code = push_mod.main(
                ["--no-pr"],
                env={},
                repo_root=repo,
                run_cmd=lambda cmd: (ran.append(cmd), 0)[1],
                exec_prooft=lambda cmd: (handed.append(cmd), 0)[1],
            )
            self.assertEqual(code, 0)
            self.assertEqual(
                ran,
                [["uv", "run", "--no-project", "python", str(gate), "auto", str(repo), "--prooft"]],
            )
            self.assertEqual(handed, [["uvx", "--from", push_mod.PROOFT, "prooft", "--push", "--no-pr"]])

    def test_falls_back_locally_only_on_ex_tempfail(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, _ = self._make_tree(tmp)
            handed: list[list[str]] = []
            code = push_mod.main(
                [],
                env={},
                repo_root=repo,
                run_cmd=lambda _cmd: push_mod.EX_TEMPFAIL,
                exec_prooft=lambda cmd: (handed.append(cmd), 0)[1],
            )
            self.assertEqual(code, 0)
            self.assertEqual(len(handed), 1)

    def test_propagates_non_tempfail_remote_error_without_local_fallback(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, _ = self._make_tree(tmp)
            handed: list[list[str]] = []
            code = push_mod.main(
                [],
                env={},
                repo_root=repo,
                run_cmd=lambda _cmd: 2,
                exec_prooft=lambda cmd: (handed.append(cmd), 0)[1],
            )
            self.assertEqual(code, 2)
            self.assertEqual(handed, [])

    def test_local_flag_strips_local_and_bypasses_remote(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, _ = self._make_tree(tmp)
            ran: list[list[str]] = []
            handed: list[list[str]] = []
            code = push_mod.main(
                ["--local", "--no-pr"],
                env={},
                repo_root=repo,
                run_cmd=lambda cmd: (ran.append(cmd), 0)[1],
                exec_prooft=lambda cmd: (handed.append(cmd), 0)[1],
            )
            self.assertEqual(code, 0)
            self.assertEqual(ran, [])
            self.assertEqual(handed, [["uvx", "--from", push_mod.PROOFT, "prooft", "--push", "--no-pr"]])


if __name__ == "__main__":
    unittest.main()
