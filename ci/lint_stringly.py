#!/usr/bin/env python3
"""Lint: ban stringly-typed closed sets; enums internally, strings at edges (STR-04..06).

Ported from forge-ci/soldr `.github/scripts/lint_stringly.py` with a
shrink-only baseline (`ci/python-stringly-baseline.json`) and zero tolerance
for `STR004` (`Literal["a", "b", ...]`) and `STR005` (`StrEnum` / `(str, Enum)`).

Usage:
    python3 ci/lint_stringly.py                   # check; exit 1 on violations or stale baseline
    python3 ci/lint_stringly.py --update-baseline # lower/drop baseline entries
    python3 ci/lint_stringly.py --report          # print every finding (file:line RULE), exit 0
"""

from __future__ import annotations

import argparse
import ast
import json
import re
import subprocess
import sys
from collections import Counter
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BASELINE = ROOT / "ci" / "python-stringly-baseline.json"
SCOPE = ("python/", "ci/", "scripts/")
RULES = ("STR001", "STR002", "STR003", "STR004", "STR005", "OK")
ZERO_TOLERANCE_RULES = frozenset({"STR004", "STR005"})
ENUM_VALUE_EXEMPT = frozenset({"EnvKey"})

TAG_RE = re.compile(r"^[a-z0-9_:-]+$")
EXPLICIT_CLOSED_TAGS = frozenset({"Windows", "Linux", "macOS", "Darwin", "refs/heads/main"})
TAG_EXCLUDED = frozenset({"__main__"})
FIELD_RE = re.compile(
    r"(^|_)(mode|kind|state|status|phase|tier|policy|reason|outcome|result"
    r"|verdict|trust|severity|class_name|runtime|action|role)$"
)
QUOTED_ALTERNATIVES_RE = re.compile(r"#.*?([\"'][^\"']+[\"'].*?){2,}")
EDGE_MARKER = "# stringly: edge"
OK_MARKER_RE = re.compile(r"#\s*stringly-ok:\s*(\S.*)$")
STRUCT_BASES = frozenset({"NamedTuple", "TypedDict"})
EDGE_FUNC_RE = re.compile(r"^(main|parse_.*)$")
_STR_ANNOTATIONS = frozenset({"str", "str|None", "None|str"})


@dataclass(frozen=True)
class EnumNames:
    all_enums: frozenset[str]
    str_enums: frozenset[str]


@dataclass(frozen=True, order=True)
class Finding:
    line: int
    rule: str


@dataclass(frozen=True)
class CheckResult:
    violations: tuple[str, ...]
    stale: tuple[str, ...]


def is_tag(node: ast.expr) -> bool:
    if not (isinstance(node, ast.Constant) and isinstance(node.value, str)):
        return False
    if node.value in TAG_EXCLUDED:
        return False
    if node.value in EXPLICIT_CLOSED_TAGS:
        return True
    return bool(TAG_RE.match(node.value)) and not node.value.startswith("-")


def _tag_container(node: ast.expr) -> bool:
    return isinstance(node, (ast.Tuple, ast.List, ast.Set)) and any(is_tag(elt) for elt in node.elts)


def _is_const(node: ast.expr) -> bool:
    return isinstance(node, ast.Constant) or (
        isinstance(node, (ast.Tuple, ast.List, ast.Set)) and all(_is_const(elt) for elt in node.elts)
    )


def _name(node: ast.expr) -> str | None:
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        return node.attr
    return None


# stringly: edge
def enum_classes(tree: ast.AST) -> EnumNames:
    enums: set[str] = set()
    strenums: set[str] = set()
    for node in ast.walk(tree):
        if not isinstance(node, ast.ClassDef):
            continue
        bases = {_name(base) for base in node.bases}
        if bases & {"Enum", "IntEnum", "Flag", "IntFlag", "StrEnum"}:
            enums.add(node.name)
        if "StrEnum" in bases or ("str" in bases and "Enum" in bases):
            enums.add(node.name)
            strenums.add(node.name)
    return EnumNames(all_enums=frozenset(enums), str_enums=frozenset(strenums))


# stringly: edge
def _is_struct(node: ast.ClassDef) -> bool:
    for dec in node.decorator_list:
        target = dec.func if isinstance(dec, ast.Call) else dec
        if _name(target) == "dataclass":
            return True
    return any(_name(base) in STRUCT_BASES for base in node.bases)


# stringly: edge
def _is_str_annotation(ann: ast.expr) -> bool:
    if isinstance(ann, ast.Name):
        return ann.id in _STR_ANNOTATIONS
    if isinstance(ann, ast.Constant):
        return isinstance(ann.value, str) and ann.value.replace(" ", "") in _STR_ANNOTATIONS
    if isinstance(ann, ast.BinOp) and isinstance(ann.op, ast.BitOr):
        names = {_name(ann.left), _name(ann.right)}
        return names <= {"str", None} and "str" in names
    if isinstance(ann, ast.Subscript) and _name(ann.value) == "Optional":
        return _is_str_annotation(ann.slice)
    return False


