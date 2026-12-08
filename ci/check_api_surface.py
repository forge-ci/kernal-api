#!/usr/bin/env python3
"""Public API surface preservation lint for kernal-api.

Generates compiler-exact rustdoc JSON on the pinned Dylint nightly toolchain
and renders every reachable public item (modules, re-exports, structs, fields,
enums, variants, unions, traits, associated items, functions, methods,
inherent/trait/auto-trait impls, type aliases, constants, statics, macros,
generics, where clauses, and ``#[non_exhaustive]``) into a canonical,
line-sorted snapshot.

Comparing the rendered surface against the committed baselines in
``ci/api_surface_default.txt`` and ``ci/api_surface_all_features.txt`` ensures
internal dependency refactors never alter the public API consumed by
downstream crates (zccache, fbuild, soldr).
"""

from __future__ import annotations

import argparse
import difflib
import json
import re
import subprocess
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent.parent
BOUNDARY_TOOLCHAIN_TOML = ROOT / "dylints" / "kernal_api_platform_boundary" / "rust-toolchain.toml"
DOC_JSON_PATH = ROOT / "target" / "doc" / "kernal_api.json"

PROFILES: dict[str, tuple[tuple[str, ...], Path]] = {
    "default": (("--no-default-features",), ROOT / "ci" / "api_surface_default.txt"),
    "all-features": (("--all-features",), ROOT / "ci" / "api_surface_all_features.txt"),
}

STABLE_AUTO_TRAITS = frozenset({"Send", "Sync", "Unpin", "UnwindSafe", "RefUnwindSafe"})
PRIMITIVE_OR_SIMPLE_TYPES = frozenset({"primitive", "generic"})


def pinned_nightly_toolchain() -> str:
    text = BOUNDARY_TOOLCHAIN_TOML.read_text(encoding="utf-8")
    match = re.search(r'(?m)^channel = "(.*)"$', text)
    if not match:
        raise SystemExit(f"api surface: no channel in {BOUNDARY_TOOLCHAIN_TOML}")
    return match.group(1)


def generate_rustdoc_json(feature_args: tuple[str, ...], toolchain: str) -> dict[str, Any]:
    cmd = [
        "soldr",
        "cargo",
        f"+{toolchain}",
        "rustdoc",
        "--locked",
        "--lib",
        *feature_args,
        "--",
        "--cap-lints",
        "allow",
        "-Z",
        "unstable-options",
        "--output-format",
        "json",
    ]
    result = subprocess.run(cmd, cwd=ROOT, text=True, capture_output=True, check=False)
    if result.returncode != 0:
        raise SystemExit(
            f"api surface: {' '.join(cmd)} failed (exit {result.returncode})\nstderr:\n{result.stderr or '(empty)'}"
        )
    if not DOC_JSON_PATH.is_file():
        raise SystemExit(f"api surface: expected rustdoc JSON at {DOC_JSON_PATH}")
    return json.loads(DOC_JSON_PATH.read_text(encoding="utf-8"))


