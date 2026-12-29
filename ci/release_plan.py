#!/usr/bin/env python3
"""Typed Stage-1 release planners for `release.yml` and `auto-release.yml` (GEN-043 / soldr#5862)."""

# pyright: strict

from __future__ import annotations

import json
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import TypedDict

try:
    from ci import _env
    from ci._env import EnvKey
except ImportError:  # run as a script: ci/ is sys.path[0]
    import _env
    from _env import EnvKey


class ReleasePlanWire(TypedDict):
    """JSON wire schema emitted by `release-guard` in `release.yml`."""

    create_release_assets: bool
    publish_pypi: bool


class AutoReleasePlanWire(TypedDict):
    """JSON wire schema emitted by `prepare` in `auto-release.yml`."""

    tag: str
    should_release: bool
    run_full_ci_gate: bool
    publish_crates: bool


@dataclass(frozen=True)
class ReleasePlan:
    """Typed decision contract emitted by `release-guard` in `release.yml`."""

    create_release_assets: bool
    publish_pypi: bool

    def to_wire(self) -> ReleasePlanWire:
        return ReleasePlanWire(
            create_release_assets=self.create_release_assets,
            publish_pypi=self.publish_pypi,
        )

    def to_compact_json(self) -> str:
        return json.dumps(self.to_wire(), separators=(",", ":"), sort_keys=True)


@dataclass(frozen=True)
class AutoReleasePlan:
    """Typed decision contract emitted by `prepare` in `auto-release.yml`."""

    tag: str
    should_release: bool
    run_full_ci_gate: bool
    publish_crates: bool

    def to_wire(self) -> AutoReleasePlanWire:
        return AutoReleasePlanWire(
            tag=self.tag,
            should_release=self.should_release,
            run_full_ci_gate=self.run_full_ci_gate,
            publish_crates=self.publish_crates,
        )

    def to_compact_json(self) -> str:
        return json.dumps(self.to_wire(), separators=(",", ":"), sort_keys=True)


def build_release_plan(*, dry_run: bool, publish_pypi_enabled: bool) -> ReleasePlan:
    """Compute downstream release publication gates for `release.yml`."""
    create_assets = not dry_run
    return ReleasePlan(
        create_release_assets=create_assets,
        publish_pypi=create_assets and publish_pypi_enabled,
    )


def build_auto_release_plan(
    *,
    tag: str,
    proceed: bool,
    dry_run: bool,
    publish_crates_enabled: bool,
) -> AutoReleasePlan:
    """Compute typed downstream release gates for `auto-release.yml`."""
    return AutoReleasePlan(
        tag=tag,
        should_release=proceed,
        run_full_ci_gate=proceed and not dry_run,
        publish_crates=proceed and not dry_run and publish_crates_enabled,
    )


def main() -> None:
    plan = build_release_plan(
        dry_run=_env.flag(EnvKey.DRY_RUN),
        publish_pypi_enabled=_env.flag(EnvKey.PUBLISH_PYPI),
    )
    encoded = plan.to_compact_json()
    with Path(_env.require(EnvKey.GITHUB_OUTPUT)).open("a", encoding="utf-8") as output:
        output.write(f"plan={encoded}\n")
    print(f"Release plan: create_release_assets={plan.create_release_assets} publish_pypi={plan.publish_pypi}")


if __name__ == "__main__":
    try:
        main()
    except (KeyError, ValueError) as error:
        print(f"::error::{error}", file=sys.stderr)
        raise SystemExit(1) from error
