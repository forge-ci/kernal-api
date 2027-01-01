"""Typed Python environment variable access and canonical boolean env-flag parsing.

Every `EnvKey` member declared here is registered in `docs/env.json`
(`ENV-03..06`, `forge-ci/kernal-api#759`, `forge-ci/ci.yml#767`).
"""

from __future__ import annotations

import os
from collections.abc import Iterable, Mapping, MutableMapping
from enum import Enum

_ON_SPELLINGS = frozenset({"1", "true", "yes", "on"})
_OFF_SPELLINGS = frozenset({"", "0", "false", "no", "off"})


class EnvKey(Enum):
    """Registered environment variables used by kernal-api Python scripts."""

    ARCHIVE = "ARCHIVE"
    BASE_SHA = "BASE_SHA"
    BOSN_GATE_STATE_DIR = "BOSN_GATE_STATE_DIR"
    CANDIDATE_SHA = "CANDIDATE_SHA"
    CARGO_BUILD_FINGERPRINT = "CARGO_BUILD_FINGERPRINT"
    CARGO_ENCODED_RUSTFLAGS = "CARGO_ENCODED_RUSTFLAGS"
    CARGO_TARGET_DIR = "CARGO_TARGET_DIR"
    CARGO_TERM_COLOR = "CARGO_TERM_COLOR"
    CHECKED_OUT_SHA = "CHECKED_OUT_SHA"
    CI = "CI"
    CI_LINT_GATE_REPLAY_REPORT = "CI_LINT_GATE_REPLAY_REPORT"
    CI_NEEDS_JSON = "CI_NEEDS_JSON"
    DRY_RUN = "DRY_RUN"
    DYLINT_TOOLCHAIN = "DYLINT_TOOLCHAIN"
    EXPECTED_SHA = "EXPECTED_SHA"
    FLEET_ROUTE_URL = "FLEET_ROUTE_URL"
    FORGE_POOL_LABELS = "FORGE_POOL_LABELS"
    FORGE_POOL_LEASE_CLASS = "FORGE_POOL_LEASE_CLASS"
    FORGE_POOL_MODE = "FORGE_POOL_MODE"
    FULL_CI_RUN_ID = "FULL_CI_RUN_ID"
    GH_TOKEN = "GH_TOKEN"
    GITHUB_ACTIONS = "GITHUB_ACTIONS"
    GITHUB_API_URL = "GITHUB_API_URL"
    GITHUB_ENV = "GITHUB_ENV"
    GITHUB_EVENT_NAME = "GITHUB_EVENT_NAME"
    GITHUB_EVENT_PATH = "GITHUB_EVENT_PATH"
    GITHUB_OUTPUT = "GITHUB_OUTPUT"
    GITHUB_PATH = "GITHUB_PATH"
    GITHUB_REF = "GITHUB_REF"
    GITHUB_REPOSITORY = "GITHUB_REPOSITORY"
    GITHUB_RUN_ATTEMPT = "GITHUB_RUN_ATTEMPT"
    GITHUB_RUN_ID = "GITHUB_RUN_ID"
    GITHUB_SHA = "GITHUB_SHA"
    GITHUB_STEP_SUMMARY = "GITHUB_STEP_SUMMARY"
    GITHUB_TOKEN = "GITHUB_TOKEN"
    GITHUB_WORKSPACE = "GITHUB_WORKSPACE"
    KERNAL_API_ABI_OUTPUT = "KERNAL_API_ABI_OUTPUT"
    KERNAL_API_HANG_DUMP = "KERNAL_API_HANG_DUMP"
    KERNAL_API_QUARANTINE_617 = "KERNAL_API_QUARANTINE_617"
    KERNAL_API_SCREENSHOT_ARTIFACT_WASM = "KERNAL_API_SCREENSHOT_ARTIFACT_WASM"
    KERNAL_API_SCREENSHOT_BLOCK_ARTIFACT_WASM = "KERNAL_API_SCREENSHOT_BLOCK_ARTIFACT_WASM"
    KERNAL_API_SCREENSHOT_PROOF_DIR = "KERNAL_API_SCREENSHOT_PROOF_DIR"
    KERNAL_API_SCREENSHOT_TRAP_ARTIFACT_WASM = "KERNAL_API_SCREENSHOT_TRAP_ARTIFACT_WASM"
    KERNAL_API_THREADED_ARTIFACT_WASM = "KERNAL_API_THREADED_ARTIFACT_WASM"
    KERNAL_COMPILER_GUEST_WASM = "KERNAL_COMPILER_GUEST_WASM"
    KERNAL_COMPONENT_COMPILER_WASM = "KERNAL_COMPONENT_COMPILER_WASM"
    KERNAL_TARGET_FEATURES = "KERNAL_TARGET_FEATURES"
    NEXTEST_FILTER = "NEXTEST_FILTER"
    OUT = "OUT"
    PROBE_VALUE = "PROBE_VALUE"
    PROCESSOR_IDENTIFIER = "PROCESSOR_IDENTIFIER"
    PUBLISH_CRATES_IO = "PUBLISH_CRATES_IO"
    PUBLISH_PYPI = "PUBLISH_PYPI"
    RELEASE_BEFORE = "RELEASE_BEFORE"
    RELEASE_SHA = "RELEASE_SHA"
    RELEASE_TAG = "RELEASE_TAG"
    RUN_LINT_LIBRARY_TESTS = "RUN_LINT_LIBRARY_TESTS"
    RUNNER_ARCH = "RUNNER_ARCH"
    RUNNER_OS = "RUNNER_OS"
    RUNNER_TEMP = "RUNNER_TEMP"
    RUSTC = "RUSTC"
    RUSTUP_HOME = "RUSTUP_HOME"
    RUSTUP_TOOLCHAIN = "RUSTUP_TOOLCHAIN"
    SHARE = "SHARE"
    SKIP_FAST = "SKIP_FAST"
    SKIP_LINT = "SKIP_LINT"
    SKIP_WORKSPACE_DYLINT = "SKIP_WORKSPACE_DYLINT"
    SOLDR_COMMAND_OUTPUT_TIMEOUT_SECS = "SOLDR_COMMAND_OUTPUT_TIMEOUT_SECS"
    SOLDR_DYLINT_TOOLCHAIN = "SOLDR_DYLINT_TOOLCHAIN"
    SOLDR_FORCE_MANAGED_CARGO_SUBCOMMANDS = "SOLDR_FORCE_MANAGED_CARGO_SUBCOMMANDS"
    SOLDR_LINKER = "SOLDR_LINKER"
    SOLDR_PROBE_DEADLINE_SECS = "SOLDR_PROBE_DEADLINE_SECS"
    SOLDR_TOOLCHAIN_LOWER = "SOLDR_TOOLCHAIN_LOWER"
    SOURCE_DATE_EPOCH = "SOURCE_DATE_EPOCH"
    TMPDIR = "TMPDIR"


