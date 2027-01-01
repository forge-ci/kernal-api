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
import shlex
import subprocess
import sys
from collections.abc import Mapping
from dataclasses import dataclass
from enum import Enum
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BOUNDARY_TOOLCHAIN_TOML = ROOT / "dylints" / "kernal_api_platform_boundary" / "rust-toolchain.toml"
DOC_JSON_PATH = ROOT / "target" / "doc" / "kernal_api.json"


class ApiProfile(Enum):
    DEFAULT = "default"
    ALL_FEATURES = "all-features"


@dataclass(frozen=True)
class ProfileSpec:
    profile: ApiProfile
    feature_args: tuple[str, ...]
    baseline_path: Path


PROFILES: dict[ApiProfile, ProfileSpec] = {
    ApiProfile.DEFAULT: ProfileSpec(
        profile=ApiProfile.DEFAULT,
        feature_args=("--no-default-features",),
        baseline_path=ROOT / "ci" / "api_surface_default.txt",
    ),
    ApiProfile.ALL_FEATURES: ProfileSpec(
        profile=ApiProfile.ALL_FEATURES,
        feature_args=("--all-features",),
        baseline_path=ROOT / "ci" / "api_surface_all_features.txt",
    ),
}

STABLE_AUTO_TRAITS = frozenset({"Send", "Sync", "Unpin", "UnwindSafe", "RefUnwindSafe"})


class StructKindTag(Enum):
    UNIT = "unit"
    TUPLE = "tuple"
    PLAIN = "plain"
    OTHER = "other"


class VariantKindTag(Enum):
    PLAIN = "plain"
    TUPLE = "tuple"
    STRUCT = "struct"
    OTHER = "other"


class TraitBoundModifier(Enum):
    NONE = "none"
    MAYBE = "maybe"
    MAYBE_CONST = "maybe_const"


@dataclass(frozen=True)
class PathEntry:
    path: tuple[str, ...]


@dataclass(frozen=True)
class RustType:
    """Typed rustdoc type node; all JSON decoding happens at the edge."""

    rendered_simple: str | None = None
    resolved_path: ResolvedPath | None = None
    borrowed_ref: BorrowedRefType | None = None
    raw_pointer: RawPointerType | None = None
    slice_elem: RustType | None = None
    array_type: ArrayType | None = None
    tuple_elems: tuple[RustType, ...] | None = None
    dyn_trait: DynTraitType | None = None
    impl_trait_bounds: tuple[GenericBound, ...] | None = None
    qualified_path: QualifiedPathType | None = None
    function_pointer: FunctionPointerType | None = None
    fallback_json: str = ""


@dataclass(frozen=True)
class BorrowedRefType:
    lifetime: str | None
    is_mutable: bool
    inner: RustType


@dataclass(frozen=True)
class RawPointerType:
    is_mutable: bool
    inner: RustType


@dataclass(frozen=True)
class ArrayType:
    inner: RustType
    length: str


@dataclass(frozen=True)
class DynTraitElement:
    generic_params: tuple[GenericParam, ...]
    trait: ResolvedPath


@dataclass(frozen=True)
class DynTraitType:
    traits: tuple[DynTraitElement, ...]
    lifetime: str | None


@dataclass(frozen=True)
class QualifiedPathType:
    name: str
    args: GenericArgs | None
    self_type: RustType
    trait: ResolvedPath | None


@dataclass(frozen=True)
class FunctionHeader:
    is_const: bool = False
    is_async: bool = False
    is_unsafe: bool = False
    abi: str = "Rust"


@dataclass(frozen=True)
class FunctionParam:
    name: str
    ty: RustType


@dataclass(frozen=True)
class FunctionSig:
    inputs: tuple[FunctionParam, ...]
    output: RustType | None
    is_c_variadic: bool


@dataclass(frozen=True)
class FunctionPointerType:
    generic_params: tuple[GenericParam, ...]
    header: FunctionHeader
    sig: FunctionSig


@dataclass(frozen=True)
class GenericArg:
    infer: bool = False
    lifetime: str | None = None
    ty: RustType | None = None
    const_text: str | None = None
    raw_text: str | None = None


@dataclass(frozen=True)
class AssocConstraint:
    name: str
    args: GenericArgs | None
    eq_type: RustType | None = None
    eq_const: str | None = None
    constraint_bounds: tuple[GenericBound, ...] | None = None


@dataclass(frozen=True)
class GenericArgs:
    angle_args: tuple[GenericArg, ...] | None = None
    angle_constraints: tuple[AssocConstraint, ...] = ()
    paren_inputs: tuple[RustType, ...] | None = None
    paren_output: RustType | None = None


@dataclass(frozen=True)
class ResolvedPath:
    item_id: str | None
    path: str
    args: GenericArgs | None


@dataclass(frozen=True)
class GenericBound:
    trait_generic_params: tuple[GenericParam, ...] = ()
    trait_modifier: TraitBoundModifier = TraitBoundModifier.NONE
    trait_path: ResolvedPath | None = None
    outlives: str | None = None
    use_args: tuple[str, ...] | None = None


@dataclass(frozen=True)
class GenericParam:
    name: str
    is_lifetime: bool = False
    lifetime_outlives: tuple[str, ...] = ()
    is_type: bool = False
    type_is_synthetic: bool = False
    type_bounds: tuple[GenericBound, ...] = ()
    type_default: RustType | None = None
    is_const: bool = False
    const_type: RustType | None = None
    const_default: str | None = None


@dataclass(frozen=True)
class WherePredicate:
    bound_generic_params: tuple[GenericParam, ...] = ()
    bound_type: RustType | None = None
    bound_bounds: tuple[GenericBound, ...] = ()
    lifetime: str | None = None
    lifetime_outlives: tuple[str, ...] = ()
    eq_lhs: RustType | None = None
    eq_rhs_type: RustType | None = None
    eq_rhs_text: str | None = None


@dataclass(frozen=True)
class Generics:
    params: tuple[GenericParam, ...] = ()
    where_predicates: tuple[WherePredicate, ...] = ()


@dataclass(frozen=True)
class ModuleInner:
    is_crate: bool
    items: tuple[str, ...]


@dataclass(frozen=True)
class UseInner:
    target_id: str | None
    source: str
    name: str | None
    is_glob: bool


@dataclass(frozen=True)
class StructInner:
    generics: Generics
    kind: StructKindTag
    tuple_fields: tuple[str | None, ...] = ()
    plain_fields: tuple[str, ...] = ()
    has_stripped_fields: bool = False
    impls: tuple[str, ...] = ()