class ApiRenderer:
    """Render rustdoc JSON into canonical, deterministic public API lines."""

    def __init__(self, doc: dict[str, Any]) -> None:
        self.index: dict[str, dict[str, Any]] = {str(k): v for k, v in doc.get("index", {}).items()}
        self.paths: dict[str, dict[str, Any]] = {str(k): v for k, v in doc.get("paths", {}).items()}
        self.root_id = str(doc["root"])
        self.public_paths: dict[str, str] = {}
        self.lines: set[str] = set()
        self._visited_walks: set[tuple[str, str]] = set()

    def render(self) -> list[str]:
        root = self.index[self.root_id]
        crate_name = root.get("name") or "kernal_api"
        self._collect_public_paths(self.root_id, crate_name)
        self._visited_walks.clear()
        self._walk_module(self.root_id, crate_name)
        return sorted(self.lines)

    def _collect_public_paths(self, mod_id: str, prefix: str) -> None:
        key = (mod_id, prefix)
        if key in self._visited_walks:
            return
        self._visited_walks.add(key)
        item = self.index.get(mod_id)
        if not item:
            return
        self._record_public_path(mod_id, prefix)
        mod = item.get("inner", {}).get("module")
        if not mod:
            return
        for child_id in mod.get("items", []):
            self._collect_child_path(str(child_id), prefix)

    def _collect_child_path(self, child_id: str, prefix: str) -> None:
        child = self.index.get(child_id)
        if not child:
            return
        inner = child.get("inner", {})
        if "use" in inner:
            self._collect_use_path(inner["use"], prefix)
            return
        name = child.get("name")
        if not name:
            return
        full = f"{prefix}::{name}"
        self._record_public_path(child_id, full)
        if "module" in inner:
            self._collect_public_paths(child_id, full)

    def _collect_use_path(self, use_inner: dict[str, Any], prefix: str) -> None:
        target_id = use_inner.get("id")
        if target_id is None:
            return
        tid = str(target_id)
        target = self.index.get(tid)
        if not target:
            return
        if use_inner.get("is_glob"):
            self._collect_public_paths(tid, prefix)
            return
        alias = use_inner.get("name") or target.get("name")
        if not alias:
            return
        full = f"{prefix}::{alias}"
        self._record_public_path(tid, full)
        if "module" in target.get("inner", {}):
            self._collect_public_paths(tid, full)

    def _record_public_path(self, item_id: str, path: str) -> None:
        existing = self.public_paths.get(item_id)
        if existing is None or (path.count("::"), path) < (existing.count("::"), existing):
            self.public_paths[item_id] = path

    def _walk_module(self, mod_id: str, prefix: str) -> None:
        key = (mod_id, prefix)
        if key in self._visited_walks:
            return
        self._visited_walks.add(key)
        item = self.index.get(mod_id)
        if not item:
            return
        mod = item.get("inner", {}).get("module")
        if not mod:
            return
        if not mod.get("is_crate"):
            self.lines.add(f"pub mod {prefix}")
        for child_id in mod.get("items", []):
            self._emit_child(str(child_id), prefix)

    def _emit_child(self, child_id: str, prefix: str) -> None:
        child = self.index.get(child_id)
        if not child:
            return
        inner = child.get("inner", {})
        if "use" in inner:
            self._emit_use(inner["use"], prefix)
            return
        name = child.get("name")
        if not name:
            return
        self._emit_item(child_id, child, f"{prefix}::{name}")

    def _emit_use(self, use_inner: dict[str, Any], prefix: str) -> None:
        target_id = use_inner.get("id")
        if target_id is None:
            return
        tid = str(target_id)
        target = self.index.get(tid)
        if not target:
            if not use_inner.get("is_glob") and use_inner.get("name"):
                source = use_inner.get("source", "")
                self.lines.add(f"pub use {source} as {prefix}::{use_inner['name']}")
            return
        if use_inner.get("is_glob"):
            self._walk_module(tid, prefix)
            return
        alias = use_inner.get("name") or target.get("name")
        if alias:
            self._emit_item(tid, target, f"{prefix}::{alias}")

    def _emit_item(self, item_id: str, item: dict[str, Any], path: str) -> None:
        inner = item.get("inner", {})
        if "module" in inner:
            self._walk_module(item_id, path)
            return
        handlers = {
            "struct": self._emit_struct,
            "enum": self._emit_enum,
            "union": self._emit_union,
            "trait": self._emit_trait,
        }
        for kind, handler in handlers.items():
            if kind in inner:
                handler(item, inner[kind], path)
                return
        self._emit_leaf_item(inner, path)

    def _emit_leaf_item(self, inner: dict[str, Any], path: str) -> None:
        if "function" in inner:
            self.lines.add(f"pub {self._fmt_function(path, inner['function'])}")
        elif "type_alias" in inner:
            self._emit_type_alias(inner["type_alias"], path)
        elif "constant" in inner:
            ty = self._fmt_type(inner["constant"]["type"])
            self.lines.add(f"pub const {path}: {ty}")
        elif "static" in inner:
            st = inner["static"]
            mut = "mut " if st.get("is_mutable") else ""
            self.lines.add(f"pub static {mut}{path}: {self._fmt_type(st['type'])}")
        elif "macro" in inner or "proc_macro" in inner:
            self.lines.add(f"pub macro {path}!")

    def _non_exhaustive_tag(self, item: dict[str, Any]) -> str:
        for attr in item.get("attrs", []):
            if attr == "non_exhaustive" or (isinstance(attr, dict) and "non_exhaustive" in attr):
                return " #[non_exhaustive]"
        return ""

    def _emit_struct(self, item: dict[str, Any], st: dict[str, Any], path: str) -> None:
        gen, where = self._fmt_generics(st.get("generics"))
        tag = self._non_exhaustive_tag(item)
        kind = st.get("kind")
        if kind == "unit":
            self.lines.add(f"pub struct {path}{gen}{where}{tag}")
        elif isinstance(kind, dict) and "tuple" in kind:
            fields = [
                f"pub {self._fmt_type(self.index[str(fid)]['inner']['struct_field'])}"
                if fid is not None and str(fid) in self.index
                else "_"
                for fid in kind["tuple"]
            ]
            self.lines.add(f"pub struct {path}{gen}({', '.join(fields)}){where}{tag}")
        elif isinstance(kind, dict) and "plain" in kind:
            plain = kind["plain"]
            stripped = " /* private fields */" if plain.get("has_stripped_fields") else ""
            self.lines.add(f"pub struct {path}{gen}{where}{tag}{stripped}")
            for fid in plain.get("fields", []):
                field = self.index.get(str(fid))
                if field and field.get("name"):
                    fty = self._fmt_type(field["inner"]["struct_field"])
                    self.lines.add(f"pub field {path}.{field['name']}: {fty}")
        self._emit_impls(st.get("impls", []), path)

    def _emit_enum(self, item: dict[str, Any], en: dict[str, Any], path: str) -> None:
        gen, where = self._fmt_generics(en.get("generics"))
        tag = self._non_exhaustive_tag(item)
        self.lines.add(f"pub enum {path}{gen}{where}{tag}")
        for vid in en.get("variants", []):
            var = self.index.get(str(vid))
            if var and var.get("name"):
                self._emit_variant(var, f"{path}::{var['name']}")
        self._emit_impls(en.get("impls", []), path)

    def _emit_variant(self, var: dict[str, Any], vpath: str) -> None:
        vinner = var["inner"]["variant"]
        tag = self._non_exhaustive_tag(var)
        kind = vinner.get("kind")
        if kind == "plain":
            self.lines.add(f"pub variant {vpath}{tag}")
        elif isinstance(kind, dict) and "tuple" in kind:
            elems = [
                self._fmt_type(self.index[str(fid)]["inner"]["struct_field"])
                if fid is not None and str(fid) in self.index
                else "_"
                for fid in kind["tuple"]
            ]
            self.lines.add(f"pub variant {vpath}({', '.join(elems)}){tag}")
        elif isinstance(kind, dict) and "struct" in kind:
            st_kind = kind["struct"]
            fields = []
            for fid in st_kind.get("fields", []):
                field = self.index.get(str(fid))
                if field and field.get("name"):
                    fields.append(f"{field['name']}: {self._fmt_type(field['inner']['struct_field'])}")
            if st_kind.get("has_stripped_fields"):
                fields.append("..")
            self.lines.add(f"pub variant {vpath} {{ {', '.join(fields)} }}{tag}")

    def _emit_union(self, item: dict[str, Any], un: dict[str, Any], path: str) -> None:
        gen, where = self._fmt_generics(un.get("generics"))
        tag = self._non_exhaustive_tag(item)
        self.lines.add(f"pub union {path}{gen}{where}{tag}")
        for fid in un.get("fields", []):
            field = self.index.get(str(fid))
            if field and field.get("name"):
                fty = self._fmt_type(field["inner"]["struct_field"])
                self.lines.add(f"pub field {path}.{field['name']}: {fty}")
        self._emit_impls(un.get("impls", []), path)

    def _emit_trait(self, item: dict[str, Any], tr: dict[str, Any], path: str) -> None:
        gen, where = self._fmt_generics(tr.get("generics"))
        prefix = "pub "
        if tr.get("is_unsafe"):
            prefix += "unsafe "
        if tr.get("is_auto"):
            prefix += "auto "
        bounds = self._fmt_bounds(tr.get("bounds", []))
        bound_str = f": {bounds}" if bounds else ""
        self.lines.add(f"{prefix}trait {path}{gen}{bound_str}{where}")
        for iid in tr.get("items", []):
            sub = self.index.get(str(iid))
            if sub and sub.get("name"):
                self._emit_assoc_item(sub, f"{path}::{sub['name']}", prefix="trait_item")

    def _emit_type_alias(self, ta: dict[str, Any], path: str) -> None:
        gen, where = self._fmt_generics(ta.get("generics"))
        target = self._fmt_type(ta["type"])
        self.lines.add(f"pub type {path}{gen}{where} = {target}")

    def _emit_impls(self, impl_ids: list[Any], owner_path: str) -> None:
        for iid in impl_ids:
            imp_item = self.index.get(str(iid))
            if not imp_item:
                continue
            imp = imp_item.get("inner", {}).get("impl")
            if not imp or imp.get("blanket_impl") is not None:
                continue
            if imp.get("is_synthetic"):
                self._emit_synthetic_impl(imp, owner_path)
                continue
            self._emit_explicit_impl(imp, owner_path)

    def _emit_synthetic_impl(self, imp: dict[str, Any], owner_path: str) -> None:
        tr = imp.get("trait")
        if not tr:
            return
        trait_short = tr.get("path", "").rsplit("::", 1)[-1]
        if trait_short not in STABLE_AUTO_TRAITS:
            return
        neg = "!" if imp.get("is_negative") else ""
        gen, where = self._fmt_generics(imp.get("generics"))
        self.lines.add(f"auto impl{gen} {neg}{trait_short} for {owner_path}{where}")

    def _emit_explicit_impl(self, imp: dict[str, Any], owner_path: str) -> None:
        gen, where = self._fmt_generics(imp.get("generics"))
        tr = imp.get("trait")
        if tr is not None:
            uns = "unsafe " if imp.get("is_unsafe") else ""
            neg = "!" if imp.get("is_negative") else ""
            tr_str = self._fmt_resolved_path(tr)
            for_ty = self._fmt_type(imp["for"])
            self.lines.add(f"{uns}impl{gen} {neg}{tr_str} for {for_ty}{where}")
            return
        for mid in imp.get("items", []):
            sub = self.index.get(str(mid))
            if sub and sub.get("name"):
                self._emit_assoc_item(sub, f"{owner_path}::{sub['name']}", prefix="pub", impl_gen=(gen, where))

    def _emit_assoc_item(
        self,
        sub: dict[str, Any],
        full_name: str,
        *,
        prefix: str,
        impl_gen: tuple[str, str] = ("", ""),
    ) -> None:
        inner = sub.get("inner", {})
        igen, iwhere = impl_gen
        gen_tag = f" [impl{igen}{iwhere}]" if igen or iwhere else ""
        if "function" in inner:
            self.lines.add(f"{prefix} {self._fmt_function(full_name, inner['function'])}{gen_tag}")
        elif "assoc_const" in inner:
            ac = inner["assoc_const"]
            self.lines.add(f"{prefix} const {full_name}: {self._fmt_type(ac['type'])}{gen_tag}")
        elif "assoc_type" in inner:
            at = inner["assoc_type"]
            agen, awhere = self._fmt_generics(at.get("generics"))
            bounds = self._fmt_bounds(at.get("bounds", []))
            bstr = f": {bounds}" if bounds else ""
            tstr = f" = {self._fmt_type(at['type'])}" if at.get("type") else ""
            self.lines.add(f"{prefix} type {full_name}{agen}{bstr}{tstr}{awhere}{gen_tag}")

    def _fmt_function(self, path: str, fn: dict[str, Any]) -> str:
        hdr = fn.get("header", {})
        quals = []
        if hdr.get("is_const"):
            quals.append("const")
        if hdr.get("is_async"):
            quals.append("async")
        if hdr.get("is_unsafe"):
            quals.append("unsafe")
        abi = hdr.get("abi")
        if abi and abi != "Rust":
            quals.append(f'extern "{abi}"')
        qstr = (" ".join(quals) + " ") if quals else ""
        gen, where = self._fmt_generics(fn.get("generics"))
        sig = fn.get("sig", {})
        params = [f"{pname}: {self._fmt_type(pty)}" for pname, pty in sig.get("inputs", [])]
        if sig.get("is_c_variadic"):
            params.append("...")
        ret = f" -> {self._fmt_type(sig['output'])}" if sig.get("output") else ""
        return f"{qstr}fn {path}{gen}({', '.join(params)}){ret}{where}"

    def _fmt_generics(self, generics: dict[str, Any] | None) -> tuple[str, str]:
        if not generics:
            return "", ""
        params = [self._fmt_generic_param(p) for p in generics.get("params", [])]
        params = [p for p in params if p]
        gen_str = f"<{', '.join(params)}>" if params else ""
        preds = [self._fmt_where_predicate(wp) for wp in generics.get("where_predicates", [])]
        preds = [p for p in preds if p]
        where_str = f" where {', '.join(preds)}" if preds else ""
        return gen_str, where_str

    def _fmt_generic_param(self, param: dict[str, Any]) -> str:
        name = param.get("name", "")
        kind = param.get("kind", {})
        if "lifetime" in kind:
            outlives = kind["lifetime"].get("outlives", [])
            return f"{name}: {' + '.join(outlives)}" if outlives else name
        if "type" in kind:
            tk = kind["type"]
            if tk.get("is_synthetic"):
                return ""
            bounds = self._fmt_bounds(tk.get("bounds", []))
            res = f"{name}: {bounds}" if bounds else name
            if tk.get("default"):
                res += f" = {self._fmt_type(tk['default'])}"
            return res
        if "const" in kind:
            ck = kind["const"]
            res = f"const {name}: {self._fmt_type(ck['type'])}"
            if ck.get("default"):
                res += f" = {ck['default']}"
            return res
        return name

    def _fmt_where_predicate(self, wp: dict[str, Any]) -> str:
        if "bound_predicate" in wp:
            bp = wp["bound_predicate"]
            hrtb = self._fmt_hrtb(bp.get("generic_params", []))
            ty = self._fmt_type(bp["type"])
            bounds = self._fmt_bounds(bp.get("bounds", []))
            return f"{hrtb}{ty}: {bounds}"
        if "lifetime_predicate" in wp:
            lp = wp["lifetime_predicate"]
            return f"{lp['lifetime']}: {' + '.join(lp.get('outlives', []))}"
        if "eq_predicate" in wp:
            ep = wp["eq_predicate"]
            rhs = ep["rhs"]
            rhs_str = self._fmt_type(rhs["type"]) if isinstance(rhs, dict) and "type" in rhs else str(rhs)
            return f"{self._fmt_type(ep['lhs'])} == {rhs_str}"
        return ""

    def _fmt_hrtb(self, params: list[dict[str, Any]]) -> str:
        rendered = [self._fmt_generic_param(p) for p in params]
        rendered = [p for p in rendered if p]
        return f"for<{', '.join(rendered)}> " if rendered else ""

    def _fmt_bounds(self, bounds: list[dict[str, Any]]) -> str:
        parts = []
        for bound in bounds:
            if "trait_bound" in bound:
                tb = bound["trait_bound"]
                hrtb = self._fmt_hrtb(tb.get("generic_params", []))
                mod = tb.get("modifier", "none")
                prefix = "?" if mod == "maybe" else ("~const " if mod == "maybe_const" else "")
                parts.append(f"{hrtb}{prefix}{self._fmt_resolved_path(tb['trait'])}")
            elif "outlives" in bound:
                parts.append(bound["outlives"])
            elif "use" in bound:
                parts.append(f"use<{', '.join(bound['use'])}>")
        return " + ".join(parts)

    def _fmt_resolved_path(self, rp: dict[str, Any]) -> str:
        item_id = rp.get("id")
        sid = str(item_id) if item_id is not None else ""
        if sid in self.public_paths:
            base = self.public_paths[sid]
        elif sid in self.paths:
            base = "::".join(self.paths[sid].get("path", [])) or rp.get("path", "")
        else:
            base = rp.get("path", "")
        args = rp.get("args")
        if not args:
            return base
        return f"{base}{self._fmt_generic_args(args)}"

    def _fmt_generic_args(self, args: dict[str, Any]) -> str:
        if "angle_bracketed" in args:
            ab = args["angle_bracketed"]
            items = [self._fmt_generic_arg(a) for a in ab.get("args", [])]
            items.extend(self._fmt_assoc_constraint(c) for c in ab.get("constraints", []))
            items = [i for i in items if i]
            return f"<{', '.join(items)}>" if items else ""
        if "parenthesized" in args:
            pa = args["parenthesized"]
            ins = ", ".join(self._fmt_type(t) for t in pa.get("inputs", []))
            out = f" -> {self._fmt_type(pa['output'])}" if pa.get("output") else ""
            return f"({ins}){out}"
        return ""

    def _fmt_generic_arg(self, arg: Any) -> str:
        if arg == "infer":
            return "_"
        if not isinstance(arg, dict):
            return str(arg)
        if "lifetime" in arg:
            return arg["lifetime"]
        if "type" in arg:
            return self._fmt_type(arg["type"])
        if "const" in arg:
            c = arg["const"]
            return str(c.get("value") or c.get("expr") or "")
        return ""

    def _fmt_assoc_constraint(self, constraint: dict[str, Any]) -> str:
        name = constraint.get("name", "")
        args = self._fmt_generic_args(constraint["args"]) if constraint.get("args") else ""
        binding = constraint.get("binding", {})
        if "equality" in binding:
            eq = binding["equality"]
            rhs = self._fmt_type(eq["type"]) if "type" in eq else str(eq.get("constant", ""))
            return f"{name}{args} = {rhs}"
        if "constraint" in binding:
            return f"{name}{args}: {self._fmt_bounds(binding['constraint'])}"
        return name

    def _fmt_type(self, ty: Any) -> str:
        if not isinstance(ty, dict):
            return str(ty)
        for kind in PRIMITIVE_OR_SIMPLE_TYPES:
            if kind in ty:
                return str(ty[kind])
        if "resolved_path" in ty:
            return self._fmt_resolved_path(ty["resolved_path"])
        if "borrowed_ref" in ty:
            br = ty["borrowed_ref"]
            lt = f"{br['lifetime']} " if br.get("lifetime") else ""
            mut = "mut " if br.get("is_mutable") else ""
            return f"&{lt}{mut}{self._fmt_type(br['type'])}"
        if "raw_pointer" in ty:
            rp = ty["raw_pointer"]
            qual = "mut" if rp.get("is_mutable") else "const"
            return f"*{qual} {self._fmt_type(rp['type'])}"
        return self._fmt_compound_type(ty)

    def _fmt_compound_type(self, ty: dict[str, Any]) -> str:
        if "slice" in ty:
            return f"[{self._fmt_type(ty['slice'])}]"
        if "array" in ty:
            ar = ty["array"]
            return f"[{self._fmt_type(ar['type'])}; {ar['len']}]"
        if "tuple" in ty:
            elems = [self._fmt_type(e) for e in ty["tuple"]]
            return f"({elems[0]},)" if len(elems) == 1 else f"({', '.join(elems)})"
        if "dyn_trait" in ty:
            return self._fmt_dyn_trait(ty["dyn_trait"])
        if "impl_trait" in ty:
            return f"impl {self._fmt_bounds(ty['impl_trait'])}"
        if "qualified_path" in ty:
            qp = ty["qualified_path"]
            self_ty = self._fmt_type(qp["self_type"])
            tr = self._fmt_resolved_path(qp["trait"]) if qp.get("trait") else ""
            prefix = f"<{self_ty} as {tr}>" if tr else self_ty
            args = self._fmt_generic_args(qp["args"]) if qp.get("args") else ""
            return f"{prefix}::{qp['name']}{args}"
        if "function_pointer" in ty:
            return self._fmt_fn_pointer(ty["function_pointer"])
        if "pat" in ty:
            return self._fmt_type(ty["pat"]["type"])
        return json.dumps(ty, sort_keys=True)

    def _fmt_dyn_trait(self, dt: dict[str, Any]) -> str:
        parts = [
            f"{self._fmt_hrtb(t.get('generic_params', []))}{self._fmt_resolved_path(t['trait'])}"
            for t in dt.get("traits", [])
        ]
        if dt.get("lifetime"):
            parts.append(dt["lifetime"])
        return f"dyn {' + '.join(parts)}"

    def _fmt_fn_pointer(self, fp: dict[str, Any]) -> str:
        hrtb = self._fmt_hrtb(fp.get("generic_params", []))
        hdr = fp.get("header", {})
        uns = "unsafe " if hdr.get("is_unsafe") else ""
        sig = fp.get("sig", {})
        ins = ", ".join(self._fmt_type(pty) for _, pty in sig.get("inputs", []))
        ret = f" -> {self._fmt_type(sig['output'])}" if sig.get("output") else ""
        return f"{hrtb}{uns}fn({ins}){ret}"


