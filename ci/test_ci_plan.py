"""Unit tests for typed Stage-1 workflow planners (`ci/ci_plan.py`, `ci/release_plan.py`)."""

# pyright: strict

from __future__ import annotations

import json
import os
import re
import tempfile
import unittest
from dataclasses import fields
from pathlib import Path
from unittest.mock import patch

from ci import ci_mode, ci_plan, release_plan
from ci.ci_plan import (
    MAIN_REF,
    CiEventKind,
    CiModeKind,
    CiPlan,
    CiPlanInputs,
    ForgePoolMode,
    GitHubEvent,
    build_plan,
    compute_check_pool,
    parse_ci_event,
    parse_ci_mode,
    parse_forge_pool_mode,
    parse_github_event,
    pr_cache_key,
)
from ci.release_plan import (
    AutoReleasePlan,
    ReleasePlan,
    build_auto_release_plan,
    build_release_plan,
)

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
SHA_A = "a" * 40
SHA_B = "b" * 40
SHA_C = "c" * 40


def _make_inputs(
    *,
    event_kind: CiEventKind = CiEventKind.PULL_REQUEST,
    event: GitHubEvent | None = None,
    github_sha: str = SHA_A,
    github_ref: str = "refs/pull/42/merge",
    github_repository: str = "forge-ci/kernal-api",
    skip_fast: bool = False,
    skip_lint: bool = False,
    forge_pool_labels: str = '["self-hosted","forge-pool"]',
    forge_pool_mode: ForgePoolMode = ForgePoolMode.POOL,
    forge_pool_lease_class: str = "linux-x64",
    pool_unavailable: bool = False,
) -> CiPlanInputs:
    default_event = GitHubEvent(
        pr_labels=frozenset(),
        pr_head_sha=SHA_B,
        pr_base_sha=SHA_C,
        pr_head_repo_full_name="forge-ci/kernal-api",
        pr_number=42,
    )
    return CiPlanInputs(
        event_kind=event_kind,
        event=default_event if event is None else event,
        github_sha=github_sha,
        github_ref=github_ref,
        github_repository=github_repository,
        skip_fast=skip_fast,
        skip_lint=skip_lint,
        forge_pool_labels=forge_pool_labels,
        forge_pool_mode=forge_pool_mode,
        forge_pool_lease_class=forge_pool_lease_class,
        pool_unavailable=pool_unavailable,
    )