@dataclass(frozen=True)
class VariantInner:
    kind: VariantKindTag
    tuple_fields: tuple[str | None, ...] = ()
    struct_fields: tuple[str, ...] = ()
    has_stripped_fields: bool = False


@dataclass(frozen=True)
class EnumInner:
    generics: Generics
    variants: tuple[str, ...]
    impls: tuple[str, ...]


@dataclass(frozen=True)
class UnionInner:
    generics: Generics
    fields: tuple[str, ...]
    impls: tuple[str, ...]


@dataclass(frozen=True)
class TraitInner:
    generics: Generics
    is_unsafe: bool
    is_auto: bool
    bounds: tuple[GenericBound, ...]
    items: tuple[str, ...]


@dataclass(frozen=True)
class FunctionInner:
    header: FunctionHeader
    generics: Generics
    sig: FunctionSig


@dataclass(frozen=True)
class TypeAliasInner:
    generics: Generics
    ty: RustType


@dataclass(frozen=True)
class ConstantInner:
    ty: RustType


@dataclass(frozen=True)
class StaticInner:
    is_mutable: bool
    ty: RustType


@dataclass(frozen=True)
class ImplInner:
    generics: Generics
    is_unsafe: bool
    is_negative: bool
    is_synthetic: bool
    has_blanket_impl: bool
    trait: ResolvedPath | None
    for_type: RustType
    items: tuple[str, ...]


@dataclass(frozen=True)
class AssocConstInner:
    ty: RustType


@dataclass(frozen=True)
class AssocTypeInner:
    generics: Generics
    bounds: tuple[GenericBound, ...]
    ty: RustType | None


@dataclass(frozen=True)
class DocItem:
    item_id: str
    name: str | None
    non_exhaustive: bool
    module: ModuleInner | None = None
    use: UseInner | None = None
    struct: StructInner | None = None
    enum: EnumInner | None = None
    variant: VariantInner | None = None
    union: UnionInner | None = None
    trait: TraitInner | None = None
    function: FunctionInner | None = None
    type_alias: TypeAliasInner | None = None
    constant: ConstantInner | None = None
    static: StaticInner | None = None
    is_macro: bool = False
    struct_field: RustType | None = None
    impl: ImplInner | None = None
    assoc_const: AssocConstInner | None = None
    assoc_type: AssocTypeInner | None = None


@dataclass(frozen=True)
class RustdocCrate:
    root_id: str
    index: dict[str, DocItem]
    paths: dict[str, PathEntry]


def _as_map(raw: object) -> Mapping[str, object]:
    return raw if isinstance(raw, Mapping) else {}


def _as_list(raw: object) -> list[object]:
    return raw if isinstance(raw, list) else []


def _as_str(raw: object, default: str = "") -> str:
    return raw if isinstance(raw, str) else default


def _as_opt_str(raw: object) -> str | None:
    return raw if isinstance(raw, str) and raw else None


def _as_bool(raw: object) -> bool:
    return raw is True


def _id_tuple(raw: object) -> tuple[str, ...]:
    return tuple(str(item) for item in _as_list(raw))


def _opt_id_tuple(raw: object) -> tuple[str | None, ...]:
    return tuple(None if item is None else str(item) for item in _as_list(raw))


# stringly: edge
def _parse_modifier(raw: object) -> TraitBoundModifier:
    if raw == "maybe":
        return TraitBoundModifier.MAYBE
    if raw == "maybe_const":
        return TraitBoundModifier.MAYBE_CONST
    return TraitBoundModifier.NONE


# stringly: edge
def parse_rust_type(raw: object) -> RustType:  # noqa: C901 -- Rustdoc type variant decoder.
    if not isinstance(raw, Mapping):
        return RustType(rendered_simple=str(raw))
    if "primitive" in raw:
        return RustType(rendered_simple=str(raw["primitive"]))
    if "generic" in raw:
        return RustType(rendered_simple=str(raw["generic"]))
    if "resolved_path" in raw:
        return RustType(resolved_path=parse_resolved_path(raw["resolved_path"]))
    if "borrowed_ref" in raw:
        br = _as_map(raw["borrowed_ref"])
        return RustType(
            borrowed_ref=BorrowedRefType(
                lifetime=_as_opt_str(br.get("lifetime")),
                is_mutable=_as_bool(br.get("is_mutable")),
                inner=parse_rust_type(br.get("type")),
            )
        )
    if "raw_pointer" in raw:
        rp = _as_map(raw["raw_pointer"])
        return RustType(
            raw_pointer=RawPointerType(
                is_mutable=_as_bool(rp.get("is_mutable")),
                inner=parse_rust_type(rp.get("type")),
            )
        )
    if "slice" in raw:
        return RustType(slice_elem=parse_rust_type(raw["slice"]))
    if "array" in raw:
        ar = _as_map(raw["array"])
        return RustType(array_type=ArrayType(inner=parse_rust_type(ar.get("type")), length=str(ar.get("len", ""))))
    if "tuple" in raw:
        return RustType(tuple_elems=tuple(parse_rust_type(elem) for elem in _as_list(raw["tuple"])))
    if "dyn_trait" in raw:
        dt = _as_map(raw["dyn_trait"])
        traits = tuple(
            DynTraitElement(
                generic_params=tuple(parse_generic_param(p) for p in _as_list(_as_map(t).get("generic_params"))),
                trait=parse_resolved_path(_as_map(t).get("trait")),
            )
            for t in _as_list(dt.get("traits"))
        )
        return RustType(dyn_trait=DynTraitType(traits=traits, lifetime=_as_opt_str(dt.get("lifetime"))))
    if "impl_trait" in raw:
        return RustType(impl_trait_bounds=tuple(parse_generic_bound(b) for b in _as_list(raw["impl_trait"])))
    if "qualified_path" in raw:
        qp = _as_map(raw["qualified_path"])
        return RustType(
            qualified_path=QualifiedPathType(
                name=_as_str(qp.get("name")),
                args=parse_generic_args(qp.get("args")) if qp.get("args") else None,
                self_type=parse_rust_type(qp.get("self_type")),
                trait=parse_resolved_path(qp.get("trait")) if qp.get("trait") else None,
            )
        )
    if "function_pointer" in raw:
        fp = _as_map(raw["function_pointer"])
        return RustType(
            function_pointer=FunctionPointerType(
                generic_params=tuple(parse_generic_param(p) for p in _as_list(fp.get("generic_params"))),
                header=parse_function_header(fp.get("header")),
                sig=parse_function_sig(fp.get("sig")),
            )
        )
    if "pat" in raw:
        return parse_rust_type(_as_map(raw["pat"]).get("type"))
    return RustType(fallback_json=json.dumps(dict(raw), sort_keys=True))


