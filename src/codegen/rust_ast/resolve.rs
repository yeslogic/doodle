//! Static analysis module to determine the correct form to normalize an [`OwnedRustExpr`] to, based on the type of the expression
//! and the codegen [`SourceContext`] that stores various type properties (e.g. whether a type is copyable, etc.) for ad-hoc types.
use super::*;
use crate::codegen::{
    model::{READ_ARRAY_IS_COPY, VIEW_OBJECT_IS_COPY},
    rust_ast::{analysis::SourceContext, var_container::VarBinder},
};

/// Minimal property-set used to determine the correct [`OwnedKind`] for an [`OwnedRustExpr`]
/// based on inference over its type.
///
/// There are three possible [`OwnedKind`]s that a [`Solution`] can entail:
///
/// * [`OwnedKind::Copied`] - the type is `Copy` and not a reference, so it can be copied by value without extra syntax (`x` becomes `x`).
///   This includes slice-references (`&[T]`), where it is the reference that is copied, as the unsized `[T]` can be neither dereferenced nor cloned by value.
/// * [`OwnedKind::Deref`] - the underlying type is `Copy` but it is held behind a reference, so it needs to be dereferenced to copy to an owned value (`x` becomes `*x`)
/// * [`OwnedKind::Cloned`] - the underlying type is not `Copy`, so whether or not it is a reference, it must be cloned to produce an owned value (`x` becomes `x.clone()`)
pub(crate) struct Solution {
    /// `true` if the type in question implements `Copy`, `false` otherwise
    is_copy: bool,
    /// `true` if the type in question is a reference, `false` otherwise
    is_ref: bool,
}

/// Context for [`Resolvable::resolve`]: the properties of ad-hoc types, and the function parameters in scope
/// whose types in the signature may differ from the types their usage-sites were elaborated with.
#[derive(Clone)]
pub(crate) struct ResolveScope<'a> {
    types: &'a SourceContext<'a>,
    /// Immutably borrowed parameters of the enclosing function that are not shadowed, with their types in its signature.
    ///
    /// The body of a decoder-function is elaborated without regard for [`RustType::selective_borrow`], so for a parameter `x: &[T]`,
    /// the [`Lens`] of an [`OwnedRustExpr`] over `x` reports `Vec<T>`.
    borrowed_params: Vec<(&'a Label, &'a RustType)>,
}

impl<'a> ResolveScope<'a> {
    /// Constructs the top-level scope, outside of any function.
    pub(crate) fn new(types: &'a SourceContext<'a>) -> Self {
        Self {
            types,
            borrowed_params: Vec::new(),
        }
    }

    /// Returns the scope at the start of the body of a function with signature `sig`.
    fn enter_fn<'b>(&'b self, sig: &'b FnSig) -> ResolveScope<'b> {
        let borrowed_params = sig
            .args
            .iter()
            .filter(|(_, ty)| {
                matches!(
                    ty,
                    RustType::Atom(AtomType::Comp(CompType::Borrow(_, Mut::Immutable, _)))
                )
            })
            .map(|(name, ty)| (name, ty))
            .collect();
        ResolveScope {
            types: self.types,
            borrowed_params,
        }
    }

    /// Removes any parameters shadowed by the bindings that `binder` introduces.
    fn shadow(&mut self, binder: &impl VarBinder) {
        self.borrowed_params
            .retain(|(name, _)| !binder.binds_var(*name));
    }

    /// Returns a copy of `self` after [`shadow`](Self::shadow)ing by `binder`.
    fn shadowed_by(&self, binder: &impl VarBinder) -> Self {
        let mut scope = self.clone();
        scope.shadow(binder);
        scope
    }

    /// Returns the type `expr` has in the enclosing signature, if it is a borrowed parameter.
    fn borrowed_param_type(&self, expr: &RustExpr) -> Option<&'a RustType> {
        let var = expr.as_local()?;
        self.borrowed_params
            .iter()
            .find_map(|(name, ty)| (*name == var).then_some(*ty))
    }
}

