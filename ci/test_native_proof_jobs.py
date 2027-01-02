"""Keep CI to a few jobs that compile on Linux and run on all six hosts.

The workflow has four work jobs: `linux` (the gate), `build` and `test` (one
runner per other target each), and `dylints`, whose lint step is the Dylint
aggregate; full mode adds a full-matrix coverage sentinel. Main pushes add one non-compiling cache-retention
job after all cache producers finish. These guards pin the properties that
shape was chosen for, one test per property, so a later edit that quietly
undoes one fails here instead of on a runner bill.
"""

import re
import shlex
import shutil
import subprocess
import unittest
from pathlib import Path

import tomllib

from ci import native_proof, runner_setup

WORKFLOW = Path(__file__).resolve().parents[1] / ".github/workflows/ci.yml"
HOSTS = {
    ("ubuntu-24.04", "x86_64-unknown-linux-gnu"),
    ("ubuntu-24.04-arm", "aarch64-unknown-linux-gnu"),
    ("macos-15-intel", "x86_64-apple-darwin"),
    ("macos-15", "aarch64-apple-darwin"),
    ("windows-2025", "x86_64-pc-windows-msvc"),
    ("windows-11-arm", "aarch64-pc-windows-msvc"),
}
TARGETS = {target for _, target in HOSTS}
# x86_64 Linux is the gate: its builder is its host, so it builds and runs in
# `linux` rather than in the per-target matrices.
GATE_TARGET = "x86_64-unknown-linux-gnu"
EXPECTED_JOBS = {
    "verify",
    # Forge pool selector (pool-select on forge-quick): picks linux's runner.
    "pool",
    "priority-pool",
    # RUN-007: one job reserves a Signal lease for each heavy job (one quick runner, not eight).
    "pool-jobs",
    # GEN-004 / GATE-020: Ruff + pyrighter over the Python sources; compiles nothing.
    "fast",
    "linux",
    "build",
    "test",
    "lint",
    "dylint_library_tests",
    "host_checks",
    "cross_checks",
    # Queue-tier gates (ci/queue_gates.py): cheap deterministic checks the
    # merge queue must see as real jobs, not skipped full-only steps.
    "lockfiles",
    "wasm-guests",
    "desktop-status",
    # GEN-022 step 5 (forge-ci/ci.yml#432): push-only, build-only cache writer.
    "linux-cache-writer",
    "full-coverage",
    "cache-retention",
    # GEN-022: must follow every other job, failed ones included -- no step can.
    "cache-janitor",
    # The single required context: fails on any unsuccessful job of the attempt.
    "ci-summary",
}
# `cargo-nextest` is the replay driver, not a compiler: it runs binaries out of
# a prebuilt archive. `.cargo/bin` is a path. Everything else named here would
# compile on the host running it.
COMPILES = re.compile(
    r"\bsoldr\b|(?<!\.)\bcargo\b(?!-nextest)|\brustup\b|\brustc\b"
    r"|build-guest|build-threaded-smoke"
)


