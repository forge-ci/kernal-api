#![feature(default_field_values, rustc_private)]

extern crate rustc_errors;
extern crate rustc_hir;
extern crate rustc_lint;
extern crate rustc_lint_defs;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;

use rustc_errors::DiagDecorator;
use rustc_hir::def::Res;
use rustc_hir::def_id::DefId;
use rustc_hir::{
    AmbigArg, Expr, ExprKind, FnRetTy, HirId, ImplItem, ImplItemKind, Item, ItemKind, LetStmt,
    Node, Pat, PatKind, TraitItem, TraitItemKind, Ty, TyKind, VariantData,
};
use rustc_lint::{LateContext, LateLintPass, LintContext};
use rustc_middle::ty::{self, GenericArgKind};
use rustc_span::symbol::Symbol;
use rustc_span::{FileName, RemapPathScopeComponents, Span};

dylint_linting::dylint_library!();

rustc_lint_defs::declare_lint! {
    /// ### What it does
    ///
    /// Rejects explicit, nested/generic, type-aliased, and type-inferred uses
    /// of `std::path::PathBuf` in favor of `kernal_api::path::NormalizedPath`.
    ///
    /// ### Why is this bad?
    ///
    /// Raw `PathBuf` values carry unnormalized `.` / `..` segments, mixed
    /// separators, Windows `\\?\` verbatim prefixes, and platform-inconsistent
    /// case equality/hashing. `NormalizedPath` normalizes once at construction,
    /// interns storage behind `Arc<Path>` + `Arc<str>` + cached `key_hash`, and
    /// guarantees consistent equality, ordering, prefix checks, and hashing
    /// across Linux, macOS, and Windows.
    pub BAN_STD_PATHBUF,
    Deny,
    "avoid `std::path::PathBuf`; use `kernal_api::path::NormalizedPath`"
}

rustc_lint_defs::declare_lint_pass!(BanStdPathbuf => [BAN_STD_PATHBUF]);

#[allow(clippy::no_mangle_with_rust_abi)]
#[unsafe(no_mangle)]
pub fn register_lints(sess: &rustc_session::Session, lint_store: &mut rustc_lint::LintStore) {
    dylint_linting::init_config(sess);
    lint_store.register_lints(&[BAN_STD_PATHBUF]);
    lint_store.register_late_lint_pass(Box::new(|_| Box::new(BanStdPathbuf)));
}

const MESSAGE: &str =
    "`std::path::PathBuf` is forbidden; use `kernal_api::path::NormalizedPath` instead";

fn emit<'tcx>(cx: &LateContext<'tcx>, hir_id: HirId, span: Span) {
    if span.from_expansion() || is_exempt_source(cx, span) {
        return;
    }
    cx.tcx.emit_node_span_lint(
        BAN_STD_PATHBUF,
        hir_id,
        span,
        DiagDecorator(|diag| {
            diag.primary_message(MESSAGE);
        }),
    );
}

fn is_exempt_source(cx: &LateContext<'_>, span: Span) -> bool {
    let FileName::Real(real) = cx.sess().source_map().span_to_filename(span) else {
        return false;
    };
    let path = real
        .local_path()
        .unwrap_or_else(|| real.path(RemapPathScopeComponents::DIAGNOSTICS));
    let normalized = path.to_string_lossy().replace('\\', "/");
    // `src/path.rs` defines `NormalizedPath` and `NativeCallPath` themselves.
    // `build.rs` runs before the crate compiles and cannot depend on `kernal_api`.
    normalized == "src/path.rs"
        || normalized.ends_with("/src/path.rs")
        || normalized == "build.rs"
        || normalized.ends_with("/build.rs")
}

fn is_std_pathbuf(cx: &LateContext<'_>, def_id: DefId) -> bool {
    let path = cx.get_def_path(def_id);
    let segments: Vec<&str> = path.iter().map(Symbol::as_str).collect();
    matches!(segments.as_slice(), ["std", "path", "PathBuf"])
}