/// Trait used for in-place mutative [`OwnedKind`] resolution for an AST node-type whose values can potentially embed [`OwnedRustExpr`] that might be unresolved.
pub trait Resolvable {
    /// Performs a recursive traversal of the AST node, mutating any unresolved [`OwnedRustExpr`]s it contains to subsitute the correct [`OwnedKind`]
    /// based on the type of the expression and the [`ResolveScope`] provided.
    fn resolve(&mut self, ctx: &ResolveScope<'_>);
}

impl<T: Resolvable> Resolvable for Box<T> {
    fn resolve(&mut self, ctx: &ResolveScope<'_>) {
        self.as_mut().resolve(ctx);
    }
}

impl<T: Resolvable> Resolvable for Vec<T> {
    fn resolve(&mut self, ctx: &ResolveScope<'_>) {
        self.iter_mut().for_each(|item| item.resolve(ctx));
    }
}

impl<T: Resolvable> Resolvable for Option<T> {
    fn resolve(&mut self, ctx: &ResolveScope<'_>) {
        if let Some(t) = self {
            t.resolve(ctx);
        }
    }
}

impl Resolvable for RustProgram {
    fn resolve(&mut self, ctx: &ResolveScope<'_>) {
        self.items.resolve(ctx)
    }
}

impl Resolvable for RustItem {
    fn resolve(&mut self, ctx: &ResolveScope<'_>) {
        self.decl.resolve(ctx)
    }
}

impl Resolvable for RustDecl {
    fn resolve(&mut self, ctx: &ResolveScope<'_>) {
        match self {
            RustDecl::Function(f) => f.resolve(ctx),
            RustDecl::TypeDef(..) => (),
            RustDecl::TraitImpl(t) => t.resolve(ctx),
        }
    }
}

impl Resolvable for RustTraitImpl {
    fn resolve(&mut self, ctx: &ResolveScope<'_>) {
        self.body.resolve(ctx)
    }
}

impl Resolvable for TraitItem {
    fn resolve(&mut self, ctx: &ResolveScope<'_>) {
        match self {
            TraitItem::Method(f) => f.resolve(ctx),
            TraitItem::AssocType(..) => (),
            TraitItem::Const(.., expr) => expr.resolve(ctx),
        }
    }
}

impl Resolvable for RustFn {
    fn resolve(&mut self, ctx: &ResolveScope<'_>) {
        resolve_block(&mut self.body, &ctx.enter_fn(&self.sig));
    }
}

/// Resolves a single statement, without regard for the scope of any binding it introduces.
///
/// `RustStmt` deliberately does not implement [`Resolvable`], so that a list of statements can only be resolved
/// using [`resolve_block`], and not using the scope-unaware `impl Resolvable for Vec<T>`.
fn resolve_stmt(stmt: &mut RustStmt, ctx: &ResolveScope<'_>) {
    match stmt {
        RustStmt::LetPattern(_, expr, else_stmt) => {
            expr.resolve(ctx);
            if let Some(stmt) = else_stmt {
                resolve_stmt(stmt, ctx);
            }
        }
        RustStmt::Let(.., expr)
        | RustStmt::Reassign(.., expr)
        | RustStmt::Return(.., expr)
        | RustStmt::Expr(expr) => expr.resolve(ctx),
    }
}

/// Resolves a list of statements in order, and returns the scope in effect after the last one.
fn resolve_block<'a>(stmts: &mut [RustStmt], ctx: &ResolveScope<'a>) -> ResolveScope<'a> {
    let mut scope = ctx.clone();
    for stmt in stmts {
        resolve_stmt(stmt, &scope);
        scope.shadow(stmt);
    }
    scope
}

/// Resolves the right-hand sides of a list of match-cases, each in the scope of its own pattern.
fn resolve_cases(cases: &mut [RustMatchCase], ctx: &ResolveScope<'_>) {
    for (lhs, rhs) in cases {
        resolve_block(rhs, &ctx.shadowed_by(lhs));
    }
}