# stringly: edge
def parse_resolved_path(raw: object) -> ResolvedPath:
    rp = _as_map(raw)
    raw_id = rp.get("id")
    return ResolvedPath(
        item_id=None if raw_id is None else str(raw_id),
        path=_as_str(rp.get("path")),
        args=parse_generic_args(rp.get("args")) if rp.get("args") else None,
    )


# stringly: edge
def parse_generic_arg(raw: object) -> GenericArg:
    if raw == "infer":
        return GenericArg(infer=True)
    if not isinstance(raw, Mapping):
        return GenericArg(raw_text=str(raw))
    if "lifetime" in raw:
        return GenericArg(lifetime=_as_str(raw["lifetime"]))
    if "type" in raw:
        return GenericArg(ty=parse_rust_type(raw["type"]))
    if "const" in raw:
        const_map = _as_map(raw["const"])
        val = const_map.get("value") or const_map.get("expr") or ""
        return GenericArg(const_text=str(val))
    return GenericArg()


# stringly: edge
def parse_assoc_constraint(raw: object) -> AssocConstraint:
    c = _as_map(raw)
    binding = _as_map(c.get("binding"))
    eq_type: RustType | None = None
    eq_const: str | None = None
    constraint_bounds: tuple[GenericBound, ...] | None = None
    if "equality" in binding:
        eq = _as_map(binding["equality"])
        if "type" in eq:
            eq_type = parse_rust_type(eq["type"])
        else:
            eq_const = str(eq.get("constant", ""))
    elif "constraint" in binding:
        constraint_bounds = tuple(parse_generic_bound(b) for b in _as_list(binding["constraint"]))
    return AssocConstraint(
        name=_as_str(c.get("name")),
        args=parse_generic_args(c.get("args")) if c.get("args") else None,
        eq_type=eq_type,
        eq_const=eq_const,
        constraint_bounds=constraint_bounds,
    )


# stringly: edge
def parse_generic_args(raw: object) -> GenericArgs:
    args = _as_map(raw)
    if "angle_bracketed" in args:
        ab = _as_map(args["angle_bracketed"])
        return GenericArgs(
            angle_args=tuple(parse_generic_arg(a) for a in _as_list(ab.get("args"))),
            angle_constraints=tuple(parse_assoc_constraint(c) for c in _as_list(ab.get("constraints"))),
        )
    if "parenthesized" in args:
        pa = _as_map(args["parenthesized"])
        return GenericArgs(
            paren_inputs=tuple(parse_rust_type(t) for t in _as_list(pa.get("inputs"))),
            paren_output=parse_rust_type(pa["output"]) if pa.get("output") else None,
        )
    return GenericArgs()


# stringly: edge
def parse_generic_bound(raw: object) -> GenericBound:
    bound = _as_map(raw)
    if "trait_bound" in bound:
        tb = _as_map(bound["trait_bound"])
        return GenericBound(
            trait_generic_params=tuple(parse_generic_param(p) for p in _as_list(tb.get("generic_params"))),
            trait_modifier=_parse_modifier(tb.get("modifier")),
            trait_path=parse_resolved_path(tb.get("trait")),
        )
    if "outlives" in bound:
        return GenericBound(outlives=_as_str(bound["outlives"]))
    if "use" in bound:
        return GenericBound(use_args=tuple(str(u) for u in _as_list(bound["use"])))
    return GenericBound()


# stringly: edge
def parse_generic_param(raw: object) -> GenericParam:
    param = _as_map(raw)
    name = _as_str(param.get("name"))
    kind = _as_map(param.get("kind"))
    if "lifetime" in kind:
        lt = _as_map(kind["lifetime"])
        return GenericParam(
            name=name,
            is_lifetime=True,
            lifetime_outlives=tuple(str(o) for o in _as_list(lt.get("outlives"))),
        )
    if "type" in kind:
        tk = _as_map(kind["type"])
        return GenericParam(
            name=name,
            is_type=True,
            type_is_synthetic=_as_bool(tk.get("is_synthetic")),
            type_bounds=tuple(parse_generic_bound(b) for b in _as_list(tk.get("bounds"))),
            type_default=parse_rust_type(tk["default"]) if tk.get("default") else None,
        )
    if "const" in kind:
        ck = _as_map(kind["const"])
        default_val = ck.get("default")
        return GenericParam(
            name=name,
            is_const=True,
            const_type=parse_rust_type(ck.get("type")),
            const_default=str(default_val) if default_val else None,
        )
    return GenericParam(name=name)


# stringly: edge
def parse_where_predicate(raw: object) -> WherePredicate:
    wp = _as_map(raw)
    if "bound_predicate" in wp:
        bp = _as_map(wp["bound_predicate"])
        return WherePredicate(
            bound_generic_params=tuple(parse_generic_param(p) for p in _as_list(bp.get("generic_params"))),
            bound_type=parse_rust_type(bp.get("type")),
            bound_bounds=tuple(parse_generic_bound(b) for b in _as_list(bp.get("bounds"))),
        )
    if "lifetime_predicate" in wp:
        lp = _as_map(wp["lifetime_predicate"])
        return WherePredicate(
            lifetime=_as_str(lp.get("lifetime")),
            lifetime_outlives=tuple(str(o) for o in _as_list(lp.get("outlives"))),
        )
    if "eq_predicate" in wp:
        ep = _as_map(wp["eq_predicate"])
        rhs = ep.get("rhs")
        if isinstance(rhs, Mapping) and "type" in rhs:
            return WherePredicate(eq_lhs=parse_rust_type(ep.get("lhs")), eq_rhs_type=parse_rust_type(rhs["type"]))
        return WherePredicate(eq_lhs=parse_rust_type(ep.get("lhs")), eq_rhs_text=str(rhs))
    return WherePredicate()


# stringly: edge
def parse_generics(raw: object) -> Generics:
    g = _as_map(raw)
    if not g:
        return Generics()
    return Generics(
        params=tuple(parse_generic_param(p) for p in _as_list(g.get("params"))),
        where_predicates=tuple(parse_where_predicate(wp) for wp in _as_list(g.get("where_predicates"))),
    )