class CiPlanBehaviorTests(unittest.TestCase):
    def test_minimal_pr_plan_and_serialization(self) -> None:
        plan = build_plan(_make_inputs())
        self.assertIs(plan.mode, CiModeKind.MINIMAL)
        self.assertEqual(plan.sha, SHA_B)
        self.assertFalse(plan.is_push)
        self.assertFalse(plan.is_full)
        self.assertTrue(plan.run_fast)
        self.assertTrue(plan.run_lint)
        self.assertTrue(plan.warn_unattested_lint)
        self.assertFalse(plan.run_queue_tier)
        self.assertFalse(plan.run_linux_cache_writer)
        self.assertFalse(plan.run_cache_retention)
        self.assertFalse(plan.run_cache_janitor)
        self.assertTrue(plan.cancel_on_failure)
        self.assertTrue(plan.use_pool)
        self.assertTrue(plan.pool_eligible)
        self.assertTrue(plan.lease_linux)
        self.assertFalse(plan.lease_queue_tier)
        self.assertTrue(plan.lease_lint)
        self.assertFalse(plan.lease_push)
        self.assertEqual(plan.pr_base_sha, SHA_C)

        encoded = plan.to_compact_json()
        self.assertIn('"mode":"minimal"', encoded)
        self.assertIn('"cancel_on_failure":true', encoded)

    def test_attested_minimal_pr_skips_fast_lint_and_unattested_warning(self) -> None:
        plan = build_plan(_make_inputs(skip_fast=True, skip_lint=True))
        self.assertFalse(plan.run_fast)
        self.assertFalse(plan.run_lint)
        self.assertFalse(plan.warn_unattested_lint)
        self.assertFalse(plan.lease_lint)

    def test_ci_test_pr_enables_queue_tier_and_leases(self) -> None:
        event = GitHubEvent(
            pr_labels=frozenset({"ci-test"}),
            pr_head_sha=SHA_B,
            pr_base_sha=SHA_C,
            pr_head_repo_full_name="forge-ci/kernal-api",
            pr_number=7,
        )
        plan = build_plan(_make_inputs(event=event))
        self.assertIs(plan.mode, CiModeKind.TEST)
        self.assertTrue(plan.run_queue_tier)
        self.assertTrue(plan.lease_queue_tier)
        self.assertTrue(plan.lease_linux)
        self.assertTrue(plan.cancel_on_failure)

    def test_ci_full_pr_disables_linux_lease_and_failure_cancel(self) -> None:
        event = GitHubEvent(
            pr_labels=frozenset({"ci-full"}),
            pr_head_sha=SHA_B,
            pr_base_sha=SHA_C,
            pr_head_repo_full_name="forge-ci/kernal-api",
            pr_number=9,
        )
        plan = build_plan(_make_inputs(event=event))
        self.assertIs(plan.mode, CiModeKind.FULL)
        self.assertTrue(plan.is_full)
        self.assertFalse(plan.run_queue_tier)
        self.assertFalse(plan.lease_linux)
        self.assertFalse(plan.cancel_on_failure)

    def test_push_main_enables_cache_writer_retention_and_janitor(self) -> None:
        plan = build_plan(
            _make_inputs(
                event_kind=CiEventKind.PUSH,
                event=GitHubEvent(),
                github_sha=SHA_A,
                github_ref=MAIN_REF,
            )
        )
        self.assertIs(plan.mode, CiModeKind.TEST)
        self.assertEqual(plan.sha, SHA_A)
        self.assertTrue(plan.is_push)
        self.assertFalse(plan.is_full)
        self.assertFalse(plan.warn_unattested_lint)
        self.assertTrue(plan.run_queue_tier)
        self.assertTrue(plan.run_linux_cache_writer)
        self.assertTrue(plan.run_cache_retention)
        self.assertTrue(plan.run_cache_janitor)
        self.assertFalse(plan.cancel_on_failure)
        self.assertTrue(plan.lease_push)
        self.assertEqual(plan.pr_base_sha, "")

    def test_push_non_main_skips_cache_retention(self) -> None:
        plan = build_plan(
            _make_inputs(
                event_kind=CiEventKind.PUSH,
                event=GitHubEvent(),
                github_sha=SHA_A,
                github_ref="refs/heads/release-branch",
            )
        )
        self.assertTrue(plan.run_linux_cache_writer)
        self.assertFalse(plan.run_cache_retention)
        self.assertTrue(plan.run_cache_janitor)

    def test_merge_group_enables_queue_tier_and_janitor_not_writer(self) -> None:
        plan = build_plan(
            _make_inputs(
                event_kind=CiEventKind.MERGE_GROUP,
                event=GitHubEvent(),
                github_sha=SHA_A,
                github_ref="refs/heads/gh-readonly-queue/main/pr-1",
            )
        )
        self.assertIs(plan.mode, CiModeKind.TEST)
        self.assertFalse(plan.is_push)
        self.assertTrue(plan.run_queue_tier)
        self.assertFalse(plan.run_linux_cache_writer)
        self.assertFalse(plan.run_cache_retention)
        self.assertTrue(plan.run_cache_janitor)
        self.assertFalse(plan.lease_push)

    def test_workflow_dispatch_selects_full_and_disables_janitor(self) -> None:
        plan = build_plan(
            _make_inputs(
                event_kind=CiEventKind.WORKFLOW_DISPATCH,
                event=GitHubEvent(dispatch_candidate_sha=SHA_C.upper()),
                github_sha=SHA_A,
                github_ref=MAIN_REF,
            )
        )
        self.assertIs(plan.mode, CiModeKind.FULL)
        self.assertEqual(plan.sha, SHA_C)
        self.assertTrue(plan.is_full)
        self.assertTrue(plan.run_queue_tier)
        self.assertFalse(plan.run_cache_janitor)
        self.assertFalse(plan.lease_linux)

    def test_fork_pr_hosted_mode_and_unavailable_pool_disable_pool_routing(self) -> None:
        fork_event = GitHubEvent(
            pr_head_sha=SHA_B,
            pr_base_sha=SHA_C,
            pr_head_repo_full_name="outsider/kernal-api",
            pr_number=12,
        )
        fork_plan = build_plan(_make_inputs(event=fork_event))
        self.assertFalse(fork_plan.use_pool)
        self.assertFalse(fork_plan.pool_eligible)
        self.assertFalse(fork_plan.lease_linux)

        hosted_plan = build_plan(_make_inputs(forge_pool_mode=ForgePoolMode.HOSTED))
        self.assertFalse(hosted_plan.use_pool)
        self.assertFalse(hosted_plan.pool_eligible)

        unavail_plan = build_plan(_make_inputs(pool_unavailable=True))
        self.assertFalse(unavail_plan.use_pool)
        self.assertFalse(unavail_plan.pool_eligible)

        no_lease_plan = build_plan(_make_inputs(forge_pool_lease_class=""))
        self.assertTrue(no_lease_plan.use_pool)
        self.assertFalse(no_lease_plan.pool_eligible)

        self.assertFalse(
            compute_check_pool(
                CiEventKind.PULL_REQUEST_TARGET,
                GitHubEvent(),
                "forge-ci/kernal-api",
                '["forge-pool"]',
                ForgePoolMode.POOL,
            )
        )

    def test_parity_with_ci_mode_select(self) -> None:
        for event_name in ("pull_request", "push", "merge_group", "workflow_dispatch"):
            for labels in ((), ("ci-test",), ("ci-full",), ("ci-test", "ci-full"), ("other",)):
                raw_payload = json.dumps(
                    {
                        "inputs": {"candidate_sha": SHA_C},
                        "pull_request": {
                            "number": 99,
                            "head": {"sha": SHA_B, "repo": {"full_name": "forge-ci/kernal-api"}},
                            "base": {"sha": SHA_A},
                            "labels": [{"name": label} for label in labels],
                        },
                    }
                )
                parsed_event = parse_github_event(raw_payload)
                plan = build_plan(
                    _make_inputs(
                        event_kind=parse_ci_event(event_name),
                        event=parsed_event,
                        github_sha=SHA_A,
                    )
                )
                expected_mode, expected_sha = ci_mode.select(event_name, json.loads(raw_payload), SHA_A)  # pyright: ignore[reportUnknownMemberType]
                with self.subTest(event_name=event_name, labels=labels):
                    self.assertEqual(plan.mode.value, expected_mode)
                    self.assertEqual(plan.sha, expected_sha)

    def test_parsers_and_pr_cache_key(self) -> None:
        self.assertIs(parse_ci_mode("FULL"), CiModeKind.FULL)
        with self.assertRaises(ValueError):
            parse_ci_mode("bogus")
        self.assertIs(parse_ci_event("merge_group"), CiEventKind.MERGE_GROUP)
        self.assertIs(parse_ci_event("schedule"), CiEventKind.OTHER)
        self.assertIs(parse_forge_pool_mode("hosted"), ForgePoolMode.HOSTED)
        self.assertIs(parse_forge_pool_mode(""), ForgePoolMode.POOL)
        self.assertEqual(pr_cache_key(GitHubEvent(pr_number=123)), "pr-123")
        self.assertEqual(pr_cache_key(GitHubEvent(pr_number=None)), "")

    def test_main_writes_plan_and_cache_key_pr_to_github_output(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            event_path = root / "event.json"
            output_path = root / "github_output.txt"
            event_path.write_text(
                json.dumps(
                    {
                        "pull_request": {
                            "number": 55,
                            "head": {"sha": SHA_B, "repo": {"full_name": "forge-ci/kernal-api"}},
                            "base": {"sha": SHA_C},
                            "labels": [{"name": "ci-test"}],
                        }
                    }
                ),
                encoding="utf-8",
            )
            env = {
                "GITHUB_EVENT_NAME": "pull_request",
                "GITHUB_EVENT_PATH": str(event_path),
                "GITHUB_SHA": SHA_A,
                "GITHUB_REF": "refs/pull/55/merge",
                "GITHUB_REPOSITORY": "forge-ci/kernal-api",
                "GITHUB_OUTPUT": str(output_path),
                "FORGE_POOL_LABELS": '["self-hosted","forge-pool"]',
                "FORGE_POOL_MODE": "",
                "FORGE_POOL_LEASE_CLASS": "linux-x64",
                "SKIP_FAST": "true",
                "SKIP_LINT": "false",
                "FLEET_ROUTE_URL": "",
            }
            with patch.dict(os.environ, env, clear=False):
                ci_plan.main()
            lines = dict(line.split("=", 1) for line in output_path.read_text(encoding="utf-8").splitlines())
            self.assertEqual(lines["cache_key_pr"], "pr-55")
            self.assertIn('"run_fast":false', lines["plan"])
            self.assertIn('"run_queue_tier":true', lines["plan"])


class ReleasePlanTests(unittest.TestCase):
    def test_release_plan_truth_table(self) -> None:
        self.assertEqual(
            build_release_plan(dry_run=True, publish_pypi_enabled=True),
            ReleasePlan(create_release_assets=False, publish_pypi=False),
        )
        self.assertEqual(
            build_release_plan(dry_run=False, publish_pypi_enabled=False),
            ReleasePlan(create_release_assets=True, publish_pypi=False),
        )
        self.assertEqual(
            build_release_plan(dry_run=False, publish_pypi_enabled=True),
            ReleasePlan(create_release_assets=True, publish_pypi=True),
        )

    def test_auto_release_plan_truth_table(self) -> None:
        self.assertEqual(
            build_auto_release_plan(tag="v0.2.0", proceed=True, dry_run=True, publish_crates_enabled=True),
            AutoReleasePlan(tag="v0.2.0", should_release=True, run_full_ci_gate=False, publish_crates=False),
        )
        self.assertEqual(
            build_auto_release_plan(tag="v0.2.0", proceed=True, dry_run=False, publish_crates_enabled=True),
            AutoReleasePlan(tag="v0.2.0", should_release=True, run_full_ci_gate=True, publish_crates=True),
        )
        self.assertEqual(
            build_auto_release_plan(tag="v0.2.0", proceed=False, dry_run=False, publish_crates_enabled=True),
            AutoReleasePlan(tag="v0.2.0", should_release=False, run_full_ci_gate=False, publish_crates=False),
        )

    def test_release_plan_main_writes_output(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "out.txt"
            env = {"DRY_RUN": "false", "PUBLISH_PYPI": "true", "GITHUB_OUTPUT": str(out)}
            with patch.dict(os.environ, env, clear=False):
                release_plan.main()
            text = out.read_text(encoding="utf-8").strip()
            self.assertEqual(text, 'plan={"create_release_assets":true,"publish_pypi":true}')


class WorkflowPlanContractParityTests(unittest.TestCase):
    def test_every_workflow_fromjson_plan_field_matches_its_dataclass(self) -> None:
        contracts: tuple[tuple[str, str, type[CiPlan] | type[ReleasePlan] | type[AutoReleasePlan]], ...] = (
            ("ci.yml", "verify", CiPlan),
            ("auto-release.yml", "prepare", AutoReleasePlan),
            ("release.yml", "release-guard", ReleasePlan),
        )
        for wf_name, planner_job, cls in contracts:
            text = (WORKFLOWS / wf_name).read_text(encoding="utf-8")
            declared_fields = {f.name for f in fields(cls)}
            pattern = re.compile(
                rf"fromJSON\(\s*needs\.{re.escape(planner_job)}\.outputs\.plan(?:\s*\|\|\s*'\{{\}}')?\s*\)\.([A-Za-z_][A-Za-z0-9_]*)"
            )
            referenced = set(pattern.findall(text))
            with self.subTest(workflow=wf_name, planner=planner_job):
                self.assertTrue(referenced, f"{wf_name} has no typed plan consumers for {planner_job}")
                self.assertEqual(referenced, declared_fields)


if __name__ == "__main__":
    unittest.main()
