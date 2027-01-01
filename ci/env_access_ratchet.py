#!/usr/bin/env python3
"""Shrink-only ratchet for raw environment access + docs/env.json contract (ENV-01..06, GEN-035).

Counts raw env reads/writes/child mutations per tracked source file outside the
typed adapters (`src/env.rs`, `ci/_env.py`) and compares against the committed
shrink-only baseline (`ci/env-access-baseline.json`). Also verifies that
`docs/env.json` is valid, sorted, and registers every `EnvKey` declared in
`src/env.rs` and `ci/_env.py`.

Usage:
    python3 ci/env_access_ratchet.py                   # check baseline + contract
    python3 ci/env_access_ratchet.py --update-baseline # lower/drop baseline entries
    python3 ci/env_access_ratchet.py --list            # print per-file inventory, exit 0
"""

from __future__ import annotations

import argparse
import ast
import json
import re
import subprocess
import sys
from collections.abc import Iterator, Mapping
from dataclasses import dataclass
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parent.parent
BASELINE_PATH = ROOT / "ci" / "env-access-baseline.json"
ENV_JSON_PATH = ROOT / "docs" / "env.json"
RUST_ENV_PATH = ROOT / "src" / "env.rs"
PY_ENV_PATH = ROOT / "ci" / "_env.py"

ADAPTERS = frozenset({"src/env.rs", "ci/_env.py"})
EXCLUDED_DIR_NAMES = frozenset({"target", ".venv", "__pycache__", "vendor", ".ci-lint", "dylints"})
SCANNED_PREFIXES = ("src/", "ci/", "scripts/", "python/")

RUST_PROCESS_ENV_RE = re.compile(r"\benv\s*::\s*(?:var|var_os|vars|vars_os|set_var|remove_var)\s*\(")
RUST_CHILD_ENV_RE = re.compile(r"\.\s*(?:env|envs|env_remove|env_clear)\s*\(")
RUST_MASK_RE = re.compile(
    r'//[^\n]*|/\*.*?\*/|b?r(#*)".*?"\1|b?"(?:\\.|[^"\\])*"|b?\'(?:\\.|[^\'\\])\'',
    re.DOTALL,
)
RUST_KEY_MAPPING_RE = re.compile(r'Self::([A-Za-z0-9_]+)\s*=>\s*"([A-Z0-9_]+)"')

PY_OS_ENV_NAMES = frozenset({"environ", "getenv", "putenv", "unsetenv"})
ADAPTER_MODULE_ALIASES = frozenset({"_env"})
ADAPTER_BUILDERS = frozenset({"child_env", "snapshot"})
DICT_MUTATORS = frozenset({"update", "pop", "popitem", "setdefault", "clear"})
FUNCTION_NODES = (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)


@dataclass(frozen=True)
class InventoryRow:
    path: str
    count: int


@dataclass(frozen=True)
class ScopedKeyword:
    keyword: ast.keyword
    scope: ast.AST


@dataclass(frozen=True)
class Binding:
    target: ast.AST
    value: ast.AST | None


def mask_rust(source: str) -> str:
    """Blank comments and string/char literals while preserving newlines."""
    return RUST_MASK_RE.sub(lambda match: re.sub(r"[^\n]", " ", match.group(0)), source)


def rust_count(source: str) -> int:
    if "env" not in source:
        return 0
    masked = mask_rust(source)
    return len(RUST_PROCESS_ENV_RE.findall(masked)) + len(RUST_CHILD_ENV_RE.findall(masked))


def _is_adapter_build(node: ast.AST | None) -> bool:
    return (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Attribute)
        and node.func.attr in ADAPTER_BUILDERS
        and isinstance(node.func.value, ast.Name)
        and node.func.value.id in ADAPTER_MODULE_ALIASES
    )


# stringly: edge
def _is_env_keyword(child: ast.AST) -> bool:
    return isinstance(child, ast.keyword) and child.arg == "env"


def _env_keywords(node: ast.AST, scope: ast.AST) -> Iterator[ScopedKeyword]:
    for child in ast.iter_child_nodes(node):
        if _is_env_keyword(child):
            assert isinstance(child, ast.keyword)
            yield ScopedKeyword(child, scope)
        inner = child if isinstance(child, FUNCTION_NODES) else scope
        yield from _env_keywords(child, inner)


def _names(target: ast.AST, name: str) -> bool:
    return any(isinstance(n, ast.Name) and n.id == name for n in ast.walk(target))


def _subscripts(target: ast.AST, name: str) -> bool:
    return any(
        isinstance(n, ast.Subscript) and isinstance(n.value, ast.Name) and n.value.id == name for n in ast.walk(target)
    )


def _is_parameter(name: str, scope: ast.AST) -> bool:
    if not isinstance(scope, FUNCTION_NODES):
        return False
    params = scope.args
    every = [*params.posonlyargs, *params.args, *params.kwonlyargs]
    every += [a for a in (params.vararg, params.kwarg) if a is not None]
    return any(arg.arg == name for arg in every)