# stringly: edge
def parse_function_header(raw: object) -> FunctionHeader:
    hdr = _as_map(raw)
    return FunctionHeader(
        is_const=_as_bool(hdr.get("is_const")),
        is_async=_as_bool(hdr.get("is_async")),
        is_unsafe=_as_bool(hdr.get("is_unsafe")),
        abi=_as_str(hdr.get("abi"), "Rust"),
    )


# stringly: edge
def parse_function_sig(raw: object) -> FunctionSig:
    sig = _as_map(raw)
    params: list[FunctionParam] = []
    for entry in _as_list(sig.get("inputs")):
        if isinstance(entry, (list, tuple)) and len(entry) == 2:
            params.append(FunctionParam(name=str(entry[0]), ty=parse_rust_type(entry[1])))
    return FunctionSig(
        inputs=tuple(params),
        output=parse_rust_type(sig["output"]) if sig.get("output") else None,
        is_c_variadic=_as_bool(sig.get("is_c_variadic")),
    )


# stringly: edge
def _parse_struct_inner(raw: Mapping[str, object]) -> StructInner:
    kind_raw = raw.get("kind")
    kind = StructKindTag.OTHER
    tuple_fields: tuple[str | None, ...] = ()
    plain_fields: tuple[str, ...] = ()
    has_stripped = False
    if kind_raw == "unit":
        kind = StructKindTag.UNIT
    elif isinstance(kind_raw, Mapping) and "tuple" in kind_raw:
        kind = StructKindTag.TUPLE
        tuple_fields = _opt_id_tuple(kind_raw["tuple"])
    elif isinstance(kind_raw, Mapping) and "plain" in kind_raw:
        kind = StructKindTag.PLAIN
        plain = _as_map(kind_raw["plain"])
        plain_fields = _id_tuple(plain.get("fields"))
        has_stripped = _as_bool(plain.get("has_stripped_fields"))
    return StructInner(
        generics=parse_generics(raw.get("generics")),
        kind=kind,
        tuple_fields=tuple_fields,
        plain_fields=plain_fields,
        has_stripped_fields=has_stripped,
        impls=_id_tuple(raw.get("impls")),
    )


# stringly: edge
def _parse_variant_inner(raw: Mapping[str, object]) -> VariantInner:
    kind_raw = raw.get("kind")
    if kind_raw == "plain":
        return VariantInner(kind=VariantKindTag.PLAIN)
    if isinstance(kind_raw, Mapping) and "tuple" in kind_raw:
        return VariantInner(kind=VariantKindTag.TUPLE, tuple_fields=_opt_id_tuple(kind_raw["tuple"]))
    if isinstance(kind_raw, Mapping) and "struct" in kind_raw:
        st = _as_map(kind_raw["struct"])
        return VariantInner(
            kind=VariantKindTag.STRUCT,
            struct_fields=_id_tuple(st.get("fields")),
            has_stripped_fields=_as_bool(st.get("has_stripped_fields")),
        )
    return VariantInner(kind=VariantKindTag.OTHER)


# stringly: edge
def _has_non_exhaustive(attrs: list[object]) -> bool:
    return any(attr == "non_exhaustive" or (isinstance(attr, Mapping) and "non_exhaustive" in attr) for attr in attrs)


# stringly: edge
def parse_doc_item(item_id: str, raw: Mapping[str, object]) -> DocItem:  # noqa: C901 -- Rustdoc item decoder.
    name = _as_opt_str(raw.get("name"))
    non_exhaustive = _has_non_exhaustive(_as_list(raw.get("attrs")))
    inner = _as_map(raw.get("inner"))
    if "module" in inner:
        mod = _as_map(inner["module"])
        return DocItem(
            item_id=item_id,
            name=name,
            non_exhaustive=non_exhaustive,
            module=ModuleInner(is_crate=_as_bool(mod.get("is_crate")), items=_id_tuple(mod.get("items"))),
        )
    if "use" in inner:
        use = _as_map(inner["use"])
        raw_tid = use.get("id")
        return DocItem(
            item_id=item_id,
            name=name,
            non_exhaustive=non_exhaustive,
            use=UseInner(
                target_id=None if raw_tid is None else str(raw_tid),
                source=_as_str(use.get("source")),
                name=_as_opt_str(use.get("name")),
                is_glob=_as_bool(use.get("is_glob")),
            ),
        )
    if "struct" in inner:
        return DocItem(
            item_id=item_id,
            name=name,
            non_exhaustive=non_exhaustive,
            struct=_parse_struct_inner(_as_map(inner["struct"])),
        )
    if "enum" in inner:
        en = _as_map(inner["enum"])
        return DocItem(
            item_id=item_id,
            name=name,
            non_exhaustive=non_exhaustive,
            enum=EnumInner(
                generics=parse_generics(en.get("generics")),
                variants=_id_tuple(en.get("variants")),
                impls=_id_tuple(en.get("impls")),
            ),
        )
    if "variant" in inner:
        return DocItem(
            item_id=item_id,
            name=name,
            non_exhaustive=non_exhaustive,
            variant=_parse_variant_inner(_as_map(inner["variant"])),
        )
    if "union" in inner:
        un = _as_map(inner["union"])
        return DocItem(
            item_id=item_id,
            name=name,
            non_exhaustive=non_exhaustive,
            union=UnionInner(
                generics=parse_generics(un.get("generics")),
                fields=_id_tuple(un.get("fields")),
                impls=_id_tuple(un.get("impls")),
            ),
        )
    if "trait" in inner:
        tr = _as_map(inner["trait"])
        return DocItem(
            item_id=item_id,
            name=name,
            non_exhaustive=non_exhaustive,
            trait=TraitInner(
                generics=parse_generics(tr.get("generics")),
                is_unsafe=_as_bool(tr.get("is_unsafe")),
                is_auto=_as_bool(tr.get("is_auto")),
                bounds=tuple(parse_generic_bound(b) for b in _as_list(tr.get("bounds"))),
                items=_id_tuple(tr.get("items")),
            ),
        )
    if "function" in inner:
        fn = _as_map(inner["function"])
        return DocItem(
            item_id=item_id,
            name=name,
            non_exhaustive=non_exhaustive,
            function=FunctionInner(
                header=parse_function_header(fn.get("header")),
                generics=parse_generics(fn.get("generics")),
                sig=parse_function_sig(fn.get("sig")),
            ),
        )
    if "type_alias" in inner:
        ta = _as_map(inner["type_alias"])
        return DocItem(
            item_id=item_id,
            name=name,
            non_exhaustive=non_exhaustive,
            type_alias=TypeAliasInner(generics=parse_generics(ta.get("generics")), ty=parse_rust_type(ta.get("type"))),
        )
    if "constant" in inner:
        const = _as_map(inner["constant"])
        return DocItem(
            item_id=item_id,
            name=name,
            non_exhaustive=non_exhaustive,
            constant=ConstantInner(ty=parse_rust_type(const.get("type"))),
        )
    if "static" in inner:
        st = _as_map(inner["static"])
        return DocItem(
            item_id=item_id,
            name=name,
            non_exhaustive=non_exhaustive,
            static=StaticInner(is_mutable=_as_bool(st.get("is_mutable")), ty=parse_rust_type(st.get("type"))),
        )
    if "macro" in inner or "proc_macro" in inner:
        return DocItem(item_id=item_id, name=name, non_exhaustive=non_exhaustive, is_macro=True)
    if "struct_field" in inner:
        return DocItem(
            item_id=item_id,
            name=name,
            non_exhaustive=non_exhaustive,
            struct_field=parse_rust_type(inner["struct_field"]),
        )
    if "impl" in inner:
        imp = _as_map(inner["impl"])
        return DocItem(
            item_id=item_id,
            name=name,
            non_exhaustive=non_exhaustive,
            impl=ImplInner(
                generics=parse_generics(imp.get("generics")),
                is_unsafe=_as_bool(imp.get("is_unsafe")),
                is_negative=_as_bool(imp.get("is_negative")),
                is_synthetic=_as_bool(imp.get("is_synthetic")),
                has_blanket_impl=imp.get("blanket_impl") is not None,
                trait=parse_resolved_path(imp["trait"]) if imp.get("trait") is not None else None,
                for_type=parse_rust_type(imp.get("for")),
                items=_id_tuple(imp.get("items")),
            ),
        )
    if "assoc_const" in inner:
        ac = _as_map(inner["assoc_const"])
        return DocItem(
            item_id=item_id,
            name=name,
            non_exhaustive=non_exhaustive,
            assoc_const=AssocConstInner(ty=parse_rust_type(ac.get("type"))),
        )
    if "assoc_type" in inner:
        at = _as_map(inner["assoc_type"])
        return DocItem(
            item_id=item_id,
            name=name,
            non_exhaustive=non_exhaustive,
            assoc_type=AssocTypeInner(
                generics=parse_generics(at.get("generics")),
                bounds=tuple(parse_generic_bound(b) for b in _as_list(at.get("bounds"))),
                ty=parse_rust_type(at["type"]) if at.get("type") else None,
            ),
        )
    return DocItem(item_id=item_id, name=name, non_exhaustive=non_exhaustive)


