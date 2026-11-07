"""Contract for the cheap routine gate and exact-SHA full validation."""

import io
import json
import re
import unittest
from pathlib import Path
from unittest.mock import patch

from ci import ci_mode, full_coverage

WORKFLOW = Path(__file__).resolve().parents[1] / ".github/workflows/ci.yml"


class ModeTests(unittest.TestCase):
    def test_dependency_boundary_runs_before_merge_without_expensive_checks(self):
        from ci import linux_steps

        text = WORKFLOW.read_text(encoding="utf-8")
        linux = re.search(r"(?ms)^  linux:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        self.assertIn(
            "if: github.event_name == 'merge_group' || needs.verify.outputs.skip_linux != 'true'",
            linux,
        )
        step = text.split("- name: Check the compilation boundary\n", 1)[1].split("\n      - ", 1)[0]
        self.assertIn("if: steps.mode.outputs.mode != 'minimal'", step)
        self.assertIn("run: uv run --no-project ci/linux_steps.py dependency-boundary", step)
        release = text.split("- name: Check the release tooling\n", 1)[1].split("\n      - ", 1)[0]
        self.assertIn("if: steps.mode.outputs.mode == 'full'", release)
        with patch.object(linux_steps.gha, "run") as run:
            self.assertEqual(linux_steps.COMMANDS["dependency-boundary"](), 0)
        run.assert_called_once_with([*linux_steps.UV, "ci/check_compilation_boundary_dependencies.py"])

    def test_event_selection(self):
        sha = "a" * 40
        pr = {"pull_request": {"head": {"sha": sha}, "labels": []}}
        self.assertEqual(ci_mode.select("pull_request", pr, "b" * 40), ("minimal", sha))
        pr["pull_request"]["labels"] = [{"name": "ci-test"}]
        self.assertEqual(ci_mode.select("pull_request", pr, "b" * 40), ("test", sha))
        pr["pull_request"]["labels"].append({"name": "ci-full"})
        self.assertEqual(ci_mode.select("pull_request", pr, "b" * 40), ("full", sha))
        pr["pull_request"]["labels"] = []
        self.assertEqual(ci_mode.select("pull_request", pr, "b" * 40), ("minimal", sha))
        # The expensive tier runs post-merge, on dispatch and on `ci-full`; the
        # queue stays on the Linux-only standard lane (no hosted macOS).
        self.assertEqual(ci_mode.select("push", {}, sha), ("full", sha))
        self.assertEqual(ci_mode.select("merge_group", {}, sha), ("test", sha))
        self.assertEqual(
            ci_mode.select("workflow_dispatch", {"inputs": {"candidate_sha": sha}}, "b" * 40),
            ("full", sha),
        )

    def test_current_labels_override_the_original_payload(self):
        sha = "a" * 40
        pr = {
            "head": {"sha": sha},
            "base": {"repo": {"full_name": "forge-ci/kernal-api"}},
            "labels": [],
        }
        event = {"number": 12, "pull_request": pr}
        for label, mode in [("ci-test", "test"), ("ci-full", "full")]:
            current = {**pr, "number": 12, "state": "open", "labels": [{"name": label}]}
            with patch.object(
                ci_mode.urllib.request, "urlopen", return_value=io.StringIO(json.dumps(current))
            ) as fetch:
                refreshed = ci_mode.current_pr_event(event, "forge-ci/kernal-api", "token")
            self.assertEqual(ci_mode.select("pull_request", refreshed, sha), (mode, sha))
            self.assertEqual(event["pull_request"]["labels"], [])
            self.assertEqual(fetch.call_args.kwargs["timeout"], 20)
            self.assertEqual(
                fetch.call_args.args[0].full_url,
                "https://api.github.com/repos/forge-ci/kernal-api/pulls/12",
            )

    def test_current_labels_fail_closed_on_api_failure_or_wrong_identity(self):
        sha = "a" * 40
        pr = {
            "head": {"sha": sha},
            "base": {"repo": {"full_name": "forge-ci/kernal-api"}},
            "labels": [],
        }
        event = {"number": 12, "pull_request": pr}
        current = {**pr, "number": 12, "state": "open"}
        mutations = [
            {"number": 13},
            {"state": "closed"},
            {"head": {"sha": "b" * 40}},
            {"base": {"repo": {"full_name": "other/repo"}}},
            {"labels": [None]},
        ]
        for mutation in mutations:
            with patch.object(
                ci_mode.urllib.request,
                "urlopen",
                return_value=io.StringIO(json.dumps({**current, **mutation})),
            ):
                with self.assertRaisesRegex(ValueError, "identity or labels"):
                    ci_mode.current_pr_event(event, "forge-ci/kernal-api", "token")
        with patch.object(ci_mode.urllib.request, "urlopen", side_effect=OSError("offline")):
            with self.assertRaisesRegex(ValueError, "cannot read current PR labels"):
                ci_mode.current_pr_event(event, "forge-ci/kernal-api", "token")

    def test_bosn_fixture_is_explicit_local_and_checkout_bound(self):
        sha = "a" * 40
        event = {"pull_request": {"head": {"sha": sha}, "labels": []}}
        local = {
            "CI_MODE_EVENT_SOURCE": "bosn",
            "ACT": "true",
            "RUNNER_ENVIRONMENT": "github-hosted",
            "GITHUB_EVENT_PATH": "/var/run/act/workflow/event.json",
        }
        with (
            patch.dict(ci_mode.os.environ, local, clear=True),
            patch.object(ci_mode.subprocess, "check_output", return_value=sha + "\n"),
        ):
            self.assertEqual(ci_mode.pr_event_for_run(event), event)
        for invalid in [
            {"ACT": "false"},
            {"GITHUB_EVENT_PATH": "/tmp/event.json"},
            {"GITHUB_EVENT_PATH": "/var/run/act/../../../tmp/event.json"},
        ]:
            with patch.dict(ci_mode.os.environ, {**local, **invalid}, clear=True):
                with self.assertRaisesRegex(ValueError, "local act"):
                    ci_mode.pr_event_for_run(event)
        with (
            patch.dict(ci_mode.os.environ, local, clear=True),
            patch.object(ci_mode.subprocess, "check_output", return_value="b" * 40),
        ):
            with self.assertRaisesRegex(ValueError, "checked-out candidate"):
                ci_mode.pr_event_for_run(event)

    def test_hosted_api_failure_never_falls_back_to_event(self):
        with (
            patch.dict(ci_mode.os.environ, {"RUNNER_ENVIRONMENT": "github-hosted"}, clear=True),
            patch.object(ci_mode, "current_pr_event", side_effect=ValueError("API unavailable")),
        ):
            with self.assertRaisesRegex(ValueError, "API unavailable"):
                ci_mode.pr_event_for_run({})

    def test_expanded_live_scope_cannot_skip_minimal_attestations(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        for output in ("skip_linux", "skip_dylints"):
            self.assertIn(f"{output}: ${{{{ steps.mode.outputs.mode == 'minimal' &&", text)
        self.assertIn("name: Select current PR scope", text)

    def test_pr_selectors_use_trusted_base_even_when_candidate_helper_is_old(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        for job in ("verify", "linux", "dylints"):
            block = re.search(rf"(?ms)^  {job}:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
            self.assertIn("Checkout trusted CI selector", block)
            self.assertIn("ref: ${{ github.event.pull_request.base.sha || github.sha }}", block)
            self.assertIn("sparse-checkout: ci/ci_mode.py", block)
            self.assertIn("--python 3.12 .ci-selector/ci/ci_mode.py", block)
            self.assertIn("github.event.pull_request.head.sha", block)

    def test_dispatch_requires_exact_sha(self):
        with self.assertRaisesRegex(ValueError, "40 hexadecimal"):
            ci_mode.select("workflow_dispatch", {"inputs": {"candidate_sha": "main"}}, "a" * 40)

    def test_main_pushes_have_nonreplaceable_groups_and_preserve_writers(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        concurrency = text.split("\nconcurrency:\n", 1)[1].split("\n\n", 1)[0]
        self.assertIn(
            "github.event_name == 'push' && github.ref == 'refs/heads/main' && github.run_id",
            concurrency,
        )
        self.assertIn("cancel-in-progress: ${{ github.ref != 'refs/heads/main' }}", concurrency)

    def test_full_linux_reclaims_unused_sdks_before_restoring_or_compiling(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        linux = re.search(r"(?ms)^  linux:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        reclaim = linux.split("- name: Reclaim runner disk for full Linux builds\n", 1)[1].split("\n      #", 1)[0]
        self.assertIn("if: steps.mode.outputs.mode == 'full'", reclaim)
        self.assertIn("uses: jlumbroso/free-disk-space@54081f138730dfa15788a46383842cd2f914a1be", reclaim)
        for setting in (
            "android: true",
            "dotnet: true",
            "haskell: true",
            "docker-images: true",
            "large-packages: false",
            "tool-cache: false",
            "swap-storage: false",
        ):
            self.assertIn(setting, reclaim)
        self.assertLess(linux.index("Reclaim runner disk"), linux.index("- name: Set up soldr"))
        self.assertNotIn("SOLDR_TARGET_BLOCK_FREE_GB", linux)
        self.assertNotIn("SOLDR_TARGET_AUTO_PRUNE_ENABLED", linux)

    def test_workflow_wires_modes_and_exact_checkout(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        self.assertIn(
            "github.event_name == 'workflow_dispatch' && inputs.candidate_sha || github.ref",
            text,
        )
        self.assertIn(
            "types: [opened, reopened, synchronize, ready_for_review, edited]",
            text,
        )
        self.assertIn("candidate_sha:", text)
        self.assertIn("merge_group:\n    types: [checks_requested]", text)
        # CACHE-016: main's Dylint cache save must not be cancelled by a later push.
        self.assertIn("cancel-in-progress: ${{ github.ref != 'refs/heads/main' }}", text)
        self.assertIn("python 3.12 .ci-selector/ci/ci_mode.py", text)
        self.assertIn("mode: ${{ steps.mode.outputs.mode }}", text)
        self.assertIn(
            "ref: ${{ github.event_name == 'workflow_dispatch' && inputs.candidate_sha || github.event_name == 'pull_request' && github.event.pull_request.head.sha || github.sha }}",
            text,
        )
        self.assertIn('ci/verify_source_sha.py "${{ steps.mode.outputs.sha }}"', text)
        for job in ("build", "test"):
            body = re.search(rf"(?ms)^  {job}:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
            self.assertIn("needs.linux.outputs.mode == 'full'", body)
            self.assertIn("ref: ${{ needs.linux.outputs.sha }}", body)
        # Dylint runs beside `linux`, so it selects its mode and SHA itself.
        dylints = re.search(r"(?ms)^  dylints:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        self.assertNotIn("needs.linux", dylints)
        self.assertIn("python 3.12 .ci-selector/ci/ci_mode.py", dylints)
        self.assertIn('ci/verify_source_sha.py "${{ steps.mode.outputs.sha }}"', dylints)
        self.assertIn("steps.mode.outputs.mode != 'minimal'", text)
        self.assertIn("steps.mode.outputs.mode == 'full'", text)
        self.assertIn("name: Full coverage", text)
        self.assertIn("always() && needs.linux.outputs.mode == 'full'", text)
        self.assertIn("ci/full_coverage.py", text)
        self.assertIn("name: Dylint workspace", text)
        self.assertNotIn("name: Dylint (${{ matrix.os }})", text)
        # The Dylint aggregate (#363) is the lint step itself, not a `needs:`
        # sentinel job that waits for a runner after Dylint finishes.
        self.assertNotIn("  dylint-coverage:", text)
        dylints = re.search(r"(?ms)^  dylints:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        # Only a valid per-job attestation may suppress this job on a PR or a
        # queue run; the trust policy forces extended/full labels to execute it
        # remotely. A main push runs it too (restore-only beside
        # `dylint-cache-writer`), so post-merge main is Dylint-checked.
        self.assertEqual(
            re.findall(r"(?m)^    if: (.*)$", dylints),
            ["needs.verify.outputs.skip_dylints != 'true'"],
        )
        self.assertNotIn("matrix:", dylints)
        self.assertIn("run: python3 ci/dylint_steps.py lanes", dylints)
        lanes = (WORKFLOW.parents[2] / "ci/dylint_steps.py").read_text(encoding="utf-8")
        self.assertIn("raise gha.StepError(f\"Dylint lanes failed: {' '.join(failed)}\")", lanes)
        self.assertIn('workspace_log = logs / "workspace-dylint.log"', lanes)
        self.assertEqual(text.count('ci/verify_source_sha.py "${{ needs.linux.outputs.sha }}"'), 2)
        linux = re.search(r"(?ms)^  linux:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        for name in (
            "Check every feature in isolation",
            "Run real semantic webview lifecycle and capture proofs",
            "Build the target-independent Wasm guests once",
            "Run the x86_64 Linux compiler-policy proofs",
            "Run the x86_64 Linux screenshot and containment proofs",
            "Run the full test suite",
        ):
            with self.subTest(step=name):
                step = linux.split(f"- name: {name}\n", 1)[1].split("\n      - ", 1)[0]
                self.assertIn("if: steps.mode.outputs.mode == 'full'", step)
        extra = linux.split("- name: Test JSON with unified arbitrary-precision backend feature\n", 1)[1]
        self.assertIn("if: steps.mode.outputs.mode != 'minimal'", extra.split("\n      - ", 1)[0])


class FullCoverageTests(unittest.TestCase):
    def test_failed_linux_names_skipped_and_missing_matrix_legs(self):
        sha = "a" * 40
        needs = {name: {"result": "success"} for name in full_coverage.REQUIRED_NEEDS}
        needs.update(
            {
                "linux": {"result": "failure"},
                "build": {"result": "skipped"},
                "test": {"result": "skipped"},
            }
        )
        errors = full_coverage.failures(sha, sha, needs, [{"name": "linux", "conclusion": "failure"}])
        for expected in ("linux: failure", "build: skipped", "test: skipped"):
            self.assertIn(expected, errors)
        for name in full_coverage.REQUIRED_JOBS:
            if name.startswith(("Build (", "Test (")):
                self.assertIn(f"{name}: missing", errors)

    def test_skipped_macos_execution_fails_closed(self):
        sha = "a" * 40
        jobs = [{"name": name, "conclusion": "success", "steps": []} for name in full_coverage.REQUIRED_JOBS]
        needs = {name: {"result": "success"} for name in full_coverage.REQUIRED_NEEDS}
        self.assertTrue(
            any("Run this host's prebuilt tests" in error for error in full_coverage.failures(sha, sha, needs, jobs))
        )
        for job in jobs:
            if job["name"].startswith("Test ("):
                job["steps"] = [{"name": name, "conclusion": "success"} for name in full_coverage.REQUIRED_TEST_STEPS]
        self.assertEqual(full_coverage.failures(sha, sha, needs, jobs), [])

    def test_required_legs_match_workflow_matrices(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        build = re.search(r"(?ms)^  build:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        test = re.search(r"(?ms)^  test:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        dylints = re.search(r"(?ms)^  dylints:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        self.assertEqual(
            set(re.findall(r"^            target: (\S+)$", build, re.MULTILINE)),
            set(full_coverage.TARGETS),
        )
        self.assertEqual(
            set(re.findall(r"^            target: (\S+)$", test, re.MULTILINE)),
            set(full_coverage.TARGETS),
        )
        self.assertIn("runs-on: ubuntu-24.04", dylints)
        self.assertNotIn("matrix:", dylints)

    def test_all_required_legs_and_sha(self):
        sha = "a" * 40
        jobs = [
            {
                "name": name,
                "conclusion": "success",
                "steps": (
                    [{"name": step, "conclusion": "success"} for step in full_coverage.REQUIRED_TEST_STEPS]
                    if name.startswith("Test (")
                    else []
                ),
            }
            for name in full_coverage.REQUIRED_JOBS
        ]
        needs = {name: {"result": "success"} for name in ("linux", "build", "test", "dylints")}
        self.assertEqual(full_coverage.failures(sha, sha, needs, jobs), [])
        self.assertIn("source SHA", full_coverage.failures(sha, "b" * 40, needs, jobs)[0])
        jobs.pop()
        self.assertTrue(any("missing" in error for error in full_coverage.failures(sha, sha, needs, jobs)))
        jobs[0]["conclusion"] = "skipped"
        self.assertTrue(any("skipped" in error for error in full_coverage.failures(sha, sha, needs, jobs)))
        needs["test"]["result"] = "failure"
        self.assertIn("test: failure", full_coverage.failures(sha, sha, needs, jobs))


if __name__ == "__main__":
    unittest.main()