class NativeProofJobsTests(unittest.TestCase):
    def text(self):
        return WORKFLOW.read_text(encoding="utf-8")

    def script(self, name):
        """A workflow-step script's source (GEN-005 moved step bodies to ci/*.py)."""
        return (WORKFLOW.parents[2] / "ci" / name).read_text(encoding="utf-8")

    def job(self, name):
        match = re.search(
            rf"^  {re.escape(name)}:\n(.*?)(?=^  [\w-]+:|\Z)",
            self.text(),
            re.MULTILINE | re.DOTALL,
        )
        self.assertIsNotNone(match, f"missing job {name}")
        assert match is not None
        return match.group(1)

    def step(self, job, name):
        """The body of one named step, up to the next step."""
        body = self.job(job).split(f"- name: {name}\n", 1)
        self.assertEqual(len(body), 2, f"{job} has no step {name!r}")
        return re.split(r"\n      - ", body[1], 1)[0]

    # -- the shape -----------------------------------------------------------

    def test_the_pipeline_is_four_work_jobs_and_coverage(self):
        """Checks are steps on a shared runner, not a runner each.

        This workflow was 20 job definitions and 52 runners per push. A new
        check belongs as a step of the job whose runner it needs; a new job
        needs a reason a step cannot satisfy.
        """
        jobs = set(re.findall(r"(?m)^  ([\w-]+):\n", self.text().split("\njobs:\n", 1)[1]))
        self.assertEqual(jobs, EXPECTED_JOBS)
        verifier = self.job("verify")
        self.assertIn("local-gate verify", verifier)
        self.assertNotRegex(verifier.split("steps:", 1)[0], r"(?m)^    if:")
        self.assertNotRegex(verifier, COMPILES)

    def test_cache_retention_is_an_after_producer_maintenance_job(self):
        """Cache deletion must wait for all producer post-steps and run only on main."""
        job = self.job("cache-retention")
        self.assertIn(
            "needs: [verify, linux, build, test, lint, full-coverage, linux-cache-writer, priority-pool]", job
        )
        # The writers own main's saves now; retention waits for both of them.
        self.assertIn("needs['linux-cache-writer'].result == 'success'", job)
        self.assertIn("needs.lint.result == 'success'", job)
        self.assertIn("needs['linux-cache-writer'].outputs.soldr_version", job)
        self.assertIn("fromJSON(needs.verify.outputs.plan || '{}').run_cache_retention", job)
        self.assertIn("actions: write", job)

    def test_cache_writers_are_push_only_and_build_only(self):
        """GEN-022 step 5: main's remote linux save comes from a writer that gates nothing."""
        head = self.job("linux-cache-writer").split("steps:", 1)[0]
        self.assertIn("needs: [verify, pool-jobs]", head)
        self.assertIn("if: ${{ fromJSON(needs.verify.outputs.plan || '{}').run_linux_cache_writer }}", head)
        self.assertRegex(head, r"(?m)^    timeout-minutes: \d+$")
        self.assertNotIn("actions: write", self.job("linux-cache-writer"))
        writer = self.job("linux-cache-writer")
        self.assertIn("soldr cargo test --locked --lib --no-run", writer)
        self.assertNotRegex(writer, r"cargo test (?!--locked --lib --no-run)")

    def test_main_push_runs_the_full_tier(self):
        """A main push runs `linux`, unified `lint`, and Python lint; none is push-gated."""
        self.assertIn("if: ${{ !cancelled() && needs.verify.result == 'success' }}\n", self.job("linux"))
        for job in ("fast", "lint"):
            self.assertIn(f"if: ${{{{ fromJSON(needs.verify.outputs.plan || '{{}}').run_{job} }}}}", self.job(job))
        self.assertIn(
            "if: ${{ fromJSON(needs.verify.outputs.plan || '{}').run_lint && fromJSON(needs.verify.outputs.plan || '{}').lease_lint }}",
            self.job("pool-jobs"),
        )
        self.assertNotIn("skip_lint", self.job("dylint_library_tests"))
        self.assertIn("needs: [linux, build, test, lint", self.job("full-coverage"))
        # No GEN-021 reuse decision is left to consume.
        self.assertNotIn("reuse-check", self.text())
        self.assertNotIn("needs.verify.outputs.reuse", self.text())

    def test_cache_janitor_ends_every_queue_run_and_main_push(self):
        """GEN-022: the janitor follows every job, even failed ones, one sweep at a time."""
        job = self.job("cache-janitor")
        others = EXPECTED_JOBS - {"cache-janitor"}
        needs_match = re.search(r"needs: \[(.*)\]", job)
        assert needs_match is not None
        needs = set(needs_match.group(1).split(", "))
        self.assertEqual(needs, others)
        self.assertIn(
            "if: ${{ always() && needs.verify.result == 'success' && fromJSON(needs.verify.outputs.plan).run_cache_janitor }}",
            job,
        )
        self.assertIn("group: cache-janitor\n      cancel-in-progress: false", job)
        self.assertIn("ci_lint cache janitor", job)

    def test_one_selector_job_reserves_one_lease_per_heavy_job(self):
        """Eight selectors each held a forge-quick runner; one job holds one and leases eight times."""
        job = self.job("pool-jobs")
        leased = re.findall(r"(?m)^          lease-job: (\S+)$", job)
        self.assertEqual(
            leased,
            [
                "linux",
                "host-checks",
                "lockfiles",
                "wasm-guests",
                "desktop-status",
                "lint",
                "dylint-library-tests",
                "linux-cache-writer",
            ],
        )
        for name in leased:
            self.assertIn(f"{name}: ${{{{ steps.{name}.outputs.runs-on || '\"ubuntu-24.04\"' }}}}", job)
        self.assertEqual(self.text().count("source: lease"), len(leased))

    def test_only_python_310_is_tested(self):
        """The package is tested on its supported floor alone."""
        self.assertNotIn("3.13", self.text())
        self.assertIn("ci/linux_steps.py python-package", self.job("linux"))
        self.assertIn('"--python", "3.10"', self.script("linux_steps.py"))
        self.assertNotIn("3.13", self.script("linux_steps.py"))

    def test_linux_runs_its_own_checks_before_the_suite(self):
        """One Linux runner: the Linux-only checks first, then the suite.

        `linux` and `linux-checks` were two runners doing Linux work side by
        side; they are one job, and it stays the gate every other job waits on.
        Its lint steps live in `dylints`: the local gate replays `linux` in
        bosn, and lint never runs under bosn (soldr lint only).
        """
        linux = self.job("linux")
        first_check = linux.index("- name: Check the CI guards and the guest build scripts")
        last_check = linux.index("- name: Run the x86_64 Linux screenshot and containment proofs")
        suite = linux.index("- name: Run the full test suite")
        self.assertLess(first_check, last_check)
        self.assertLess(last_check, suite)
        self.assertNotIn("- name: Lint every target", linux)
        lint = self.job("lint")
        self.assertIn("soldr lint rust --host-only --check --locked --all-features", lint)

    def test_every_other_platform_waits_for_linux(self):
        """A red Linux run must not cost an Apple or Windows runner."""
        self.assertIn("needs: [verify, pool, pool-jobs]", self.job("linux").split("steps:", 1)[0])
        self.assertIn("needs: [verify, priority-pool]", self.job("pool"))
        self.assertIn("needs: [verify, linux, priority-pool]", self.job("build"))
        # Unified lint starts beside Linux after the non-compiling verifier.
        self.assertIn("needs: [verify, pool-jobs]", self.job("lint").split("steps:", 1)[0])
        self.assertIn("needs: [verify, linux, build]", self.job("test"))

    def test_routine_failure_cancels_but_full_mode_reports_every_leg(self):
        """Full validation completes all legs so its coverage job can report them."""
        for name in ("linux", "build", "test", "lint"):
            with self.subTest(job=name):
                job = self.job(name)
                steps = re.split(r"\n      - ", job.split("steps:", 1)[1])
                last = steps[-1]
                self.assertIn("name: Cancel the run (this job failed)", last)
                self.assertIn(
                    "if: ${{ failure() && fromJSON(needs.verify.outputs.plan || '{}').cancel_on_failure }}", last
                )
                self.assertIn("gh run cancel ${{ github.run_id }}", last)
                self.assertIn("GH_REPO: ${{ github.repository }}", last)
        self.assertIn("actions: write", self.text().split("\njobs:\n", 1)[0])
        for matrix in ("build", "test"):
            with self.subTest(job=matrix):
                self.assertIn("fail-fast: false", self.job(matrix))

    def test_no_job_caps_compile_concurrency(self):
        """soldr's admission gate owns concurrency, not a job-wide cap.

        setup-soldr's `ci-tests` profile used to export `SOLDR_JOBS=1` (and
        `CARGO_BUILD_JOBS=1`) for the rest of the job, so every compile step
        ran one compiler child at a time; `CARGO_BUILD_JOBS: 4` here lifted
        Cargo's queue but left `SOLDR_JOBS` at 1. setup-soldr v0.9.75 (#505)
        removed the default: zccache's exclusive admission already compiles
        the amalgamation-sized units alone. Unset, soldr picks a
        topology-aware width.
        """
        # Workflows and the setup-soldr wrapper they all call.
        for workflow in [
            *WORKFLOW.parent.glob("*.yml"),
            *WORKFLOW.parents[1].glob("actions/*/action.yml"),
        ]:
            text = workflow.read_text(encoding="utf-8")
            with self.subTest(workflow=workflow.name):
                self.assertNotIn("CARGO_BUILD_JOBS", text)
                self.assertNotIn("SOLDR_JOBS", text)
                for pin in re.findall(r"(?:forge-ci|zackees)/setup-soldr@(\w+)", text):
                    self.assertNotEqual(pin, "bb28e96d2dc32c058242f56722297caf1efcbd90")
        # The managed Bosn stack follows the same rule (#29): its old
        # CARGO_BUILD_JOBS=1 stopgap predates soldr's in-daemon admission.
        bosn = (WORKFLOW.parents[2] / "bosn.toml").read_text(encoding="utf-8")
        self.assertNotRegex(bosn, r"(?m)^\s*(CARGO_BUILD_JOBS|SOLDR_JOBS)\s*=")

    @unittest.skipUnless(shutil.which("env"), "Linux workflow requires env")
    def test_full_linux_nextest_inherited_environment_815(self) -> None:
        """#815: setup-soldr's ci-tests profile can export a single Nextest thread."""
        step = self.step("linux", "Run the full test suite")
        command = shlex.split(step.split("run:", 1)[1])
        index = command.index("soldr")
        self.assertEqual(command[index : index + 4], ["soldr", "cargo", "nextest", "run"])
        # Run the workflow prefix with a probe in place of the build. Keep
        # the synthetic environment isolated from the caller's credentials.
        probe = subprocess.run(
            # soldr-lint-ci: allow managed-build-defaults -- fake inherited environment, runs no tests
            ["env", "-i", "NEXTEST_TEST_THREADS=1", "RUST_BACKTRACE=1", *command[:index], "env"],
            check=True,
            capture_output=True,
            encoding="utf-8",
        )
        self.assertEqual(probe.stdout.splitlines(), ["RUST_BACKTRACE=1"])

    def test_soldr_defaults_815(self) -> None:
        """#815: CI and local proof commands inherit cache, compiler and test scheduling."""
        root = WORKFLOW.parents[2]
        paths = [
            *WORKFLOW.parent.glob("*.y*ml"),
            *WORKFLOW.parents[1].glob("actions/*/action.y*ml"),
            *(root / "ci").rglob("*.py"),
            *(root / "examples").glob("*/*.py"),
            *(root / "benchmarks").glob("*/*.py"),
            *root.glob("*/*/.cargo/config.toml"),
            *root.glob("examples/*/guest/.cargo/config.toml"),
            *(root / "scripts").glob("*.py"),
            root / ".config/nextest.toml",
            root / ".cargo/config.toml",
            root / "bosn.toml",
            root / "ci.toml",
            root / "ci-attestations.yml",
            root / "Cargo.toml",
            root / "push",
        ]
        policy = re.compile(
            r"\b(?:SOLDR_(?:NATIVE_CACHE|JOBS|PARALLEL_FRONTEND|ADAPTIVE_ADMISSION)|"
            r"ZCCACHE_(?:DISABLE|FRONTEND_JOBS|MAX_PARALLEL_COMPILES)|"
            r"CARGO_BUILD_JOBS|RUST_TEST_THREADS|(?<!env -u )NEXTEST_TEST_THREADS)\b|"
            r"--test-threads|--jobs\b|(?<!\w)-j(?:\b|\d)|-Z\s*threads|"
            r"^\s*(?:test-threads|threads-required)\s*="
        )
        for path in paths:
            if path.name.startswith("test_"):
                continue
            with self.subTest(path=path.relative_to(root)):
                lines = path.read_text(encoding="utf-8").splitlines()
                code = [line for line in lines if not line.lstrip().startswith("#")]
                for line in code:
                    # Quarantine617Tests checks the actual commands on both sides of this exception.
                    if path == root / "ci/native_proof.py" and line.strip() == 'serial_display = ["--test-threads=1"]':
                        continue
                    self.assertNotRegex(line, policy)
                    if path.suffix == ".toml":
                        self.assertNotRegex(line, r"^\s*jobs\s*=")
                # Only cold Wasm measurements intentionally bypass compilation reuse.
                # Match both shell commands and multiline Python argv lists. Lint
                # wrappers' own --no-cache switches bypass only the fingerprint.
                if not path.match("benchmarks/wasm-sketch/measure_*.py"):
                    self.assertNotRegex("\n".join(code), r"soldr[\s'\",]+--no-cache\b")

    # -- where things compile ------------------------------------------------

    def test_every_target_is_built_on_linux_exactly_once(self):
        """One compile per target, all on Linux builders (#270)."""
        build = self.job("build")
        builders = re.findall(r"- builder: (\S+)\s+target: (\S+)", build)
        self.assertEqual({target for _, target in builders} | {GATE_TARGET}, TARGETS)
        self.assertEqual(len(builders) + 1, len(TARGETS), "no target is built twice")
        for builder, target in builders:
            self.assertTrue(builder.startswith("ubuntu-"), f"{target} compiles on {builder}")
        for job in ("linux", "build"):
            with self.subTest(job=job):
                self.assertIn("ci-tests: true", self.job(job))
        self.assertIn("ci/build_steps.py archive", build)
        self.assertRegex(self.script("build_steps.py"), r'"soldr",\s*"cargo",\s*"nextest",\s*"archive"')
        self.assertIn("native_proof.py build --target ${{ matrix.target }}", build)

    def test_native_hosts_only_execute_prebuilt_binaries(self):
        """Every host in `test` runs what `build` produced and compiles nothing."""
        test = self.job("test")
        pairs = set(re.findall(r"- os: (\S+)\s+target: (\S+)", test))
        self.assertEqual(pairs | {("ubuntu-24.04", GATE_TARGET)}, HOSTS)
        for line in test.split("steps:", 1)[1].splitlines():
            code = line.split("#", 1)[0]
            self.assertIsNone(COMPILES.search(code), f"test compiles on its host: {line.strip()}")
        for suite in ("compiler", "screenshot"):
            with self.subTest(suite=suite):
                self.assertIn(f"ci/native_proof.py run {suite}", test)
        # Silence is not success: each host proves it ran its own platform tree.
        self.assertIn("did not execute its own code", test)

    def test_compiler_and_screenshot_proofs_keep_separate_budgets(self):
        compiler = self.step("test", "Run actual Core and Component compiler-policy guest proofs")
        screenshot = self.step("test", "Run offline native Wasm screenshot, admission, and worker containment proofs")
        self.assertIn("timeout-minutes: 20", compiler)
        self.assertIn("timeout-minutes: 30", screenshot)

    def test_the_gate_target_runs_its_proofs_in_place(self):
        """x86_64 Linux builds and runs its native proofs where it is built."""
        checks = self.job("linux")
        self.assertIn("native_proof.py build --target x86_64-unknown-linux-gnu", checks)
        self.assertIn("native_proof.py run compiler", checks)
        self.assertIn("native_proof.py run screenshot", checks)

    def test_each_proof_suite_gets_its_own_work_directory(self):
        """The runner refuses a work directory holding another run's state.

        The compiler and screenshot suites were separate jobs, so each had a
        fresh directory. As consecutive steps they must not share one: the
        first consolidated run failed with `work directory is not empty;
        refusing stale proof state` after the compiler proofs had passed.
        """
        for job in ("test", "linux"):
            with self.subTest(job=job):
                body = self.job(job)
                self.assertIn('native-proof-run-compiler"', body)
                self.assertIn('native-proof-run-screenshot"', body)
                self.assertNotIn('native-proof-run"', body)

    def test_the_windows_webview_proof_runs_a_prebuilt_binary(self):
        """WebView2 needs a Windows host; it does not need a Windows compile."""
        self.assertIn("kernal-tauri-smoke.exe close", self.job("test"))
        self.assertIn("--bin kernal-tauri-smoke", self.job("build"))

    def test_native_archive_lanes_build_for_the_host(self):
        """A lane whose runner matches its target must not name the triple.

        Passing `--target` for aarch64 Linux on an ARM runner makes Soldr treat
        it as a cross build and route linking through a zig shim the runner does
        not have.
        """
        archive = self.step("build", "Archive every test binary for this target")
        self.assertNotIn("--target ${{ matrix.target }}", archive)
        self.assertIn('--cross "${{ matrix.cross }}"', archive)
        self.assertIn('target_args = ["--target", cross] if cross else []', self.script("build_steps.py"))

    def test_windows_archives_ship_the_symbolizer_pdb(self):
        """`kernal-symbolize`'s tests read their own binary's PDB."""
        archive = self.script("build_steps.py")
        self.assertIn("kernal_symbolize-*.pdb", archive)
        self.assertIn('on-missing = "error"', archive)
        self.assertIn("the kernal-symbolize test build produced no PDB", archive)

    def test_each_replay_host_gets_a_nextest_it_can_execute(self):
        """Pinned replay assets match each host and the archive producer."""
        install = self.step("test", "Install cargo-nextest")
        self.assertIn('"${{ runner.os }}-${{ runner.arch }}"', install)
        self.assertIn("ci/runner_setup.py nextest-install", install)
        expected = {
            "Linux-X64": "x86_64-unknown-linux-gnu.tar.gz",
            "Linux-ARM64": "aarch64-unknown-linux-gnu.tar.gz",
            "Windows-X64": "x86_64-pc-windows-msvc.zip",
            "Windows-ARM64": "aarch64-pc-windows-msvc.zip",
            "macOS-X64": "universal-apple-darwin.tar.gz",
            "macOS-ARM64": "universal-apple-darwin.tar.gz",
        }
        self.assertEqual(set(runner_setup.NEXTEST_ASSETS), set(expected))
        for host, archive in expected.items():
            with self.subTest(host=host):
                asset = runner_setup.NEXTEST_ASSETS[host]
                self.assertEqual(asset.archive, archive)
                self.assertRegex(asset.sha256, r"^[0-9a-f]{64}$")
        self.assertIn("hashlib.sha256(payload)", self.script("runner_setup.py"))
        producer = self.script("build_steps.py")
        self.assertIn("SOLDR_FORCE_MANAGED_CARGO_SUBCOMMANDS", producer)
        self.assertIn("release: {NEXTEST_VERSION}", producer)

    def test_macos_replay_keeps_native_guarantee_tests(self):
        # #347: these prove owner-death containment, verified-control refusal,
        # PTY restoration and reaping on real Macs; excluding them would let
        # the full gate pass without the guarantees it claims.
        replay = self.step("test", "Run this host's prebuilt tests")
        for test in (
            "native_session_rejects_overlap_and_restores_mode",
            "verified_child_is_killed_exactly_once",
            "a_child_bound_to_another_owner_dies_when_that_owner_does",
            "shutdown_does_not_hold_child_mutex_while_reaping",
        ):
            with self.subTest(test=test):
                self.assertNotIn(test, replay)

    # -- Linux-only checks ---------------------------------------------------

    def test_proof_runner_checks_run_once_on_linux(self):
        self.assertIn("ci/linux_steps.py ci-guards", self.job("linux"))
        guards = self.script("linux_steps.py")
        for module in (
            "ci.test_native_proof",
            "ci.test_native_proof_jobs",
            "ci.test_nextest_config",
            "ci.test_deny_warnings",
            "ci.test_build_guest",
            "ci.test_workflow_steps",
        ):
            with self.subTest(module=module):
                self.assertIn(f'"{module}"', guards)

    def test_guest_building_screenshot_cli_runs_only_on_linux(self):
        # The one screenshot proof that compiles its own guest is skipped on
        # the native hosts, so it must still run somewhere: here, on Linux.
        checks = self.job("linux")
        self.assertLess(
            checks.index("native_proof.py wasm-target"),
            checks.index("ci/linux_steps.py screenshot-cli"),
            "the CLI's guest build needs its Wasm target installed first",
        )
        steps = self.script("linux_steps.py")
        self.assertIn(f'SCREENSHOT_CLI_TEST = "{native_proof.GUEST_BUILDING_SCREENSHOT_TEST}"', steps)
        self.assertIn('SCREENSHOT_CLI_TEST, "--exact", "--ignored"', steps)
        # Materialize the target through the helper that verifies the libraries
        # are on disk; a bare `rustup target add` can install nothing when a
        # restored toolchain cache lists the target as present (#285).
        self.assertIn("native_proof.py wasm-target wasm32-wasip1-threads", checks)
        self.assertNotRegex(checks, r"run:\s*soldr rustup target add")
        self.assertIn('ONE_PASSED = "test result: ok. 1 passed; 0 failed;"', steps)
        source = (WORKFLOW.parents[2] / "ci/native_proof.py").read_text(encoding="utf-8")
        self.assertRegex(source, r'"--skip",\s*GUEST_BUILDING_SCREENSHOT_TEST')

    def test_linux_compiles_kernal_api_as_one_all_features_graph(self):
        """Every kernal-api build in `linux` shares the suite's graph.

        In full mode, proofs used to compile their own feature sets -- the webview smoke,
        the screenshot CLI, six native-proof roles, a threaded-guest script
        that rebuilt the guest and three more graphs to rerun the native
        proofs -- about fourteen minutes of compiling beyond the suite. Now
        they run what `--all-features` builds once. The exceptions are the
        graphs whose difference is the point: backend feature unification
        (a dependency feature the production graph must not carry) and the
        native proofs' `production` graph (`ci/native_proof.py`).
        """
        linux = self.job("linux")
        commands = re.findall(r"soldr cargo (?:run|test|build|nextest run)\b[^\n]*(?:\n\s+--[^\n]*)*", linux)
        self.assertTrue(commands)
        unification = ("serde_json/arbitrary_precision",)
        for command in commands:
            with self.subTest(command=command):
                if command.startswith("soldr cargo test --locked --lib --"):
                    # The routine gate intentionally exercises the default graph.
                    continue
                if command.startswith("soldr cargo test --locked --no-default-features --features system-tray "):
                    # The routine desktop facade graph deliberately excludes GTK.
                    continue
                if "--manifest-path" in command or any(feature in command for feature in unification):
                    continue
                self.assertIn("--all-features", command)
        # The native proofs already run the threaded-guest script's proofs
        # against prebuilt binaries; the script stays a local entry point.
        self.assertNotIn("build-threaded-smoke", linux)
        self.assertNotIn("build-threaded-smoke", self.job("test"))

    def test_desktop_status_preserves_minimal_and_full_feature_graphs(self):
        minimal = self.step("linux", "Test the Linux desktop status facade")
        full = self.step("desktop-status", "Test the full Linux desktop status facade")
        self.assertIn(
            "if: steps.mode.outputs.mode != 'full'",
            minimal,
        )
        self.assertNotIn("if:", full)
        self.assertIn("ci/queue_gates.py desktop-status", full)
        for selector in ("--lib system_tray", "--test integration system_tray"):
            self.assertIn(f"--features system-tray {selector}", minimal)
        self.assertIn("return linux_steps.desktop_status(full=True)", self.script("queue_gates.py"))
        self.assertIn("--no-default-features", minimal)
        self.assertNotIn("--all-features", minimal)

    def test_feature_isolation_checks_share_one_runner(self):
        """36 isolated `cargo check`s are one step, not 36 runners."""
        step = self.step("host_checks", "Check every feature in isolation")
        self.assertIn("ci/linux_steps.py feature-isolation", step)
        steps = self.script("linux_steps.py")
        self.assertIn("for feature in ISOLATED_FEATURES:", steps)
        self.assertIn("failed.append(feature)", steps)

    def test_native_hosts_only_replay_prebuilt_binaries(self):
        """Apple and Windows runners download and run; Linux compiles (#273)."""
        test = self.job("test")
        self.assertIsNone(re.search(r"setup-soldr|\bsoldr\b|\brustup\b|(?<![-\w])cargo\s", test))
        self.assertIn("ci/host_steps.py run-tests", test)
        self.assertRegex(self.script("host_steps.py"), r'"cargo-nextest",\s*"nextest",\s*"run"')
        self.assertIsNone(re.search(r"\bsoldr\b|\brustup\b|\brustc\b", self.script("host_steps.py")))

    def test_ci_never_disables_the_soldr_cache(self):
        text = self.text()
        self.assertNotIn("--no-cache", text)
        # The umbrella switch; individual layers such as dylints' build-cache
        # may still be tuned.
        self.assertNotRegex(text, r"(?m)^\s+cache: false\b")
        # Every prepare runs on Linux (#273), so no job may carry a conditional
        # cache switch: one would mean a lane moved back to a Windows prepare.
        self.assertEqual(re.findall(r"(?m)^\s+cache: (\$\{\{.*\}\})", text), [])

    def test_lint_runs_one_unified_soldr_lint_pass_on_dell_pool(self):
        """One required unified lint pass uses the matching published nightly on Dell pool."""
        lint = self.job("lint")
        self.assertIn("fromJSON(needs.pool-jobs.outputs.lint)", lint)  # RUN-007 leased Dell runner
        self.assertNotIn("matrix:", lint)
        self.assertRegex(
            lint,
            r"(?m)^      DYLINT_TOOLCHAIN: nightly-\d{4}-\d{2}-\d{2}$",
        )
        self.assertIn("dylint-toolchain: ${{ env.DYLINT_TOOLCHAIN }}", lint)
        # Each lint's rust-toolchain.toml is the pin; the job must agree.
        pinned_match = re.search(r"(?m)^      DYLINT_TOOLCHAIN: (\S+)$", lint)
        assert pinned_match is not None
        pinned = pinned_match.group(1)
        for toolchain in sorted(Path("dylints").glob("*/rust-toolchain.toml")):
            with self.subTest(toolchain=str(toolchain)):
                self.assertIn(f'channel = "{pinned}"', toolchain.read_text())
        unified = self.step("lint", "Run unified soldr lint")
        self.assertIn("soldr lint rust --host-only --check --locked --all-features", unified)
        self.assertNotIn("--target", unified)

    def test_root_and_dylint_share_one_nightly(self):
        """Builds, Clippy and Dylint share dependencies only on one compiler (forge-ci/soldr#5277)."""
        pins = {
            str(path): tomllib.loads(path.read_text(encoding="utf-8"))["toolchain"]["channel"]
            for path in [Path("rust-toolchain.toml"), *sorted(Path("dylints").glob("*/rust-toolchain.toml"))]
        }
        self.assertGreater(len(pins), 1)
        self.assertEqual(len(set(pins.values())), 1, pins)
        self.assertRegex(pins["rust-toolchain.toml"], r"^nightly-\d{4}-\d{2}-\d{2}$")
        # A `toolchain:` input overrides rust-toolchain.toml for the whole job.
        for job in ("lint", "dylint_library_tests"):
            with self.subTest(job=job):
                self.assertNotRegex(self.job(job), r"(?m)^          toolchain: ")
        # The published crate still promises its MSRV; only a stable check proves it.
        release = Path(".github/workflows/release.yml").read_text(encoding="utf-8")
        check = release.index("ci/crate_release.py msrv")
        self.assertLess(check, release.index("ci/crate_release.py package"))
        # Workspace crates stay off unstable features, so that check can pass.
        manifest = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))
        self.assertEqual(manifest["workspace"]["metadata"]["soldr"].get("allow_features"), [])


if __name__ == "__main__":
    unittest.main()