fn is_pathbuf_or_assoc(cx: &LateContext<'_>, def_id: DefId) -> bool {
    if is_std_pathbuf(cx, def_id) {
        return true;
    }
    if let Some(parent) = cx.tcx.opt_parent(def_id) {
        if is_std_pathbuf(cx, parent) {
            return true;
        }
        // Inherent `impl PathBuf { fn ... }`: parent is the `impl` DefId.
        if matches!(
            cx.tcx.def_kind(parent),
            rustc_hir::def::DefKind::Impl { .. }
        ) {
            let self_ty = cx
                .tcx
                .type_of(parent)
                .instantiate_identity()
                .skip_normalization();
            if let ty::Adt(adt_def, _) = self_ty.kind() {
                return is_std_pathbuf(cx, adt_def.did());
            }
        }
    }
    false
}

fn ty_contains_pathbuf<'tcx>(cx: &LateContext<'tcx>, ty: ty::Ty<'tcx>) -> bool {
    ty.walk().any(|arg| match arg.kind() {
        GenericArgKind::Type(inner) => match inner.kind() {
            ty::Adt(adt_def, _) => is_std_pathbuf(cx, adt_def.did()),
            _ => false,
        },
        _ => false,
    })
}

fn resolved_type_of<'tcx>(cx: &LateContext<'tcx>, def_id: DefId) -> ty::Ty<'tcx> {
    let unnormalized = cx.tcx.type_of(def_id).instantiate_identity();
    cx.tcx
        .try_normalize_erasing_regions(cx.typing_env(), unnormalized)
        .unwrap_or_else(|_| unnormalized.skip_normalization())
}

fn hir_ty_explicitly_mentions_pathbuf<'tcx, T>(
    cx: &LateContext<'tcx>,
    ty: &'tcx Ty<'tcx, T>,
) -> bool {
    match ty.kind {
        TyKind::Path(qpath) => {
            if let Res::Def(_, def_id) = cx.qpath_res(&qpath, ty.hir_id) {
                if is_std_pathbuf(cx, def_id) {
                    return true;
                }
            }
            match qpath {
                rustc_hir::QPath::Resolved(self_ty, path) => {
                    if let Some(st) = self_ty {
                        if hir_ty_explicitly_mentions_pathbuf(cx, st) {
                            return true;
                        }
                    }
                    path.segments.iter().any(|seg| {
                        seg.args.is_some_and(|args| {
                            args.args.iter().any(|arg| match arg {
                                rustc_hir::GenericArg::Type(inner) => {
                                    hir_ty_explicitly_mentions_pathbuf(cx, inner)
                                }
                                _ => false,
                            }) || args.constraints.iter().any(|c| match c.kind {
                                rustc_hir::AssocItemConstraintKind::Equality {
                                    term: rustc_hir::Term::Ty(inner),
                                } => hir_ty_explicitly_mentions_pathbuf(cx, inner),
                                _ => false,
                            })
                        })
                    })
                }
                rustc_hir::QPath::TypeRelative(self_ty, seg) => {
                    hir_ty_explicitly_mentions_pathbuf(cx, self_ty)
                        || seg.args.is_some_and(|args| {
                            args.args.iter().any(|arg| match arg {
                                rustc_hir::GenericArg::Type(inner) => {
                                    hir_ty_explicitly_mentions_pathbuf(cx, inner)
                                }
                                _ => false,
                            })
                        })
                }
            }
        }
        TyKind::Slice(inner)
        | TyKind::Array(inner, _)
        | TyKind::Ptr(inner, _)
        | TyKind::Ref(_, inner, _) => hir_ty_explicitly_mentions_pathbuf(cx, inner),
        TyKind::Tup(elems) => elems
            .iter()
            .any(|elem| hir_ty_explicitly_mentions_pathbuf(cx, elem)),
        TyKind::FnPtr(fn_ptr) => {
            fn_ptr
                .decl
                .inputs
                .iter()
                .any(|inp| hir_ty_explicitly_mentions_pathbuf(cx, inp))
                || matches!(
                    fn_ptr.decl.output,
                    FnRetTy::Return(out) if hir_ty_explicitly_mentions_pathbuf(cx, out)
                )
        }
        _ => false,
    }
}

