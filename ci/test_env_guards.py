"""RED -> GREEN guard tests for typed env access, docs/env.json, and env-flag boundary."""

from __future__ import annotations

import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from ci import _env, env_access_ratchet, env_flag_boundary
from ci._env import EnvKey


class CanonicalPythonEnvFlagTests(unittest.TestCase):
    def test_canonical_flag_spellings_and_edge_cases(self) -> None:
        for on in ("1", "true", "TRUE", "yes", "Yes", "on", " ON "):
            self.assertIs(_env.parse_flag(on), True, on)
            self.assertTrue(_env.is_on_value(on))
            self.assertFalse(_env.is_off_value(on))
        for off in ("", "   ", "0", "false", "FALSE", "no", "No", "off", " OFF "):
            self.assertIs(_env.parse_flag(off), False, off)
            self.assertFalse(_env.is_on_value(off))
            self.assertTrue(_env.is_off_value(off))
        for invalid in (None, "2", "maybe", "always"):
            self.assertIsNone(_env.parse_flag(invalid))
            self.assertFalse(_env.is_on_value(invalid))
            self.assertFalse(_env.is_off_value(invalid))

    def test_typed_flag_and_child_env_roundtrip(self) -> None:
        with patch.dict(os.environ, {"RUN_LINT_LIBRARY_TESTS": "TRUE"}, clear=False):
            self.assertTrue(_env.flag(EnvKey.RUN_LINT_LIBRARY_TESTS))
        with patch.dict(os.environ, {"RUN_LINT_LIBRARY_TESTS": "false"}, clear=False):
            self.assertFalse(_env.flag(EnvKey.RUN_LINT_LIBRARY_TESTS))
        env = _env.child_env(
            {EnvKey.SOLDR_LINKER: "default"},
            remove=(EnvKey.CARGO_ENCODED_RUSTFLAGS,),
            base={"CARGO_ENCODED_RUSTFLAGS": "x", "KEEP": "1"},
        )
        self.assertEqual(env, {"KEEP": "1", "SOLDR_LINKER": "default"})


class EnvAccessRatchetTests(unittest.TestCase):
    def test_red_to_green_raw_vs_typed_access(self) -> None:
        # RED: raw Rust and Python env access are counted and rejected against a 0 baseline.
        bad_rs = 'fn f() { let _ = std::env::var("FOO"); cmd.env("BAR", "1"); }\n'
        self.assertEqual(env_access_ratchet.rust_count(bad_rs), 2)
        bad_py = 'import os\nx = os.environ["FOO"]\nsubprocess.run(["x"], env=dict(os.environ, BAR="1"))\n'
        self.assertEqual(env_access_ratchet.python_count(bad_py), 3)

        # GREEN: typed EnvKey and _env.child_env count as 0.
        good_rs = 'fn f() { let _ = crate::env::EnvKey::Home.get_os(); cmd.env_key(EnvKey::Home, "/x"); }\n'
        self.assertEqual(env_access_ratchet.rust_count(good_rs), 0)
        good_py = (
            "from ci import _env\n"
            "from ci._env import EnvKey\n"
            "def run() -> None:\n"
            "    env = _env.child_env({EnvKey.SOLDR_LINKER: 'default'})\n"
            "    subprocess.run(['x'], env=env)\n"
        )
        self.assertEqual(env_access_ratchet.python_count(good_py), 0)

    def test_red_to_green_unregistered_key_in_docs_env_json(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            env_json = root / "env.json"
            rust_env = root / "env.rs"
            py_env = root / "_env.py"
            env_json.write_text(json.dumps({"keys": [{"name": "KNOWN_KEY"}]}), encoding="utf-8")
            rust_env.write_text('Self::Typo => "UNKNOWN_TYPO_KEY"\n', encoding="utf-8")
            py_env.write_text('class EnvKey(Enum):\n    KNOWN_KEY = "KNOWN_KEY"\n', encoding="utf-8")
            # RED: typo/unregistered key is rejected.
            errors = env_access_ratchet.verify_env_json_contract(env_json, rust_env, py_env)
            self.assertTrue(any("UNKNOWN_TYPO_KEY" in err for err in errors), errors)
            # GREEN: registered key passes.
            rust_env.write_text('Self::KnownKey => "KNOWN_KEY"\n', encoding="utf-8")
            self.assertEqual(env_access_ratchet.verify_env_json_contract(env_json, rust_env, py_env), [])

    def test_repo_contract_and_baseline_are_clean(self) -> None:
        self.assertEqual(env_access_ratchet.verify_env_json_contract(), [])
        self.assertEqual(env_access_ratchet.main([]), 0)


class EnvFlagBoundaryTests(unittest.TestCase):
    def test_red_to_green_hand_rolled_flag_parsers(self) -> None:
        # RED: hand-rolled Rust alternation and Python spelling set / bool string compare.
        self.assertTrue(env_flag_boundary.hand_rolled_rust_flag_sets('match x { "1" | "true" => true, _ => false }'))
        self.assertTrue(env_flag_boundary.hand_rolled_rust_flag_sets('matches!(x, "off" | "0" | "false")'))
        self.assertTrue(env_flag_boundary.python_hand_rolled_flag_sets('ON = {"1", "true"}\n'))
        self.assertTrue(env_flag_boundary.python_hand_rolled_flag_sets('ok = _env.get(EnvKey.CI) == "true"\n'))

        # GREEN: canonical helpers pass with 0 violations.
        self.assertEqual(env_flag_boundary.hand_rolled_rust_flag_sets("crate::env::EnvKey::Ci.flag()"), [])
        self.assertEqual(env_flag_boundary.python_hand_rolled_flag_sets("ok = _env.flag(EnvKey.CI)\n"), [])

    def test_repo_has_zero_env_flag_boundary_violations(self) -> None:
        self.assertEqual(env_flag_boundary.main([]), 0)


if __name__ == "__main__":
    unittest.main()