impl Resolvable for RustControl {
    fn resolve(&mut self, ctx: &ResolveScope<'_>) {
        // scope of the loop-body, for loops that bind a variable
        let body_scope = ctx.shadowed_by(self);
        match self {
            RustControl::Loop(stmts) => {
                resolve_block(stmts, &body_scope);
            }
            RustControl::While(expr, stmts)
            | RustControl::ForRange0(.., expr, stmts)
            | RustControl::ForIter(.., expr, stmts) => {
                expr.resolve(ctx);
                resolve_block(stmts, &body_scope);
            }
            RustControl::If(pred, b_true, b_false) => {
                pred.resolve(ctx);
                resolve_block(b_true, ctx);
                if let Some(b_false) = b_false {
                    resolve_block(b_false, ctx);
                }
            }
            RustControl::Match(expr, body) => {
                expr.resolve(ctx);
                match body {
                    RustMatchBody::Irrefutable(items) => resolve_cases(items, ctx),
                    RustMatchBody::Refutable(items, rust_catch_all) => {
                        if let RustCatchAll::ReturnErrorValue { value } = rust_catch_all {
                            value.resolve(ctx);
                        }
                        resolve_cases(items, ctx);
                    }
                }
            }
            RustControl::Break => (),
        }
    }
}

impl Resolvable for RustExpr {
    fn resolve(&mut self, ctx: &ResolveScope<'_>) {
        match self {
            RustExpr::Void => (),
            RustExpr::ConstNum(..) => (),
            RustExpr::Owned(owned) => owned.resolve(ctx),
            RustExpr::OwnedOption(_, owned_kind) => {
                if let OwnedKind::Unresolved(lens) = owned_kind {
                    let sol = solve_lens(lens, ctx.types);
                    if sol.is_copy {
                        if sol.is_ref {
                            *owned_kind = OwnedKind::Deref;
                        } else {
                            *owned_kind = OwnedKind::Copied;
                        }
                    } else {
                        *owned_kind = OwnedKind::Cloned;
                    }
                }
            }
            RustExpr::ArrayLit(arr) => arr.resolve(ctx),
            RustExpr::PrimitiveLit(..) | RustExpr::Entity(..) => (),
            RustExpr::MethodCall(recv, .., args) => {
                recv.resolve(ctx);
                args.resolve(ctx);
            }
            RustExpr::Invoke(_, args) => {
                args.resolve(ctx);
            }
            RustExpr::FunctionCall(fun, args) => {
                fun.resolve(ctx);
                args.resolve(ctx);
            }
            RustExpr::Tuple(args) => args.resolve(ctx),
            RustExpr::Struct(.., str) => str.resolve(ctx),
            RustExpr::Try(expr)
            | RustExpr::FieldAccess(expr, ..)
            | RustExpr::Borrow(expr)
            | RustExpr::ResultOk(_, expr)
            | RustExpr::ResultErr(expr)
            | RustExpr::Macro(RustMacro::Matches(expr, _))
            | RustExpr::BorrowMut(expr) => expr.resolve(ctx),
            RustExpr::Macro(RustMacro::Vec(v)) => match v {
                VecExpr::Nil => (),
                VecExpr::Single(expr) => expr.resolve(ctx),
                VecExpr::Repeat(expr, count) => {
                    expr.resolve(ctx);
                    count.resolve(ctx);
                }
                VecExpr::List(exprs) => exprs.resolve(ctx),
            },
            RustExpr::Macro(RustMacro::Log(_, msg)) => msg.args.resolve(ctx),
            RustExpr::Operation(op) => op.resolve(ctx),
            RustExpr::BlockScope(stmts, expr) => {
                let tail_scope = resolve_block(stmts, ctx);
                expr.resolve(&tail_scope);
            }
            RustExpr::Control(ctrl) => ctrl.resolve(ctx),
            RustExpr::Closure(closure) => {
                let body_scope = ctx.shadowed_by(closure);
                match &mut closure.1 {
                    ClosureBody::Expression(expr) => expr.resolve(&body_scope),
                    ClosureBody::Statements(stmts) => {
                        resolve_block(stmts, &body_scope);
                    }
                }
            }
            RustExpr::Index(expr, ix) => {
                expr.resolve(ctx);
                ix.resolve(ctx);
            }
            RustExpr::Slice(expr0, expr1, expr2) => {
                expr0.resolve(ctx);
                expr1.resolve(ctx);
                expr2.resolve(ctx);
            }
            RustExpr::RangeExclusive(expr0, expr1) => {
                expr0.resolve(ctx);
                expr1.resolve(ctx);
            }
        }
    }
}