def _mutates(node: ast.AST, name: str) -> bool:
    if isinstance(node, ast.Delete):
        return any(_subscripts(target, name) for target in node.targets)
    if isinstance(node, ast.AugAssign):
        return _names(node.target, name)
    if isinstance(node, (ast.For, ast.AsyncFor)):
        return _names(node.target, name)
    if isinstance(node, (ast.With, ast.AsyncWith)):
        return any(item.optional_vars is not None and _names(item.optional_vars, name) for item in node.items)
    return (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Attribute)
        and node.func.attr in DICT_MUTATORS
        and isinstance(node.func.value, ast.Name)
        and node.func.value.id == name
    )


def _bindings(node: ast.AST) -> Iterator[Binding]:
    if isinstance(node, ast.Assign):
        for target in node.targets:
            yield Binding(target, node.value)
    elif isinstance(node, ast.AnnAssign):
        yield Binding(node.target, node.value)
    elif isinstance(node, ast.NamedExpr):
        yield Binding(node.target, node.value)


def _adapter_built_name(name: str, scope: ast.AST) -> bool:
    if _is_parameter(name, scope):
        return False
    bound = False
    for node in ast.walk(scope):
        if _mutates(node, name):
            return False
        for binding in _bindings(node):
            if _subscripts(binding.target, name):
                return False
            if not _names(binding.target, name):
                continue
            if not (isinstance(binding.target, ast.Name) and _is_adapter_build(binding.value)):
                return False
            bound = True
    return bound


def _typed_child_env(scoped: ScopedKeyword) -> bool:
    value = scoped.keyword.value
    if value is None or isinstance(value, ast.Constant) and value.value is None:
        return True
    if _is_adapter_build(value):
        return True
    if isinstance(value, ast.Name) and _is_parameter(value.id, scoped.scope):
        return True
    return isinstance(value, ast.Name) and _adapter_built_name(value.id, scoped.scope)


# stringly: edge
def _is_os_module(name: str | None) -> bool:
    return name == "os"


def python_count(source: str) -> int:
    if "env" not in source:
        return 0
    try:
        tree = ast.parse(source)
    except (SyntaxError, ValueError):
        return 0
    imported: set[str] = set()
    os_attr_count = 0
    load_names: list[str] = []
    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom) and _is_os_module(node.module):
            for alias in node.names:
                if alias.name in PY_OS_ENV_NAMES:
                    imported.add(alias.asname or alias.name)
        elif (
            isinstance(node, ast.Attribute)
            and node.attr in PY_OS_ENV_NAMES
            and isinstance(node.value, ast.Name)
            and _is_os_module(node.value.id)
        ):
            os_attr_count += 1
        elif isinstance(node, ast.Name) and isinstance(node.ctx, ast.Load):
            load_names.append(node.id)
    found = os_attr_count + sum(1 for name in load_names if name in imported)
    if "env=" in source or "env =" in source:
        found += sum(1 for scoped in _env_keywords(tree, tree) if not _typed_child_env(scoped))
    return found


def is_scanned(path: str) -> bool:
    if path in ADAPTERS or not path.startswith(SCANNED_PREFIXES):
        return False
    posix = PurePosixPath(path)
    if any(part in EXCLUDED_DIR_NAMES for part in posix.parts[:-1]):
        return False
    if posix.suffix == ".rs":
        return True
    if posix.suffix == ".py":
        name = posix.name
        return not (name.startswith("test_") or name.endswith("_test.py") or "fixtures" in posix.parts)
    return False


def count_source(path: str, source: str) -> int:
    if path in ADAPTERS:
        return 0
    suffix = PurePosixPath(path).suffix
    if suffix == ".rs":
        return rust_count(source)
    if suffix == ".py":
        return python_count(source)
    return 0