def get(key: EnvKey, default: str | None = None) -> str | None:
    """Return the value of `key`, or `default` when unset."""
    return os.environ.get(key.value, default)


def get_str(key: EnvKey, default: str = "") -> str:
    """Return the value of `key` as a string, or `default` when unset."""
    value = os.environ.get(key.value)
    return default if value is None else value


def require(key: EnvKey) -> str:
    """Return the value of `key`, raising `KeyError` when unset."""
    return os.environ[key.value]


def parse_flag(value: str | None) -> bool | None:
    """Parse a canonical boolean env-flag string.

    Returns ``True`` for ``1``/``true``/``yes``/``on``, ``False`` for
    ``""``/``0``/``false``/``no``/``off`` (case-insensitive, trimmed), or
    ``None`` when unset or unrecognized.
    """
    if value is None:
        return None
    normalized = value.strip().lower()
    if normalized in _ON_SPELLINGS:
        return True
    if normalized in _OFF_SPELLINGS:
        return False
    return None


def is_on_value(value: str | None) -> bool:
    """True when `value` spells a canonical truthy flag."""
    return parse_flag(value) is True


def is_off_value(value: str | None) -> bool:
    """True when `value` spells a canonical falsy flag."""
    return parse_flag(value) is False


def flag(key: EnvKey) -> bool:
    """Evaluate a default-off boolean environment switch."""
    return is_on_value(get(key))


def snapshot() -> dict[str, str]:
    """Return a detached copy of the current process environment."""
    return dict(os.environ)


def child_env(
    updates: Mapping[EnvKey, str] | None = None,
    *,
    remove: Iterable[EnvKey] = (),
    extra: Mapping[str, str] | None = None,
    base: Mapping[str, str] | None = None,
) -> dict[str, str]:
    """Build a child-process environment dictionary from typed keys."""
    result = dict(os.environ if base is None else base)
    for key in remove:
        result.pop(key.value, None)
    if updates is not None:
        for key, value in updates.items():
            result[key.value] = value
    if extra is not None:
        result.update(extra)
    return result


def pop_key(key: EnvKey, target: MutableMapping[str, str] | None = None) -> MutableMapping[str, str]:
    """Remove `key` from `target` (or `os.environ` when `target` is None)."""
    mapping: MutableMapping[str, str] = os.environ if target is None else target
    mapping.pop(key.value, None)
    return mapping