fn check_fn_sig<'tcx>(cx: &LateContext<'tcx>, def_id: DefId, decl: &'tcx rustc_hir::FnDecl<'tcx>) {
    let fn_sig = cx.tcx.fn_sig(def_id).instantiate_identity().skip_binder();
    for (hir_input, ty_input) in decl.inputs.iter().zip(fn_sig.inputs().iter()) {
        if ty_contains_pathbuf(cx, *ty_input) && !hir_ty_explicitly_mentions_pathbuf(cx, hir_input)
        {
            emit(cx, hir_input.hir_id, hir_input.span);
        }
    }
    if ty_contains_pathbuf(cx, fn_sig.output()) {
        if let FnRetTy::Return(out_ty) = decl.output {
            if !hir_ty_explicitly_mentions_pathbuf(cx, out_ty) {
                emit(cx, out_ty.hir_id, out_ty.span);
            }
        }
    }
}

fn check_variant_fields<'tcx>(cx: &LateContext<'tcx>, data: &'tcx VariantData<'tcx>) {
    for field in data.fields() {
        let field_ty = resolved_type_of(cx, field.def_id.to_def_id());
        if ty_contains_pathbuf(cx, field_ty) && !hir_ty_explicitly_mentions_pathbuf(cx, field.ty) {
            emit(cx, field.hir_id, field.ty.span);
        }
    }
}

fn is_callee_pathbuf_path<'tcx>(cx: &LateContext<'tcx>, callee: &'tcx Expr<'tcx>) -> bool {
    let ExprKind::Path(qpath) = callee.kind else {
        return false;
    };
    let Res::Def(_, def_id) = cx.qpath_res(&qpath, callee.hir_id) else {
        return false;
    };
    is_pathbuf_or_assoc(cx, def_id)
}

impl<'tcx> LateLintPass<'tcx> for BanStdPathbuf {
    fn check_ty(&mut self, cx: &LateContext<'tcx>, ty: &'tcx Ty<'tcx, AmbigArg>) {
        let TyKind::Path(qpath) = ty.kind else {
            return;
        };
        let Res::Def(_, def_id) = cx.qpath_res(&qpath, ty.hir_id) else {
            return;
        };
        if is_std_pathbuf(cx, def_id) {
            emit(cx, ty.hir_id, ty.span);
        }
    }

    fn check_item(&mut self, cx: &LateContext<'tcx>, item: &'tcx Item<'tcx>) {
        let def_id = item.owner_id.to_def_id();
        match &item.kind {
            ItemKind::Fn { sig, .. } => check_fn_sig(cx, def_id, sig.decl),
            ItemKind::Struct(_, _, data) | ItemKind::Union(_, _, data) => {
                check_variant_fields(cx, data);
            }
            ItemKind::Enum(_, _, enum_def) => {
                for variant in enum_def.variants {
                    check_variant_fields(cx, &variant.data);
                }
            }
            ItemKind::Const(_, _, hir_ty, _)
            | ItemKind::Static(_, _, hir_ty, _)
            | ItemKind::TyAlias(_, _, hir_ty) => {
                let resolved = resolved_type_of(cx, def_id);
                if ty_contains_pathbuf(cx, resolved)
                    && !hir_ty_explicitly_mentions_pathbuf(cx, hir_ty)
                {
                    emit(cx, hir_ty.hir_id, hir_ty.span);
                }
            }
            _ => {}
        }
    }

    fn check_impl_item(&mut self, cx: &LateContext<'tcx>, item: &'tcx ImplItem<'tcx>) {
        let def_id = item.owner_id.to_def_id();
        match &item.kind {
            ImplItemKind::Fn(sig, _) => check_fn_sig(cx, def_id, sig.decl),
            ImplItemKind::Const(hir_ty, _) | ImplItemKind::Type(hir_ty) => {
                let resolved = resolved_type_of(cx, def_id);
                if ty_contains_pathbuf(cx, resolved)
                    && !hir_ty_explicitly_mentions_pathbuf(cx, hir_ty)
                {
                    emit(cx, hir_ty.hir_id, hir_ty.span);
                }
            }
        }
    }