impl Resolvable for RustOp {
    fn resolve(&mut self, ctx: &ResolveScope<'_>) {
        match self {
            RustOp::InfixOp(.., lhs, rhs) => {
                lhs.resolve(ctx);
                rhs.resolve(ctx);
            }
            RustOp::PrefixOp(_, expr) | RustOp::AsCast(expr, _) => expr.resolve(ctx),
        }
    }
}

impl Resolvable for StructExpr {
    fn resolve(&mut self, ctx: &ResolveScope<'_>) {
        match self {
            StructExpr::Empty => (),
            StructExpr::Tuple(elts) => elts.resolve(ctx),
            StructExpr::Record(flds) => flds.iter_mut().for_each(|(_, fld)| fld.resolve(ctx)),
        }
    }
}

impl Resolvable for OwnedRustExpr {
    fn resolve(&mut self, ctx: &ResolveScope<'_>) {
        if let OwnedKind::Unresolved(lens) = &mut self.kind {
            // the signature of the enclosing function takes precedence over the elaborated type
            let sol = match ctx.borrowed_param_type(&self.expr) {
                Some(ty) => solve_type(ty, ctx.types),
                None => solve_lens(lens, ctx.types),
            };
            if sol.is_copy {
                if sol.is_ref {
                    self.kind = OwnedKind::Deref;
                } else {
                    self.kind = OwnedKind::Copied;
                }
            } else {
                self.kind = OwnedKind::Cloned;
            }
        }
    }
}

/// Produces a [`Solution`] for a RustType based on a SourceContext
fn solve_type(ty: &RustType, ctx: &SourceContext<'_>) -> Solution {
    match ty {
        RustType::Atom(at) => match at {
            AtomType::Prim(_) | AtomType::Signed(_) => Solution {
                is_copy: true,
                is_ref: false,
            },
            AtomType::TypeRef(lt) => match lt {
                LocalType::LocalDef(ix, ..) => {
                    let is_copy = ctx.get_copy(*ix);
                    let is_ref = false;
                    Solution { is_copy, is_ref }
                }
                LocalType::External(..) => unreachable!("external type cannot be solved"),
            },
            AtomType::Comp(ct) => solve_comp_type(ct, ctx),
        },
        RustType::AnonTuple(rust_types) => {
            let mut is_copy = true;
            for ty in rust_types.iter() {
                let sol = solve_type(ty, ctx);
                is_copy &= sol.is_copy;
            }
            Solution {
                is_copy,
                is_ref: false,
            }
        }
        RustType::ReadArray(..) => Solution {
            is_copy: READ_ARRAY_IS_COPY,
            is_ref: false,
        },
        RustType::ViewObject(..) => Solution {
            is_copy: VIEW_OBJECT_IS_COPY,
            is_ref: false,
        },
        RustType::Verbatim(..) => unreachable!("unsolvable verbatim type: {ty:?}"),
    }
}

fn solve_comp_type(ct: &CompType, ctx: &SourceContext<'_>) -> Solution {
    match ct {
        CompType::Vec(..) | CompType::RecBox(..) => Solution {
            is_copy: false,
            is_ref: false,
        },
        CompType::RawSlice(..) => {
            Solution {
                // NOTE - [T] is never copy, even for `T: Copy`; only known-size `[T; N]` can be Copy
                is_copy: false,
                // NOTE - even though &[T] is a reference, [T] itself is not a reference; this doesn't end up mattering because `[T]` can never be the type of a legal expression
                is_ref: false,
            }
        }
        CompType::Option(inner) | CompType::Result(inner, _) => {
            let Solution { is_copy, .. } = solve_type(inner, ctx);
            Solution {
                is_copy,
                is_ref: false,
            }
        }
        // NOTE - an owned `[T]` cannot be obtained from `&[T]` by dereference or clone, so the reference itself is what gets copied
        CompType::Borrow(_, Mut::Immutable, t)
            if matches!(
                t.as_ref(),
                RustType::Atom(AtomType::Comp(CompType::RawSlice(..)))
            ) =>
        {
            Solution {
                is_copy: true,
                is_ref: false,
            }
        }
        CompType::Borrow(.., t) => {
            let Solution { is_copy, .. } = solve_type(t, ctx);
            Solution {
                is_copy,
                is_ref: true,
            }
        }
        CompType::PhantomData(..) => Solution {
            is_copy: true,
            is_ref: false,
        },
    }
}

