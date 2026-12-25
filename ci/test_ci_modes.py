"""Contract for the cheap routine gate and exact-SHA full validation."""

import re
import unittest
from pathlib import Path

from ci import ci_mode, full_coverage

QUEUE_TIER_IF = "github.event_name != 'pull_request' || contains(github.event.pull_request.labels.*.name, 'ci-test')"
WORKFLOW = Path(__file__).resolve().parents[1] / ".github/workflows/ci.yml"


class ModeTests(unittest.TestCase):
    def test_summary_uses_quick_runner_without_changing_the_verdict(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        summary = re.search(r"(?ms)^  ci-summary:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        self.assertIn("fromJSON(vars.FORGE_QUICK_LABELS)", summary)
        self.assertIn("|| 'ubuntu-24.04'", summary)
        self.assertIn("timeout-minutes: 2", summary)
        self.assertIn("if: ${{ always() }}", summary)
        self.assertIn('python3 "$RUNNER_TEMP/ci_summary.py"', summary)

    def test_summary_fetches_one_script_instead_of_checking_out(self):
        """signal#363: the checkout and its post step took most of the 120 s."""
        text = WORKFLOW.read_text(encoding="utf-8")
        summary = re.search(r"(?ms)^  ci-summary:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        self.assertNotIn("uses:", summary)
        fetch = 'timeout 25 gh api -H "Accept: application/vnd.github.raw+json"'
        self.assertEqual(summary.count(fetch), 1)
        self.assertIn('contents/ci/ci_summary.py?ref=$GITHUB_SHA"', summary)
        self.assertIn("GH_TOKEN: ${{ github.token }}", summary)

    def test_queue_tier_gates_are_jobs_not_skipped_steps(self):
        """Cheap deterministic gates run pre-merge as their own jobs (runs 41989719729,
        41770081641, 42301454109, 42005878882 landed through the queue)."""
        from unittest.mock import call, patch

        from ci import linux_steps, queue_gates

        text = WORKFLOW.read_text(encoding="utf-8")
        linux = re.search(r"(?ms)^  linux:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        for moved in ("dependency-boundary", "external-consumers", "desktop-status --full"):
            self.assertNotIn(f"linux_steps.py {moved}", linux)
        summary = re.search(r"(?ms)^  ci-summary:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        for key, command in (
            ("lockfiles", "lockfiles"),
            ("wasm-guests", "wasm-guests"),
            ("desktop-status", "desktop-status"),
        ):
            job = re.search(rf"(?ms)^  {key}:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
            condition = f"if: {QUEUE_TIER_IF}"
            self.assertIn(condition, job)
            self.assertIn("needs: [verify, pool-", job.split("steps:", 1)[0])
            self.assertIn(f"run: uv run --no-project ci/queue_gates.py {command}", job)
            self.assertNotIn("steps.mode.outputs.mode == 'full'", job.split("Cancel the run")[0])
            self.assertIn(key, summary.split("needs:", 1)[1].split("\n", 1)[0])
        with patch.object(linux_steps.gha, "run") as run:
            self.assertEqual(queue_gates.lockfiles(), 0)
        self.assertEqual(
            run.call_args_list[0], call([*linux_steps.UV, "ci/check_compilation_boundary_dependencies.py"])
        )
        self.assertTrue(any("tests/build-resources-consumer/Cargo.toml" in c.args[0] for c in run.call_args_list))
        with patch.object(linux_steps.gha, "run") as run:
            self.assertEqual(queue_gates.desktop_status(), 0)
        self.assertIn("--all-features", run.call_args_list[1].args[0])
        self.assertEqual(ci_mode.select("merge_group", {}, "c" * 40)[0], "test")

    def test_queue_tier_if_matches_ci_mode(self):
        """The job-level expression selects every non-minimal tier except a `ci-full` PR."""
        sha = "d" * 40

        def expression(event_name, labels):
            # Mirrors QUEUE_TIER_IF term by term.
            return event_name != "pull_request" or "ci-test" in labels

        for event_name in ("merge_group", "push", "workflow_dispatch", "pull_request"):
            for labels in ([], ["ci-test"], ["ci-full"], ["other"]):
                event = {
                    "inputs": {"candidate_sha": sha},
                    "pull_request": {"head": {"sha": sha}, "labels": [{"name": n} for n in labels]},
                }
                mode, _ = ci_mode.select(event_name, event, sha)
                with self.subTest(event=event_name, labels=labels):
                    expected = mode != "minimal" and not (event_name == "pull_request" and mode == "full")
                    self.assertEqual(expression(event_name, labels), expected)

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
        # The expensive tier (hosted macOS, Full coverage) runs only on an
        # exact-SHA dispatch or a `ci-full` PR; a main push and the queue stay
        # on the Linux-only standard lane so merges do not drain the hosted pool.
        self.assertEqual(ci_mode.select("push", {}, sha), ("test", sha))
        self.assertEqual(ci_mode.select("merge_group", {}, sha), ("test", sha))
        self.assertEqual(
            ci_mode.select("workflow_dispatch", {"inputs": {"candidate_sha": sha}}, "b" * 40),
            ("full", sha),
        )

    def test_dispatch_requires_exact_sha(self):
        with self.assertRaisesRegex(ValueError, "40 hexadecimal"):
            ci_mode.select("workflow_dispatch", {"inputs": {"candidate_sha": "main"}}, "a" * 40)

    def test_main_pushes_have_nonreplaceable_groups_and_preserve_writers(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        concurrency = text.split("\nconcurrency:\n", 1)[1].split("\n\n", 1)[0]
        # The run itself is never replaced or cancelled on main, so the cache
        # writers and the janitor always finish their saves (CACHE-016).
        self.assertIn(
            "github.event_name == 'push' && github.ref == 'refs/heads/main' && github.run_id",
            concurrency,
        )
        self.assertIn("cancel-in-progress: ${{ github.ref != 'refs/heads/main' }}", concurrency)
        # `linux` validation on a superseded main push is cancellable; `lint`
        # and `linux-cache-writer` own main's remote saves and never cancel (CACHE-016).
        for job in ("linux",):
            body = re.search(rf"(?ms)^  {job}:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
            with self.subTest(job=job):
                self.assertIn(
                    f"group: ${{{{ github.event_name == 'push' && '{job}-main-push' || format('{job}-{{0}}', github.run_id) }}}}",
                    body,
                )
                self.assertIn("cancel-in-progress: ${{ github.event_name == 'push' }}", body)
        for job in ("lint", "linux-cache-writer", "cache-retention", "cache-janitor"):
            body = re.search(rf"(?ms)^  {job}:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
            with self.subTest(job=job):
                self.assertNotIn("-main-push'", body)

    def test_full_linux_reclaims_unused_sdks_before_restoring_or_compiling(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        linux = re.search(r"(?ms)^  linux:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        reclaim = linux.split("- name: Reclaim runner disk for full Linux builds\n", 1)[1].split("\n      #", 1)[0]
        self.assertIn("if: steps.mode.outputs.mode == 'full'", reclaim)
        self.assertIn("uses: jlumbroso/free-disk-space@54081f138730dfa15788a46383842cd2f914a1be", reclaim)
        hosted = "${{ runner.environment == 'github-hosted' }}"
        for setting in (
            f"android: {hosted}",
            f"dotnet: {hosted}",
            f"haskell: {hosted}",
            f"docker-images: {hosted}",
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
            "types: [opened, reopened, synchronize, ready_for_review, labeled, unlabeled, edited]",
            text,
        )
        self.assertIn("candidate_sha:", text)
        self.assertIn("merge_group:\n    types: [checks_requested]", text)
        # CACHE-016: main's Dylint cache save must not be cancelled by a later push.
        self.assertIn("cancel-in-progress: ${{ github.ref != 'refs/heads/main' }}", text)
        self.assertIn("python 3.12 ci/ci_mode.py", text)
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
        # Unified `lint` runs beside `linux`, so it selects its mode and SHA itself.
        lint_job = re.search(r"(?ms)^  lint:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        self.assertNotIn("needs.linux", lint_job)
        self.assertIn("python 3.12 ci/ci_mode.py", lint_job)
        self.assertIn('ci/verify_source_sha.py "${{ steps.mode.outputs.sha }}"', lint_job)
        self.assertIn("steps.mode.outputs.mode != 'minimal'", text)
        self.assertIn("steps.mode.outputs.mode == 'full'", text)
        self.assertIn("name: Full coverage", text)
        self.assertIn("always() && needs.linux.outputs.mode == 'full'", text)
        self.assertIn("ci/full_coverage.py", text)
        self.assertIn("name: Lint", text)
        self.assertNotIn("name: Dylint (${{ matrix.os }})", text)
        # The Dylint aggregate (#363) is the unified `lint` job itself.
        self.assertNotIn("  dylint-coverage:", text)
        # Only a valid per-job attestation may suppress `lint` on a PR or a
        # queue run; the trust policy forces extended/full labels to execute it
        # remotely. A main push runs it too and saves the Dylint cache.
        self.assertEqual(
            re.findall(r"(?m)^    if: (.*)$", lint_job),
            ["needs.verify.outputs.skip_lint != 'true'"],
        )
        self.assertNotIn("matrix:", lint_job)
        self.assertIn("run: soldr lint rust --host-only --check --locked --all-features", lint_job)
        lanes = (WORKFLOW.parents[2] / "ci/dylint_steps.py").read_text(encoding="utf-8")
        self.assertIn("raise gha.StepError(f\"Dylint lanes failed: {' '.join(failed)}\")", lanes)
        self.assertIn('workspace_log = logs / "workspace-dylint.log"', lanes)
        self.assertEqual(text.count('ci/verify_source_sha.py "${{ needs.linux.outputs.sha }}"'), 3)
        linux = re.search(r"(?ms)^  linux:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        for name in (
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
        needs.update({"linux": {"result": "failure"}, "build": {"result": "skipped"}, "test": {"result": "skipped"}})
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
        lint_job = re.search(r"(?ms)^  lint:\n(.*?)(?=^  [\w-]+:|\Z)", text).group(1)
        self.assertEqual(
            set(re.findall(r"^            target: (\S+)$", build, re.MULTILINE)),
            set(full_coverage.TARGETS),
        )
        self.assertEqual(
            set(re.findall(r"^            target: (\S+)$", test, re.MULTILINE)),
            set(full_coverage.TARGETS),
        )
        self.assertIn("fromJSON(needs.pool-lint.outputs.runs-on)", lint_job)  # RUN-007 leased Dell runner
        self.assertNotIn("matrix:", lint_job)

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
        needs = {name: {"result": "success"} for name in full_coverage.REQUIRED_NEEDS}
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
