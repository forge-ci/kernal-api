"""Regression checks for release lock drift and Cargo diagnostics."""

import subprocess
import unittest
from unittest.mock import patch

import tomllib

from ci import check_compilation_boundary_dependencies as boundary


class CompilationBoundaryTests(unittest.TestCase):
    def test_version_bump_fails_before_cargo_tree(self):
        original = boundary.Path.read_text
        current = tomllib.loads(boundary.Path("Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]

        def bumped(path, *args, **kwargs):
            text = original(path, *args, **kwargs)
            return text.replace(f'version = "{current}"', 'version = "999.0.0"') if str(path) == "Cargo.toml" else text

        with patch.object(boundary.Path, "read_text", bumped), patch.object(boundary, "tree") as tree:
            with self.assertRaisesRegex(SystemExit, "dependent lock sync:"):
                boundary.main()
            tree.assert_not_called()

    def test_tracked_path_locks_match_release(self):
        self.assertEqual(boundary.lock_sync_failures(), [])

    def test_cargo_tree_failure_quotes_stderr_without_traceback(self):
        error = subprocess.CalledProcessError(101, ["soldr", "cargo", "tree"], stderr="lock file needs updating")
        with patch.object(boundary.subprocess, "run", side_effect=error):
            with self.assertRaises(SystemExit) as caught:
                boundary.consumer_features("normal")
        self.assertIn("compilation boundary: soldr cargo tree --locked", str(caught.exception))
        self.assertIn("cargo stderr:\nlock file needs updating", str(caught.exception))

    def test_windows_leaks_and_duplicates_are_detected_on_every_host(self):
        def graph(feature, *, target, normal_only=False):
            if target.endswith("windows-msvc"):
                return {("socket2", "v1"), ("windows-sys", "v1"), ("windows-sys", "v2"), ("adler2", "v2")}
            return set()

        with patch.object(boundary, "packages", side_effect=graph):
            errors = "\n".join(boundary.platform_dependency_failures())
        for expected in ("contains socket2", "multiple windows-sys", "adler2", "omits widestring"):
            self.assertIn(expected, errors)

    def test_protocol_budget_counts_versions_and_checks_both_brokers(self):
        def graph(feature, *, target, normal_only=False, all_features=False):
            self.assertEqual(target, "all")
            if all_features:
                return {("protox", "v1")}
            if feature == "daemon-frame-v1":
                return {("same", f"v{i}") for i in range(5)}
            return {("clap", "v1")} if feature else set()

        with patch.object(boundary, "packages", side_effect=graph):
            errors = "\n".join(boundary.protocol_dependency_failures())
        for expected in ("more than four", "broker-client", "broker-v2", "protox"):
            self.assertIn(expected, errors)

    def test_wasm_fs_decoupling_guard_catches_leaks(self):
        responses = {
            "wasm-sketch-host": {("cap-std", "v4.0.3"), ("dirs", "v6.0.0"), ("tempfile", "v3.27.0")},
            "wasm-sketch-worker": {("cap-std", "v4.0.3"), ("io-lifetimes", "v2.0.4")},
        }

        def graph(feature, *, target=None, normal_only=False, all_features=False):
            self.assertEqual(target, "all")
            return responses.get(feature, set())

        with patch.object(boundary, "packages", side_effect=graph):
            errors = "\n".join(boundary.wasm_fs_decoupling_failures())
        for expected in ("wasm-sketch-host", "cap-std", "dirs", "tempfile", "wasm-sketch-worker", "io-lifetimes"):
            self.assertIn(expected, errors)