# stringly: edge
def parse_rustdoc_crate(raw: Mapping[str, object]) -> RustdocCrate:
    raw_index = _as_map(raw.get("index"))
    raw_paths = _as_map(raw.get("paths"))
    index = {str(k): parse_doc_item(str(k), _as_map(v)) for k, v in raw_index.items()}
    paths = {
        str(k): PathEntry(path=tuple(str(part) for part in _as_list(_as_map(v).get("path"))))
        for k, v in raw_paths.items()
    }
    return RustdocCrate(root_id=str(raw["root"]), index=index, paths=paths)


def pinned_nightly_toolchain() -> str:
    text = BOUNDARY_TOOLCHAIN_TOML.read_text(encoding="utf-8")
    match = re.search(r'(?m)^channel = "(.*)"$', text)
    if not match:
        raise SystemExit(f"api surface: no channel in {BOUNDARY_TOOLCHAIN_TOML}")
    return match.group(1)


def generate_rustdoc_json(feature_args: tuple[str, ...], toolchain: str) -> RustdocCrate:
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
    result = subprocess.run(
        cmd, cwd=ROOT, text=True, encoding="utf-8", errors="replace", capture_output=True, check=False
    )
    if result.returncode != 0:
        raise SystemExit(
            f"api surface: {shlex.join(cmd)} failed (exit {result.returncode})\nstderr:\n{result.stderr or '(empty)'}"
        )
    if not DOC_JSON_PATH.is_file():
        raise SystemExit(f"api surface: expected rustdoc JSON at {DOC_JSON_PATH}")
    raw = json.loads(DOC_JSON_PATH.read_text(encoding="utf-8"))
    if not isinstance(raw, Mapping):
        raise SystemExit(f"api surface: expected JSON object at {DOC_JSON_PATH}")
    return parse_rustdoc_crate(raw)