# stringly: edge
def _is_enum_meta_attr(attr: str) -> bool:
    return attr in ("value", "name")


class _Scanner(ast.NodeVisitor):
    def __init__(
        self,
        lines: list[str],
        enums: frozenset[str],
        strenums: frozenset[str],
        known_enums: set[str],
    ) -> None:
        self.lines = lines
        self.strenums = strenums
        self.known_enums = (known_enums | set(enums)) - ENUM_VALUE_EXEMPT
        self.found: list[Finding] = []
        self._edge_depth = 0

    def _add(self, node: ast.AST, rule: str) -> None:
        line = int(getattr(node, "lineno", 0))
        text = self.lines[line - 1] if 0 < line <= len(self.lines) else ""
        if OK_MARKER_RE.search(text):
            self.found.append(Finding(line, "OK"))
        else:
            self.found.append(Finding(line, rule))

    def _def_is_edge(self, node: ast.FunctionDef | ast.AsyncFunctionDef) -> bool:
        if EDGE_FUNC_RE.match(node.name):
            return True
        start = min([node.lineno] + [dec.lineno for dec in node.decorator_list])
        window = self.lines[max(0, start - 2) : node.lineno]
        return any(EDGE_MARKER in line for line in window)

    def _function(self, node: ast.FunctionDef | ast.AsyncFunctionDef) -> None:
        edge = self._def_is_edge(node)
        self._edge_depth += int(edge)
        self.generic_visit(node)
        self._edge_depth -= int(edge)

    visit_FunctionDef = _function
    visit_AsyncFunctionDef = _function

    def visit_ClassDef(self, node: ast.ClassDef) -> None:
        bases = {_name(base) for base in node.bases}
        if bases & {"StrEnum"} or bases >= {"str", "Enum"}:
            self._add(node, "STR005")
        if _is_struct(node):
            for stmt in node.body:
                self._struct_field(stmt)
        self.generic_visit(node)

    def _struct_field(self, stmt: ast.stmt) -> None:
        if not (isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name)):
            return
        if not _is_str_annotation(stmt.annotation):
            return
        text = self.lines[stmt.lineno - 1] if stmt.lineno <= len(self.lines) else ""
        if FIELD_RE.search(stmt.target.id) or QUOTED_ALTERNATIVES_RE.search(text):
            self._add(stmt, "STR002")

    def visit_Compare(self, node: ast.Compare) -> None:
        if self._edge_depth == 0:
            self._compare(node)
        self.generic_visit(node)

    def visit_MatchValue(self, node: ast.MatchValue) -> None:
        if self._edge_depth == 0 and is_tag(node.value):
            self._add(node, "STR001")
        self.generic_visit(node)

    def _compare(self, node: ast.Compare) -> None:
        left = node.left
        for op, right in zip(node.ops, node.comparators, strict=True):
            pair = (left, right)
            left = right
            if isinstance(op, (ast.Eq, ast.NotEq)):
                lit, other = (pair[0], pair[1]) if is_tag(pair[0]) else (pair[1], pair[0])
                if not is_tag(lit) or _is_const(other):
                    continue
                if self._strenum_member(other):
                    self._add(node, "STR005")
                else:
                    self._add(node, "STR001")
            elif isinstance(op, (ast.In, ast.NotIn)):
                if (is_tag(pair[0]) and not _is_const(pair[1])) or (_tag_container(pair[1]) and not _is_const(pair[0])):
                    self._add(node, "STR001")

    def _strenum_member(self, node: ast.expr) -> bool:
        return isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name) and node.value.id in self.strenums

    def visit_Attribute(self, node: ast.Attribute) -> None:
        if (
            self._edge_depth == 0
            and _is_enum_meta_attr(node.attr)
            and isinstance(node.value, ast.Attribute)
            and isinstance(node.value.value, ast.Name)
            and node.value.value.id in self.known_enums
            and isinstance(node.ctx, ast.Load)
        ):
            self._add(node, "STR003")
        self.generic_visit(node)

    def visit_Subscript(self, node: ast.Subscript) -> None:
        if _name(node.value) == "Literal":
            elts = list(node.slice.elts) if isinstance(node.slice, ast.Tuple) else [node.slice]
            if sum(isinstance(elt, ast.Constant) and isinstance(elt.value, str) for elt in elts) >= 2:
                self._add(node, "STR004")
        self.generic_visit(node)


def scan_text(text: str, known_enums: set[str] | None = None) -> list[Finding]:
    try:
        tree = ast.parse(text)
    except SyntaxError:
        return []
    enum_names = enum_classes(tree)
    scanner = _Scanner(text.splitlines(), enum_names.all_enums, enum_names.str_enums, known_enums or set())
    scanner.visit(tree)
    return sorted(scanner.found)


def is_in_scope(rel_path: str) -> bool:
    if not rel_path.endswith(".py") or not rel_path.startswith(SCOPE):
        return False
    parts = Path(rel_path).parts
    if "fixtures" in parts:
        return False
    name = Path(rel_path).name
    return not (name.startswith("test_") or name.endswith("_test.py"))