    fn check_trait_item(&mut self, cx: &LateContext<'tcx>, item: &'tcx TraitItem<'tcx>) {
        let def_id = item.owner_id.to_def_id();
        match &item.kind {
            TraitItemKind::Fn(sig, _) => check_fn_sig(cx, def_id, sig.decl),
            TraitItemKind::Const(hir_ty, _) | TraitItemKind::Type(_, Some(hir_ty)) => {
                let resolved = resolved_type_of(cx, def_id);
                if ty_contains_pathbuf(cx, resolved)
                    && !hir_ty_explicitly_mentions_pathbuf(cx, hir_ty)
                {
                    emit(cx, hir_ty.hir_id, hir_ty.span);
                }
            }
            TraitItemKind::Type(_, None) => {}
        }
    }

    fn check_local(&mut self, cx: &LateContext<'tcx>, local: &'tcx LetStmt<'tcx>) {
        if local.span.from_expansion() {
            return;
        }
        // Check wild bindings like `let _ = dir.join("a")` when type annotation
        // is absent (named bindings are checked in `check_pat`).
        if matches!(local.pat.kind, PatKind::Wild) && local.ty.is_none() {
            if let Some(ty) = cx.typeck_results().node_type_opt(local.pat.hir_id) {
                if ty_contains_pathbuf(cx, ty) {
                    emit(cx, local.hir_id, local.pat.span);
                }
            }
        }
    }

    fn check_pat(&mut self, cx: &LateContext<'tcx>, pat: &'tcx Pat<'tcx>) {
        if pat.span.from_expansion() {
            return;
        }
        let PatKind::Binding(..) = pat.kind else {
            return;
        };
        // Skip function parameters whose signature is already checked by
        // `check_ty` / `check_fn_sig` (and which may have no body in traits).
        if matches!(cx.tcx.parent_hir_node(pat.hir_id), Node::Param(_)) {
            return;
        }
        // Skip bindings in a `let` statement whose explicit type annotation
        // already spells `PathBuf` (avoid duplicate diagnostic with `check_ty`).
        if let Node::LetStmt(local) = cx.tcx.parent_hir_node(pat.hir_id) {
            if let Some(hir_ty) = local.ty {
                if hir_ty_explicitly_mentions_pathbuf(cx, hir_ty) {
                    return;
                }
            }
        }
        let Some(ty) = cx.typeck_results().node_type_opt(pat.hir_id) else {
            return;
        };
        if ty_contains_pathbuf(cx, ty) {
            emit(cx, pat.hir_id, pat.span);
        }
    }

    fn check_expr(&mut self, cx: &LateContext<'tcx>, expr: &'tcx Expr<'tcx>) {
        if expr.span.from_expansion() {
            return;
        }
        match expr.kind {
            ExprKind::Path(qpath) => {
                if let Res::Def(_, def_id) = cx.qpath_res(&qpath, expr.hir_id) {
                    if is_pathbuf_or_assoc(cx, def_id) {
                        emit(cx, expr.hir_id, expr.span);
                    }
                }
            }
            ExprKind::Call(callee, _) => {
                if is_callee_pathbuf_path(cx, callee) {
                    return;
                }
                if let Some(ty) = cx.typeck_results().expr_ty_opt(expr) {
                    if ty_contains_pathbuf(cx, ty) {
                        emit(cx, expr.hir_id, expr.span);
                    }
                }
            }
            ExprKind::MethodCall(..) | ExprKind::Struct(..) | ExprKind::Closure(..) => {
                if let Some(ty) = cx.typeck_results().expr_ty_opt(expr) {
                    if ty_contains_pathbuf(cx, ty) {
                        emit(cx, expr.hir_id, expr.span);
                    }
                }
            }
            _ => {}
        }
    }
}

#[test]
fn ui() {
    dylint_testing::ui_test(env!("CARGO_PKG_NAME"), "ui");
}