class ApiRenderer:
    """Render typed rustdoc crate data into canonical, deterministic public API lines."""

    def __init__(self, doc: RustdocCrate) -> None:
        self.index = doc.index
        self.paths = doc.paths
        self.root_id = doc.root_id
        self.public_paths: dict[str, str] = {}
        self.lines: set[str] = set()
        self._visited_walks: set[tuple[str, str]] = set()

    def render(self) -> list[str]:
        root = self.index[self.root_id]
        crate_name = root.name or "kernal_api"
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
        if item is None:
            return
        self._record_public_path(mod_id, prefix)
        if item.module is None:
            return
        for child_id in item.module.items:
            self._collect_child_path(child_id, prefix)

    def _collect_child_path(self, child_id: str, prefix: str) -> None:
        child = self.index.get(child_id)
        if child is None:
            return
        if child.use is not None:
            self._collect_use_path(child.use, prefix)
            return
        if not child.name:
            return
        full = f"{prefix}::{child.name}"
        self._record_public_path(child_id, full)
        if child.module is not None:
            self._collect_public_paths(child_id, full)

    def _collect_use_path(self, use_inner: UseInner, prefix: str) -> None:
        if use_inner.target_id is None:
            return
        target = self.index.get(use_inner.target_id)
        if target is None:
            return
        if use_inner.is_glob:
            self._collect_public_paths(use_inner.target_id, prefix)
            return
        alias = use_inner.name or target.name
        if not alias:
            return
        full = f"{prefix}::{alias}"
        self._record_public_path(use_inner.target_id, full)
        if target.module is not None:
            self._collect_public_paths(use_inner.target_id, full)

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
        if item is None or item.module is None:
            return
        if not item.module.is_crate:
            self.lines.add(f"pub mod {prefix}")
        for child_id in item.module.items:
            self._emit_child(child_id, prefix)

    def _emit_child(self, child_id: str, prefix: str) -> None:
        child = self.index.get(child_id)
        if child is None:
            return
        if child.use is not None:
            self._emit_use(child.use, prefix)
            return
        if not child.name:
            return
        self._emit_item(child_id, child, f"{prefix}::{child.name}")

    def _emit_use(self, use_inner: UseInner, prefix: str) -> None:
        if use_inner.target_id is None:
            return
        target = self.index.get(use_inner.target_id)
        if target is None:
            if not use_inner.is_glob and use_inner.name:
                self.lines.add(f"pub use {use_inner.source} as {prefix}::{use_inner.name}")
            return
        if use_inner.is_glob:
            self._walk_module(use_inner.target_id, prefix)
            return
        alias = use_inner.name or target.name
        if alias:
            self._emit_item(use_inner.target_id, target, f"{prefix}::{alias}")

    def _emit_item(self, item_id: str, item: DocItem, path: str) -> None:
        if item.module is not None:
            self._walk_module(item_id, path)
            return
        if item.struct is not None:
            self._emit_struct(item, item.struct, path)
            return
        if item.enum is not None:
            self._emit_enum(item, item.enum, path)
            return
        if item.union is not None:
            self._emit_union(item, item.union, path)
            return
        if item.trait is not None:
            self._emit_trait(item.trait, path)
            return
        self._emit_leaf_item(item, path)

    def _emit_leaf_item(self, item: DocItem, path: str) -> None:
        if item.function is not None:
            self.lines.add(f"pub {self._fmt_function(path, item.function)}")
        elif item.type_alias is not None:
            self._emit_type_alias(item.type_alias, path)
        elif item.constant is not None:
            self.lines.add(f"pub const {path}: {self._fmt_type(item.constant.ty)}")
        elif item.static is not None:
            mut = "mut " if item.static.is_mutable else ""
            self.lines.add(f"pub static {mut}{path}: {self._fmt_type(item.static.ty)}")
        elif item.is_macro:
            self.lines.add(f"pub macro {path}!")

    def _non_exhaustive_tag(self, item: DocItem) -> str:
        return " #[non_exhaustive]" if item.non_exhaustive else ""

    def _field_type_of(self, field_id: str | None) -> str | None:
        if field_id is None:
            return None
        field = self.index.get(field_id)
        if field is None or field.struct_field is None:
            return None
        return self._fmt_type(field.struct_field)

    def _emit_struct(self, item: DocItem, st: StructInner, path: str) -> None:
        gen, where = self._fmt_generics(st.generics)
        tag = self._non_exhaustive_tag(item)
        if st.kind is StructKindTag.UNIT:
            self.lines.add(f"pub struct {path}{gen}{where}{tag}")
        elif st.kind is StructKindTag.TUPLE:
            fields = [f"pub {fty}" if (fty := self._field_type_of(fid)) is not None else "_" for fid in st.tuple_fields]
            self.lines.add(f"pub struct {path}{gen}({', '.join(fields)}){where}{tag}")
        elif st.kind is StructKindTag.PLAIN:
            stripped = " /* private fields */" if st.has_stripped_fields else ""
            self.lines.add(f"pub struct {path}{gen}{where}{tag}{stripped}")
            for fid in st.plain_fields:
                field = self.index.get(fid)
                if field is not None and field.name and field.struct_field is not None:
                    self.lines.add(f"pub field {path}.{field.name}: {self._fmt_type(field.struct_field)}")
        self._emit_impls(st.impls, path)

    def _emit_enum(self, item: DocItem, en: EnumInner, path: str) -> None:
        gen, where = self._fmt_generics(en.generics)
        tag = self._non_exhaustive_tag(item)
        self.lines.add(f"pub enum {path}{gen}{where}{tag}")
        for vid in en.variants:
            var = self.index.get(vid)
            if var is not None and var.name:
                self._emit_variant(var, f"{path}::{var.name}")
        self._emit_impls(en.impls, path)

    def _emit_variant(self, var: DocItem, vpath: str) -> None:
        vinner = var.variant
        if vinner is None:
            return
        tag = self._non_exhaustive_tag(var)
        if vinner.kind is VariantKindTag.PLAIN:
            self.lines.add(f"pub variant {vpath}{tag}")
        elif vinner.kind is VariantKindTag.TUPLE:
            elems = [fty if (fty := self._field_type_of(fid)) is not None else "_" for fid in vinner.tuple_fields]
            self.lines.add(f"pub variant {vpath}({', '.join(elems)}){tag}")
        elif vinner.kind is VariantKindTag.STRUCT:
            fields: list[str] = []
            for fid in vinner.struct_fields:
                field = self.index.get(fid)
                if field is not None and field.name and field.struct_field is not None:
                    fields.append(f"{field.name}: {self._fmt_type(field.struct_field)}")
            if vinner.has_stripped_fields:
                fields.append("..")
            self.lines.add(f"pub variant {vpath} {{ {', '.join(fields)} }}{tag}")

    def _emit_union(self, item: DocItem, un: UnionInner, path: str) -> None:
        gen, where = self._fmt_generics(un.generics)
        tag = self._non_exhaustive_tag(item)
        self.lines.add(f"pub union {path}{gen}{where}{tag}")
        for fid in un.fields:
            field = self.index.get(fid)
            if field is not None and field.name and field.struct_field is not None:
                self.lines.add(f"pub field {path}.{field.name}: {self._fmt_type(field.struct_field)}")
        self._emit_impls(un.impls, path)

    def _emit_trait(self, tr: TraitInner, path: str) -> None:
        gen, where = self._fmt_generics(tr.generics)
        prefix = "pub "
        if tr.is_unsafe:
            prefix += "unsafe "
        if tr.is_auto:
            prefix += "auto "
        bounds = self._fmt_bounds(tr.bounds)
        bound_str = f": {bounds}" if bounds else ""
        self.lines.add(f"{prefix}trait {path}{gen}{bound_str}{where}")
        for iid in tr.items:
            sub = self.index.get(iid)
            if sub is not None and sub.name:
                self._emit_assoc_item(sub, f"{path}::{sub.name}", prefix="trait_item")

    def _emit_type_alias(self, ta: TypeAliasInner, path: str) -> None:
        gen, where = self._fmt_generics(ta.generics)
        target = self._fmt_type(ta.ty)
        self.lines.add(f"pub type {path}{gen}{where} = {target}")

    def _emit_impls(self, impl_ids: tuple[str, ...], owner_path: str) -> None:
        for iid in impl_ids:
            imp_item = self.index.get(iid)
            if imp_item is None or imp_item.impl is None or imp_item.impl.has_blanket_impl:
                continue
            if imp_item.impl.is_synthetic:
                self._emit_synthetic_impl(imp_item.impl, owner_path)
                continue
            self._emit_explicit_impl(imp_item.impl, owner_path)

    def _emit_synthetic_impl(self, imp: ImplInner, owner_path: str) -> None:
        if imp.trait is None:
            return
        trait_short = imp.trait.path.rsplit("::", 1)[-1]
        if trait_short not in STABLE_AUTO_TRAITS:
            return
        neg = "!" if imp.is_negative else ""
        gen, where = self._fmt_generics(imp.generics)
        self.lines.add(f"auto impl{gen} {neg}{trait_short} for {owner_path}{where}")

    def _emit_explicit_impl(self, imp: ImplInner, owner_path: str) -> None:
        gen, where = self._fmt_generics(imp.generics)
        if imp.trait is not None:
            uns = "unsafe " if imp.is_unsafe else ""
            neg = "!" if imp.is_negative else ""
            tr_str = self._fmt_resolved_path(imp.trait)
            for_ty = self._fmt_type(imp.for_type)
            self.lines.add(f"{uns}impl{gen} {neg}{tr_str} for {for_ty}{where}")
            return
        for mid in imp.items:
            sub = self.index.get(mid)
            if sub is not None and sub.name:
                self._emit_assoc_item(sub, f"{owner_path}::{sub.name}", prefix="pub", impl_gen=(gen, where))

    def _emit_assoc_item(
        self,
        sub: DocItem,
        full_name: str,
        *,
        prefix: str,
        impl_gen: tuple[str, str] = ("", ""),
    ) -> None:
        igen, iwhere = impl_gen
        gen_tag = f" [impl{igen}{iwhere}]" if igen or iwhere else ""
        if sub.function is not None:
            self.lines.add(f"{prefix} {self._fmt_function(full_name, sub.function)}{gen_tag}")
        elif sub.assoc_const is not None:
            self.lines.add(f"{prefix} const {full_name}: {self._fmt_type(sub.assoc_const.ty)}{gen_tag}")
        elif sub.assoc_type is not None:
            at = sub.assoc_type
            agen, awhere = self._fmt_generics(at.generics)
            bounds = self._fmt_bounds(at.bounds)
            bstr = f": {bounds}" if bounds else ""
            tstr = f" = {self._fmt_type(at.ty)}" if at.ty is not None else ""
            self.lines.add(f"{prefix} type {full_name}{agen}{bstr}{tstr}{awhere}{gen_tag}")

    def _fmt_function(self, path: str, fn: FunctionInner) -> str:
        quals: list[str] = []
        if fn.header.is_const:
            quals.append("const")
        if fn.header.is_async:
            quals.append("async")
        if fn.header.is_unsafe:
            quals.append("unsafe")
        if fn.header.abi and fn.header.abi != "Rust":
            quals.append(f'extern "{fn.header.abi}"')
        qstr = (" ".join(quals) + " ") if quals else ""
        gen, where = self._fmt_generics(fn.generics)
        params = [f"{param.name}: {self._fmt_type(param.ty)}" for param in fn.sig.inputs]
        if fn.sig.is_c_variadic:
            params.append("...")
        ret = f" -> {self._fmt_type(fn.sig.output)}" if fn.sig.output is not None else ""
        return f"{qstr}fn {path}{gen}({', '.join(params)}){ret}{where}"

    def _fmt_generics(self, generics: Generics) -> tuple[str, str]:
        params = [rendered for p in generics.params if (rendered := self._fmt_generic_param(p))]
        gen_str = f"<{', '.join(params)}>" if params else ""
        preds = [rendered for wp in generics.where_predicates if (rendered := self._fmt_where_predicate(wp))]
        where_str = f" where {', '.join(preds)}" if preds else ""
        return gen_str, where_str

    def _fmt_generic_param(self, param: GenericParam) -> str:
        if param.is_lifetime:
            return f"{param.name}: {' + '.join(param.lifetime_outlives)}" if param.lifetime_outlives else param.name
        if param.is_type:
            if param.type_is_synthetic:
                return ""
            bounds = self._fmt_bounds(param.type_bounds)
            res = f"{param.name}: {bounds}" if bounds else param.name
            if param.type_default is not None:
                res += f" = {self._fmt_type(param.type_default)}"
            return res
        if param.is_const and param.const_type is not None:
            res = f"const {param.name}: {self._fmt_type(param.const_type)}"
            if param.const_default:
                res += f" = {param.const_default}"
            return res
        return param.name

    def _fmt_where_predicate(self, wp: WherePredicate) -> str:
        if wp.bound_type is not None:
            hrtb = self._fmt_hrtb(wp.bound_generic_params)
            ty = self._fmt_type(wp.bound_type)
            bounds = self._fmt_bounds(wp.bound_bounds)
            return f"{hrtb}{ty}: {bounds}"
        if wp.lifetime is not None:
            return f"{wp.lifetime}: {' + '.join(wp.lifetime_outlives)}"
        if wp.eq_lhs is not None:
            rhs_str = self._fmt_type(wp.eq_rhs_type) if wp.eq_rhs_type is not None else (wp.eq_rhs_text or "")
            return f"{self._fmt_type(wp.eq_lhs)} == {rhs_str}"
        return ""

    def _fmt_hrtb(self, params: tuple[GenericParam, ...]) -> str:
        rendered = [text for p in params if (text := self._fmt_generic_param(p))]
        return f"for<{', '.join(rendered)}> " if rendered else ""

    def _fmt_bounds(self, bounds: tuple[GenericBound, ...]) -> str:
        parts: list[str] = []
        for bound in bounds:
            if bound.trait_path is not None:
                hrtb = self._fmt_hrtb(bound.trait_generic_params)
                if bound.trait_modifier is TraitBoundModifier.MAYBE:
                    prefix = "?"
                elif bound.trait_modifier is TraitBoundModifier.MAYBE_CONST:
                    prefix = "~const "
                else:
                    prefix = ""
                parts.append(f"{hrtb}{prefix}{self._fmt_resolved_path(bound.trait_path)}")
            elif bound.outlives is not None:
                parts.append(bound.outlives)
            elif bound.use_args is not None:
                parts.append(f"use<{', '.join(bound.use_args)}>")
        return " + ".join(parts)

    def _fmt_resolved_path(self, rp: ResolvedPath) -> str:
        sid = rp.item_id or ""
        if sid in self.public_paths:
            base = self.public_paths[sid]
        elif sid in self.paths:
            base = "::".join(self.paths[sid].path) or rp.path
        else:
            base = rp.path
        if rp.args is None:
            return base
        return f"{base}{self._fmt_generic_args(rp.args)}"

    def _fmt_generic_args(self, args: GenericArgs) -> str:
        if args.angle_args is not None:
            items = [self._fmt_generic_arg(a) for a in args.angle_args]
            items.extend(self._fmt_assoc_constraint(c) for c in args.angle_constraints)
            items = [i for i in items if i]
            return f"<{', '.join(items)}>" if items else ""
        if args.paren_inputs is not None:
            ins = ", ".join(self._fmt_type(t) for t in args.paren_inputs)
            out = f" -> {self._fmt_type(args.paren_output)}" if args.paren_output is not None else ""
            return f"({ins}){out}"
        return ""

    def _fmt_generic_arg(self, arg: GenericArg) -> str:
        if arg.infer:
            return "_"
        if arg.raw_text is not None:
            return arg.raw_text
        if arg.lifetime is not None:
            return arg.lifetime
        if arg.ty is not None:
            return self._fmt_type(arg.ty)
        if arg.const_text is not None:
            return arg.const_text
        return ""

    def _fmt_assoc_constraint(self, constraint: AssocConstraint) -> str:
        args = self._fmt_generic_args(constraint.args) if constraint.args is not None else ""
        if constraint.eq_type is not None:
            return f"{constraint.name}{args} = {self._fmt_type(constraint.eq_type)}"
        if constraint.eq_const is not None:
            return f"{constraint.name}{args} = {constraint.eq_const}"
        if constraint.constraint_bounds is not None:
            return f"{constraint.name}{args}: {self._fmt_bounds(constraint.constraint_bounds)}"
        return constraint.name

    def _fmt_type(self, ty: RustType) -> str:
        if ty.rendered_simple is not None:
            return ty.rendered_simple
        if ty.resolved_path is not None:
            return self._fmt_resolved_path(ty.resolved_path)
        if ty.borrowed_ref is not None:
            br = ty.borrowed_ref
            lt = f"{br.lifetime} " if br.lifetime else ""
            mut = "mut " if br.is_mutable else ""
            return f"&{lt}{mut}{self._fmt_type(br.inner)}"
        if ty.raw_pointer is not None:
            qual = "mut" if ty.raw_pointer.is_mutable else "const"
            return f"*{qual} {self._fmt_type(ty.raw_pointer.inner)}"
        return self._fmt_compound_type(ty)

    def _fmt_compound_type(self, ty: RustType) -> str:
        if ty.slice_elem is not None:
            return f"[{self._fmt_type(ty.slice_elem)}]"
        if ty.array_type is not None:
            return f"[{self._fmt_type(ty.array_type.inner)}; {ty.array_type.length}]"
        if ty.tuple_elems is not None:
            elems = [self._fmt_type(e) for e in ty.tuple_elems]
            return f"({elems[0]},)" if len(elems) == 1 else f"({', '.join(elems)})"
        if ty.dyn_trait is not None:
            return self._fmt_dyn_trait(ty.dyn_trait)
        if ty.impl_trait_bounds is not None:
            return f"impl {self._fmt_bounds(ty.impl_trait_bounds)}"
        if ty.qualified_path is not None:
            qp = ty.qualified_path
            self_ty = self._fmt_type(qp.self_type)
            tr = self._fmt_resolved_path(qp.trait) if qp.trait is not None else ""
            prefix = f"<{self_ty} as {tr}>" if tr else self_ty
            args = self._fmt_generic_args(qp.args) if qp.args is not None else ""
            return f"{prefix}::{qp.name}{args}"
        if ty.function_pointer is not None:
            return self._fmt_fn_pointer(ty.function_pointer)
        return ty.fallback_json

    def _fmt_dyn_trait(self, dt: DynTraitType) -> str:
        parts = [f"{self._fmt_hrtb(t.generic_params)}{self._fmt_resolved_path(t.trait)}" for t in dt.traits]
        if dt.lifetime:
            parts.append(dt.lifetime)
        return f"dyn {' + '.join(parts)}"

    def _fmt_fn_pointer(self, fp: FunctionPointerType) -> str:
        hrtb = self._fmt_hrtb(fp.generic_params)
        uns = "unsafe " if fp.header.is_unsafe else ""
        ins = ", ".join(self._fmt_type(param.ty) for param in fp.sig.inputs)
        ret = f" -> {self._fmt_type(fp.sig.output)}" if fp.sig.output is not None else ""
        return f"{hrtb}{uns}fn({ins}){ret}"


