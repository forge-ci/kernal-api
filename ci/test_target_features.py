"""The per-target build graph: every feature except the host-only ones."""

import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import tomllib

from ci import target_features

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/ci.yml"


class TargetFeatureTests(unittest.TestCase):
    def test_every_feature_but_default_and_host_only(self):
        features = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["features"]
        expected = sorted(set(features) - {"default"} - target_features.HOST_ONLY)
        self.assertEqual(target_features.target_features(), expected)
        self.assertIn("build-resources", target_features.HOST_ONLY)
        self.assertNotIn("build-resources", target_features.target_features())
        self.assertIn("tauri-webview", target_features.target_features())

    def test_there_are_no_implicit_optional_dependency_features(self):
        """`--all-features` would also enable those; the list must be all of it."""
        manifest = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
        tables = [manifest["dependencies"]] + [
            platform.get("dependencies", {}) for platform in manifest.get("target", {}).values()
        ]
        optional = {
            name for table in tables for name, spec in table.items() if isinstance(spec, dict) and spec.get("optional")
        }
        named = {
            entry[4:] for entries in manifest["features"].values() for entry in entries if entry.startswith("dep:")
        }
        self.assertEqual(optional - named, set())

    def test_script_prints_a_comma_list(self):
        printed = subprocess.run(
            [sys.executable, str(ROOT / "ci/target_features.py")],
            check=True,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
        ).stdout.strip()
        self.assertEqual(printed.split(","), target_features.target_features())

    def test_the_build_matrix_links_the_target_graph_not_all_features(self):
        workflow = WORKFLOW.read_text(encoding="utf-8")
        start = workflow.index("    name: Build (${{ matrix.target }})")
        build = workflow[start : workflow.index("\n  test:\n", start)]
        self.assertIn("ci/target_features.py", build)
        self.assertNotIn("--all-features", build)
        # The smoke binary inline; the archive's two builds in ci/build_steps.py.
        self.assertEqual(len(re.findall(r'--features "\$\{KERNAL_TARGET_FEATURES\}"', build)), 1)
        steps = (ROOT / "ci/build_steps.py").read_text(encoding="utf-8")
        self.assertEqual(len(re.findall(r'"--features",\s*features\(\)', steps)), 2)
        self.assertNotIn("--all-features", steps)
        self.assertIn("ci/build_steps.py archive", build)
        # build-resources keeps real coverage where it runs: a build script.
        self.assertIn('python -m ci.compile_lane "${{ matrix.target }}"', workflow)
        compile_lane = (ROOT / "ci/compile_lane.py").read_text(encoding="utf-8")
        self.assertIn("build_steps.embed_resources(target)", compile_lane)
        self.assertRegex(steps, r'"--manifest-path",\s*"tests/build-resources-consumer/Cargo.toml"')