def render_api_surface(doc: dict[str, Any]) -> list[str]:
    return ApiRenderer(doc).render()


def diff_surfaces(expected: list[str], actual: list[str], label: str) -> list[str]:
    if expected == actual:
        return []
    return list(
        difflib.unified_diff(
            expected,
            actual,
            fromfile=f"baseline/{label}",
            tofile=f"current/{label}",
            lineterm="",
        )
    )


def check_profile(name: str, *, update: bool, toolchain: str) -> int:
    feature_args, baseline_path = PROFILES[name]
    doc = generate_rustdoc_json(feature_args, toolchain)
    rendered = render_api_surface(doc)
    content = "\n".join(rendered) + "\n"
    if update:
        baseline_path.write_text(content, encoding="utf-8")
        print(f"api surface ({name}): wrote {len(rendered)} items to {baseline_path.relative_to(ROOT)}")
        return 0
    if not baseline_path.is_file():
        print(
            f"api surface ({name}): baseline missing at {baseline_path.relative_to(ROOT)}; "
            f"run with --update to capture it",
            file=sys.stderr,
        )
        return 1
    expected = baseline_path.read_text(encoding="utf-8").splitlines()
    diff = diff_surfaces(expected, rendered, name)
    if diff:
        print(f"api surface ({name}): PUBLIC API CHANGED!", file=sys.stderr)
        print("\n".join(diff[:200]), file=sys.stderr)
        if len(diff) > 200:
            print(f"... ({len(diff) - 200} more diff lines truncated)", file=sys.stderr)
        return 1
    print(f"api surface ({name}): OK ({len(rendered)} items match baseline)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Verify kernal-api public API surface against baseline")
    parser.add_argument(
        "--profile",
        choices=("all", *PROFILES.keys()),
        default="all",
        help="Which feature profile(s) to check (default: all)",
    )
    parser.add_argument(
        "--update",
        action="store_true",
        help="Regenerate committed API surface baseline file(s)",
    )
    args = parser.parse_args(argv)
    toolchain = pinned_nightly_toolchain()
    selected = list(PROFILES.keys()) if args.profile == "all" else [args.profile]
    exit_code = 0
    for profile in selected:
        rc = check_profile(profile, update=args.update, toolchain=toolchain)
        if rc != 0:
            exit_code = rc
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