def render_api_surface(doc: RustdocCrate | Mapping[str, object]) -> list[str]:
    typed = doc if isinstance(doc, RustdocCrate) else parse_rustdoc_crate(doc)
    return ApiRenderer(typed).render()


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


def check_profile(profile: ApiProfile, *, update: bool, toolchain: str) -> int:
    spec = PROFILES[profile]
    doc = generate_rustdoc_json(spec.feature_args, toolchain)
    rendered = render_api_surface(doc)
    content = "\n".join(rendered) + "\n"
    label = profile.value
    if update:
        spec.baseline_path.write_text(content, encoding="utf-8")
        print(f"api surface ({label}): wrote {len(rendered)} items to {spec.baseline_path.relative_to(ROOT)}")
        return 0
    if not spec.baseline_path.is_file():
        print(
            f"api surface ({label}): baseline missing at {spec.baseline_path.relative_to(ROOT)}; "
            f"run with --update to capture it",
            file=sys.stderr,
        )
        return 1
    expected = spec.baseline_path.read_text(encoding="utf-8").splitlines()
    diff = diff_surfaces(expected, rendered, label)
    if diff:
        print(f"api surface ({label}): PUBLIC API CHANGED!", file=sys.stderr)
        print("\n".join(diff[:200]), file=sys.stderr)
        if len(diff) > 200:
            print(f"... ({len(diff) - 200} more diff lines truncated)", file=sys.stderr)
        return 1
    print(f"api surface ({label}): OK ({len(rendered)} items match baseline)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Verify kernal-api public API surface against baseline")
    parser.add_argument(
        "--profile",
        choices=("all", *(p.value for p in PROFILES)),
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
    selected = list(PROFILES.keys()) if args.profile == "all" else [ApiProfile(args.profile)]
    exit_code = 0
    for profile in selected:
        rc = check_profile(profile, update=args.update, toolchain=toolchain)
        if rc != 0:
            exit_code = rc
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