class CrossLaneEnvTests(unittest.TestCase):
    def test_cross_commands_run_with_the_soldr_target_env(self):
        from unittest import mock

        from ci import compile_lane

        calls = []
        target_env = {"CC_x86_64_apple_darwin": "clang --target=x86_64-apple-darwin"}
        with (
            mock.patch.object(
                compile_lane, "run", lambda arguments, cwd=None, env=None: calls.append((arguments, env))
            ),
            mock.patch.object(compile_lane, "target_env", lambda target: target_env),
            mock.patch.object(compile_lane, "target_features", lambda: "fs"),
        ):
            compile_lane.cross("x86_64-apple-darwin")
        self.assertEqual(calls[0], (["soldr", "prepare", "--target", "x86_64-apple-darwin"], None))
        self.assertGreater(len(calls), 4)
        for arguments, env in calls[1:]:
            if arguments[:3] == ["soldr", "cargo", "dylint"]:
                # Only the Dylint pass names the lint libraries' nightly.
                self.assertEqual(env, compile_lane.cross_dylint_env(target_env))
            else:
                self.assertIs(env, target_env, arguments)
                self.assertNotIn("SOLDR_DYLINT_TOOLCHAIN", env, arguments)

    def test_global_encoded_rustflags_are_dropped_but_target_scoped_kept(self):
        from ci import gha

        env = {
            "CARGO_ENCODED_RUSTFLAGS": "-C\x1flinker-flavor=lld-link",
            "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS": "-C linker-flavor=lld-link",
        }
        self.assertEqual(
            gha.drop_global_target_rustflags(env),
            {"CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS": "-C linker-flavor=lld-link"},
        )

    def test_target_env_lets_rust_toolchain_files_choose(self):
        from unittest import mock

        from ci import compile_lane

        completed = mock.Mock(stdout='{"env": {"CC_x86_64_apple_darwin": "clang"}}')
        with (
            mock.patch.dict(os.environ, {"RUSTUP_TOOLCHAIN": "1.98.1"}),
            mock.patch.object(compile_lane.subprocess, "run", return_value=completed),
        ):
            env = compile_lane.target_env("x86_64-apple-darwin")
        self.assertNotIn("RUSTUP_TOOLCHAIN", env)
        self.assertEqual(env["CC_x86_64_apple_darwin"], "clang")

    def test_cross_dylint_env_names_the_nightly_and_drops_the_lower(self):
        from ci import compile_lane, gha

        env = compile_lane.cross_dylint_env(
            {"CC_x86_64_apple_darwin": "clang", "SOLDR_TOOLCHAIN_LOWER": "/opt/forge-cache/soldr-lower"}
        )
        self.assertEqual(
            env,
            {
                "CC_x86_64_apple_darwin": "clang",
                "SOLDR_DYLINT_TOOLCHAIN": compile_lane.dylint_channel(),
                "RUSTUP_HOME": str(gha.runner_temp() / "dylint-rustup"),
            },
        )

    def test_cross_dylint_drops_only_the_lower_clang_headers(self):
        from ci import compile_lane

        lower = "/opt/forge-cache/soldr-lower"
        resource = f"{lower}/bin/llvm/lib/clang/21"
        kept = "/imsvc/sdk/crt/include -vfsoverlay /sdk/overlay.yaml -DUSER=1"
        flags = f"/clang:-resource-dir={resource} /imsvc{resource}/include {kept}"
        for target in ("aarch64_pc_windows_msvc", "x86_64_pc_windows_msvc"):
            key = f"CFLAGS_{target}"
            cxx_key = f"CXXFLAGS_{target}"
            cc = f"CC_{target}"
            cxx = f"CXX_{target}"
            env = {
                "SOLDR_TOOLCHAIN_LOWER": lower,
                key: flags,
                cc: f"/soldr/bin/cc-driver/v2/{target}/clang-cl",
                cxx_key: flags,
                cxx: "custom-compiler",
            }
            result = compile_lane.cross_dylint_env(env)
            self.assertEqual(result[key], kept)
            self.assertEqual(result[cxx_key], kept)
            self.assertNotIn(cc, result)
            self.assertEqual(result[cxx], "custom-compiler")
            self.assertEqual(env[key], flags)
            self.assertEqual(compile_lane.cross_dylint_env({key: flags})[key], flags)

    def test_dylint_channel_is_the_lint_libraries_declared_nightly(self):
        from ci import compile_lane

        declared = {
            tomllib.loads(path.read_text(encoding="utf-8"))["toolchain"]["channel"]
            for path in ROOT.glob("dylints/*/rust-toolchain.toml")
        }
        self.assertEqual({compile_lane.dylint_channel()}, declared)
        self.assertTrue(compile_lane.dylint_channel().startswith("nightly-"))

    def test_dylint_channel_rejects_disagreeing_libraries(self):
        from ci import compile_lane, gha

        with tempfile.TemporaryDirectory() as tmp:
            for name, channel in (("a", "nightly-2026-08-15"), ("b", "nightly-2026-05-28")):
                lib = Path(tmp, "dylints", name)
                lib.mkdir(parents=True)
                (lib / "rust-toolchain.toml").write_text(f'[toolchain]\nchannel = "{channel}"\n', encoding="utf-8")
            with self.assertRaises(gha.StepError):
                compile_lane.dylint_channel(Path(tmp))


if __name__ == "__main__":
    unittest.main()