fn expand_lens<'a>(lens: &'a Lens<RustType>, ctx: &SourceContext<'_>) -> Cow<'a, RustType> {
    match lens {
        Lens::Ground(ty) => Cow::Borrowed(ty),
        Lens::ElemOf(lens) => {
            let ty0 = expand_lens(lens.as_ref(), ctx);
            Cow::Owned(get_elem(ty0.as_ref(), ctx))
        }
        Lens::FieldAccess(SubIdent::ByName(lab), lens) => {
            let ty0 = expand_lens(lens.as_ref(), ctx);
            Cow::Owned(get_field(ty0.as_ref(), lab, ctx))
        }
        Lens::FieldAccess(SubIdent::ByPosition(ix), lens) => {
            let ty0 = expand_lens(lens.as_ref(), ctx);
            Cow::Owned(get_pos(ty0.as_ref(), *ix))
        }
        Lens::ParamOf(lens) => {
            let ty0 = expand_lens(lens.as_ref(), ctx);
            Cow::Owned(get_param(ty0.as_ref(), ctx))
        }
    }
}

fn get_field_def(def: &RustTypeDecl, lab: &str) -> RustType {
    match &def.def {
        RustTypeDef::Enum(..) => unreachable!("bad Field on enum: {def:?}"),
        RustTypeDef::Struct(str) => match str {
            RustStruct::Record(fields) => {
                fields
                    .iter()
                    .find(|f| f.0.as_ref() == lab)
                    .cloned()
                    .unwrap_or_else(|| panic!("missing field `{lab}` in {def:?}"))
                    .1
            }
        },
    }
}

fn get_field(ty: &RustType, lab: &str, ctx: &SourceContext<'_>) -> RustType {
    match ty {
        RustType::Atom(at) => match at {
            AtomType::TypeRef(lt) => match lt {
                LocalType::LocalDef(ix, ..) => {
                    let def = ctx.get_def(*ix);
                    get_field_def(def, lab)
                }
                LocalType::External(..) => unreachable!("external type cannot be solved: {ty:?}"),
            },
            AtomType::Comp(CompType::Borrow(.., ty0)) => get_field(ty0, lab, ctx),
            _ => unreachable!("bad Field on non-record: {ty:?}"),
        },
        _ => unreachable!("bad Field on non-record: {ty:?}"),
    }
}

fn get_elem(ty: &RustType, _ctx: &SourceContext<'_>) -> RustType {
    match ty {
        RustType::Atom(AtomType::Comp(ct)) => match ct {
            CompType::RawSlice(ty0) | CompType::Vec(ty0) => ty0.as_ref().clone(),
            CompType::Borrow(.., ty) => get_elem(ty.as_ref(), _ctx),
            _ => unreachable!("bad ElemOf on non-array: {ty:?}"),
        },
        RustType::ReadArray(_, _mt0) => {
            unimplemented!("[HOLE]: no set logic for get_elem@ReadArray")
        }
        _ => unreachable!("bad ElemOf on non-array: {ty:?}"),
    }
}

fn get_param(ty: &RustType, _ctx: &SourceContext<'_>) -> RustType {
    match ty {
        RustType::Atom(AtomType::Comp(ct)) => match ct {
            CompType::Option(ty0) => ty0.as_ref().clone(),
            CompType::Borrow(.., ty) => get_param(ty.as_ref(), _ctx),
            _ => unreachable!("bad ParamOf on non-generic: {ty:?}"),
        },
        _ => unreachable!("bad ParamOf on non-generic: {ty:?}"),
    }
}

fn get_pos(ty: &RustType, ix: usize) -> RustType {
    match ty {
        RustType::AnonTuple(elts) => elts[ix].clone(),
        RustType::Atom(AtomType::Comp(CompType::Borrow(.., ty))) => get_pos(ty.as_ref(), ix),
        _ => unreachable!("bad Position on non-tuple: {ty:?}"),
    }
}

fn solve_lens(lens: &Lens<RustType>, ctx: &SourceContext<'_>) -> Solution {
    let ty = expand_lens(lens, ctx);
    solve_type(ty.as_ref(), ctx)
}
