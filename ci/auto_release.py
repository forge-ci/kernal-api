"""Detect a main-branch version bump; fail closed on Git/API errors."""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

import tomllib

try:
    from ci import _env
    from ci._env import EnvKey
    from ci.release_plan import AutoReleasePlan, build_auto_release_plan
except ImportError:  # run as a script: ci/ is sys.path[0]
    import _env
    from _env import EnvKey
    from release_plan import AutoReleasePlan, build_auto_release_plan

__all__ = ["AutoReleasePlan", "build_auto_release_plan", "main", "release_tag", "should_release"]


def release_tag(manifest: str) -> str:
    version = tomllib.loads(manifest)["package"]["version"]
    if not isinstance(version, str) or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?", version):
        raise ValueError("release version must be a supported semantic version")
    if version == "0.0.0":
        raise ValueError("the namespace reservation must never be released")
    return f"v{version}"


def should_release(tag: str, previous_tag: str | None, manual: bool) -> bool:
    return manual or (previous_tag is not None and tag != previous_tag)


def main() -> None:
    tag = release_tag(Path("Cargo.toml").read_text(encoding="utf-8"))
    if sys.argv[1:] == ["--verify-source"]:
        if _env.require(EnvKey.RELEASE_TAG) != tag:
            raise ValueError("release tag does not match Cargo.toml")
        head = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True, encoding="utf-8").strip()
        if head != _env.require(EnvKey.RELEASE_SHA):
            raise ValueError("release source must be the candidate commit")
        tags = subprocess.check_output(["git", "tag", "--list", tag], text=True, encoding="utf-8")
        if tags.strip():
            tagged = subprocess.check_output(
                ["git", "rev-parse", f"refs/tags/{tag}^{{commit}}"], text=True, encoding="utf-8"
            ).strip()
            if tagged != head:
                raise ValueError("existing release tag points to a different commit")
        return
    if sys.argv[1:]:
        raise ValueError("unexpected command arguments")
    manual = _env.require(EnvKey.GITHUB_EVENT_NAME) == "workflow_dispatch"
    previous_tag = None
    if not manual:
        before = _env.require(EnvKey.RELEASE_BEFORE)
        if not re.fullmatch(r"[0-9a-f]{40}", before) or set(before) == {"0"}:
            raise ValueError("automatic release requires a valid previous commit")
        previous = subprocess.check_output(["git", "show", f"{before}:Cargo.toml"], text=True, encoding="utf-8")
        # The first usable release may follow the namespace reservation.
        previous_tag = "v" + tomllib.loads(previous)["package"]["version"]
    proceed = should_release(tag, previous_tag, manual)
    if proceed and not manual:
        existing = subprocess.check_output(
            [
                "gh",
                "api",
                f"repos/{_env.require(EnvKey.GITHUB_REPOSITORY)}/releases",
                "--paginate",
                "--jq",
                ".[].tag_name",
            ],
            text=True,
            encoding="utf-8",
        ).splitlines()
        proceed = tag not in existing
    plan = build_auto_release_plan(
        tag=tag,
        proceed=proceed,
        dry_run=_env.flag(EnvKey.DRY_RUN),
        publish_crates_enabled=_env.flag(EnvKey.PUBLISH_CRATES_IO),
    )
    with Path(_env.require(EnvKey.GITHUB_OUTPUT)).open("a", encoding="utf-8") as output:
        output.write(f"plan={plan.to_compact_json()}\n")
    print(f"{tag}: {'verify release' if plan.should_release else 'no new release'}")


if __name__ == "__main__":
    main()