def tracked_python(root: Path = ROOT) -> list[str]:
    result = subprocess.run(
        ["git", "-C", str(root), "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
        check=True,
        capture_output=True,
    )
    entries = [raw.decode("utf-8", errors="replace") for raw in result.stdout.split(b"\0") if raw]
    return [rel for rel in sorted(set(entries)) if is_in_scope(rel) and (root / rel).is_file()]


def scan(root: Path = ROOT) -> dict[str, tuple[Finding, ...]]:
    sources: dict[str, str] = {}
    for rel in tracked_python(root):
        try:
            sources[rel] = (root / rel).read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError):
            continue
    known: set[str] = set()
    for text in sources.values():
        try:
            known |= enum_classes(ast.parse(text)).all_enums
        except SyntaxError:
            continue
    result: dict[str, tuple[Finding, ...]] = {}
    for path, text in sources.items():
        hits = scan_text(text, known)
        if hits:
            result[path] = tuple(hits)
    return result


def to_counts(found: Mapping[str, tuple[Finding, ...]]) -> dict[str, dict[str, int]]:
    out: dict[str, dict[str, int]] = {}
    for path, hits in sorted(found.items()):
        per_rule = Counter(item.rule for item in hits)
        out[path] = {rule: per_rule[rule] for rule in RULES if per_rule[rule]}
    return out


def load_baseline(path: Path = BASELINE) -> dict[str, dict[str, int]]:
    if not path.is_file():
        return {}
    raw = json.loads(path.read_text(encoding="utf-8"))
    files = raw.get("files") if isinstance(raw, Mapping) else {}
    if not isinstance(files, Mapping):
        return {}
    out: dict[str, dict[str, int]] = {}
    for rel, rules in files.items():
        if isinstance(rel, str) and isinstance(rules, Mapping):
            out[rel] = {str(r): int(n) for r, n in rules.items() if isinstance(r, str) and isinstance(n, int)}
    return out


def write_baseline(counts: Mapping[str, Mapping[str, int]], path: Path = BASELINE) -> None:
    filtered = {
        rel: {rule: num for rule, num in sorted(rules.items()) if rule not in ZERO_TOLERANCE_RULES}
        for rel, rules in sorted(counts.items())
    }
    filtered = {rel: rules for rel, rules in filtered.items() if rules}
    payload = {
        "_comment": (
            "Shrink-only Python stringly-typed closed-set ratchet (STR-04..06, forge-ci/ci.yml#767). "
            "Counts may only decrease; new files start at 0; STR004/STR005 are zero-tolerance. "
            "Regenerate with `python3 ci/lint_stringly.py --update-baseline`."
        ),
        "files": filtered,
    }
    path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def check(current: Mapping[str, Mapping[str, int]], baseline: Mapping[str, Mapping[str, int]]) -> CheckResult:
    bad: list[str] = []
    stale: list[str] = []
    for path, rules in sorted(current.items()):
        for rule, n in sorted(rules.items()):
            if rule in ZERO_TOLERANCE_RULES:
                bad.append(f"{path}: {rule} has {n} hit(s) (zero-tolerance)")
                continue
            allowed = baseline.get(path, {}).get(rule, 0)
            if n > allowed:
                bad.append(f"{path}: {rule} has {n} hit(s) (baseline {allowed})")
    for path, rules in sorted(baseline.items()):
        for rule, allowed in sorted(rules.items()):
            if rule in ZERO_TOLERANCE_RULES:
                bad.append(f"{path}: forbidden baseline entry {rule} ({allowed})")
                continue
            n = current.get(path, {}).get(rule, 0)
            if n < allowed:
                stale.append(f"{path}: {rule} {allowed} -> {n}")
    return CheckResult(violations=tuple(bad), stale=tuple(stale))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--report", action="store_true")
    parser.add_argument("--update-baseline", action="store_true")
    args = parser.parse_args(argv)

    found = scan(ROOT)
    if args.report:
        for path, hits in sorted(found.items()):
            for hit in hits:
                print(f"{path}:{hit.line} {hit.rule}")
        return 0

    current = to_counts(found)
    if args.update_baseline:
        write_baseline(current, BASELINE)
        total = sum(sum(r.values()) for r in current.values())
        print(f"lint-stringly: wrote baseline ({len(current)} file(s), {total} hit(s))")
        return 0

    baseline = load_baseline(BASELINE)
    result = check(current, baseline)
    for line in result.violations:
        print(f"  {line}", file=sys.stderr)
    for line in result.stale:
        print(f"  stale baseline: {line}", file=sys.stderr)
    if result.stale:
        print("lint-stringly: run `python3 ci/lint_stringly.py --update-baseline`", file=sys.stderr)
    if result.violations or result.stale:
        print("lint-stringly: FAIL (STR-04..06)", file=sys.stderr)
        return 1
    total = sum(sum(r.values()) for r in current.values())
    print(f"lint-stringly: ok ({total} baselined, 0 STR004/STR005)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