def tracked_sources(root: Path = ROOT) -> list[str]:
    result = subprocess.run(
        ["git", "-C", str(root), "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
        check=True,
        capture_output=True,
    )
    entries = [raw.decode("utf-8", errors="replace") for raw in result.stdout.split(b"\0") if raw]
    out: list[str] = []
    for rel in sorted(set(entries)):
        if is_scanned(rel) and (root / rel).is_file():
            out.append(rel)
    return out


def inventory(root: Path = ROOT) -> list[InventoryRow]:
    rows: list[InventoryRow] = []
    for rel in tracked_sources(root):
        try:
            text = (root / rel).read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        found = count_source(rel, text)
        if found:
            rows.append(InventoryRow(path=rel, count=found))
    rows.sort(key=lambda row: (-row.count, row.path))
    return rows


def extract_rust_env_keys(source: str) -> set[str]:
    return {match.group(2) for match in RUST_KEY_MAPPING_RE.finditer(source)}


def extract_python_env_keys(source: str) -> set[str]:
    tree = ast.parse(source)
    keys: set[str] = set()
    for node in tree.body:
        if isinstance(node, ast.ClassDef) and node.name == "EnvKey":
            for stmt in node.body:
                if (
                    isinstance(stmt, ast.Assign)
                    and isinstance(stmt.value, ast.Constant)
                    and isinstance(stmt.value.value, str)
                ):
                    keys.add(stmt.value.value)
    return keys


def _extract_registered_names(raw: object, env_json_path: Path) -> tuple[set[str], list[str]]:
    if not isinstance(raw, Mapping) or not isinstance(raw.get("keys"), list):
        return set(), [f"{env_json_path}: root must be an object with a 'keys' list"]
    errors: list[str] = []
    names: list[str] = []
    for entry in raw["keys"]:
        if not isinstance(entry, Mapping) or not isinstance(entry.get("name"), str):
            errors.append(f"{env_json_path}: every key entry must be an object with string 'name'")
            continue
        names.append(entry["name"])
    if names != sorted(set(names)):
        errors.append(f"{env_json_path}: 'keys' must be unique and sorted alphabetically by 'name'")
    return set(names), errors


def verify_env_json_contract(
    env_json_path: Path = ENV_JSON_PATH,
    rust_env_path: Path = RUST_ENV_PATH,
    py_env_path: Path = PY_ENV_PATH,
) -> list[str]:
    """Validate docs/env.json schema, ordering, and registration of every EnvKey."""
    if not env_json_path.is_file():
        return [f"missing {env_json_path}"]
    try:
        raw = json.loads(env_json_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        return [f"invalid {env_json_path}: {error}"]
    registered, errors = _extract_registered_names(raw, env_json_path)
    if rust_env_path.is_file():
        missing_rust = sorted(extract_rust_env_keys(rust_env_path.read_text(encoding="utf-8")) - registered)
        if missing_rust:
            errors.append(f"src/env.rs keys missing from docs/env.json: {', '.join(missing_rust)}")
    if py_env_path.is_file():
        missing_py = sorted(extract_python_env_keys(py_env_path.read_text(encoding="utf-8")) - registered)
        if missing_py:
            errors.append(f"ci/_env.py keys missing from docs/env.json: {', '.join(missing_py)}")
    return errors


def load_baseline(path: Path = BASELINE_PATH) -> dict[str, int]:
    if not path.is_file():
        return {}
    raw = json.loads(path.read_text(encoding="utf-8"))
    files = raw.get("files") if isinstance(raw, Mapping) else {}
    if not isinstance(files, Mapping):
        return {}
    return {str(k): int(v) for k, v in files.items() if isinstance(k, str) and isinstance(v, int)}


def write_baseline(rows: list[InventoryRow], path: Path = BASELINE_PATH) -> None:
    payload = {
        "_comment": (
            "Shrink-only raw environment access ratchet (ENV-01..06, forge-ci/kernal-api#759). "
            "Counts may only decrease; new files start at 0. "
            "Regenerate with `python3 ci/env_access_ratchet.py --update-baseline`."
        ),
        "files": {row.path: row.count for row in sorted(rows, key=lambda r: r.path)},
    }
    path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def check_against_baseline(rows: list[InventoryRow], baseline: Mapping[str, int]) -> tuple[list[str], list[str]]:
    current = {row.path: row.count for row in rows}
    violations: list[str] = []
    stale: list[str] = []
    for path, count in sorted(current.items()):
        allowed = baseline.get(path, 0)
        if count > allowed:
            violations.append(
                f"{path}: raw env access {allowed} -> {count} (use src/env.rs EnvKey or ci/_env.py EnvKey)"
            )
    for path, allowed in sorted(baseline.items()):
        count = current.get(path, 0)
        if count < allowed:
            stale.append(f"{path}: baseline can drop {allowed} -> {count}")
    return violations, stale


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--list", dest="list_all", action="store_true", help="print per-file inventory and exit 0")
    parser.add_argument("--update-baseline", action="store_true", help="write current counts as shrink-only baseline")
    args = parser.parse_args(argv)

    rows = inventory(ROOT)
    if args.list_all:
        print(f"env_access_ratchet: {sum(r.count for r in rows)} raw sites in {len(rows)} files")
        for row in rows:
            print(f"  {row.count:5d} {row.path}")
        return 0

    contract_errors = verify_env_json_contract()
    if args.update_baseline:
        if contract_errors:
            for err in contract_errors:
                print(f"env_access_ratchet: {err}", file=sys.stderr)
            return 1
        write_baseline(rows, BASELINE_PATH)
        print(f"env_access_ratchet: wrote baseline ({sum(r.count for r in rows)} sites in {len(rows)} files)")
        return 0

    baseline = load_baseline(BASELINE_PATH)
    violations, stale = check_against_baseline(rows, baseline)
    all_errors = [*contract_errors, *violations]
    for err in all_errors:
        print(f"  {err}", file=sys.stderr)
    for note in stale:
        print(f"  stale: {note}", file=sys.stderr)
    if stale:
        print("env_access_ratchet: run `python3 ci/env_access_ratchet.py --update-baseline`", file=sys.stderr)
    if all_errors or stale:
        print("env_access_ratchet: FAIL (ENV-01..06 / GEN-035)", file=sys.stderr)
        return 1
    py_sites = sum(r.count for r in rows if r.path.endswith(".py"))
    rs_sites = sum(r.count for r in rows if r.path.endswith(".rs"))
    print(f"env_access_ratchet: ok (docs/env.json valid; {rs_sites} baselined Rust sites, {py_sites} Python sites)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
