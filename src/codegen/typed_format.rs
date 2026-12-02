use crate::format::FailMsg;
use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::rc::Rc;

use num_bigint::BigInt;

use super::rust_ast::{LtIdent, PrimType, RustType, RustTypeDecl};
use super::{AtomType, LocalType};
use crate::bounds::Bounds;
use crate::byte_set::ByteSet;
use crate::codegen::rust_ast::{RustLt, RustParams, UseParams};
use crate::numeric::core::{Bounds as NumBounds, VOID};
use crate::numeric::elaborator::TypedExpr as TypedNumExpr;
use crate::recursion::{OpenSet, RecursiveBounds, guarded_bounds};
use crate::validation::TypedCondition;
use crate::{
    Arith, BaseKind, Endian, FormatRef, IntRel, KeySearch, Label, RepeatRange, StyleHint, TypeHint,
    UnaryOp, format::LookaheadEffect,
};

pub(crate) mod variables;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum GenType {
    Inline(RustType),
    Def((usize, Label), RustTypeDecl),
}

impl GenType {
    pub(crate) fn to_rust_type(&self) -> RustType {
        match self {
            GenType::Inline(rt) => rt.clone(),
            GenType::Def((ix, lbl), RustTypeDecl { lt, .. }) => {
                let params = match lt {
                    Some(lt) => RustParams {
                        lt_params: vec![RustLt::Named(lt.clone())],
                        ..Default::default()
                    },
                    None => Default::default(),
                };
                RustType::defined(*ix, lbl.clone(), params)
            }
        }
    }

    pub(crate) fn as_vec_type(&self) -> Option<&RustType> {
        match self {
            GenType::Inline(rt) => rt.as_vec_type(),
            _ => None,
        }
    }

    /// Attempt to extract the type-index and corresponding name (`Label`) (along with any generic parameters) from `self`.
    ///
    /// Returns `None` if the type in question is not itself a concrete definition (`GenType::Def`)
    /// or an abstract reference to a locally-defined adhoc type (`GenType::Inline` of nested `LocalType::LocalDef`).
    pub(crate) fn try_as_adhoc(&self) -> Option<(usize, &Label, Option<Box<UseParams>>)> {
        match self {
            GenType::Def((ix, lbl), RustTypeDecl { lt, .. }) => Some((
                *ix,
                lbl,
                lt.clone()
                    .map(|lt| Box::new(RustParams::from_lt(RustLt::Named(lt)))),
            )),
            GenType::Inline(RustType::Atom(AtomType::TypeRef(LocalType::LocalDef(
                ix,
                lbl,
                params,
            )))) => Some((*ix, lbl, params.clone())),
            _ => None,
        }
    }

    /// Determines whether a given [`GenType`] implements the `Copy` trait.
    pub(crate) fn is_copy(&self) -> bool {
        match self {
            GenType::Inline(rust_type) => rust_type.can_be_copy(),
            // TODO - infer recursive Copy of local definitions, if possible
            GenType::Def(_, rust_type_decl) => rust_type_decl.def.can_be_copy(),
        }
    }

    #[expect(dead_code)]
    pub(crate) fn lt_param(&self) -> Option<&LtIdent> {
        match self {
            GenType::Inline(rust_type) => rust_type.lt_param(),
            GenType::Def(_, rust_type_decl) => rust_type_decl.lt_param(),
        }
    }

    pub(crate) fn try_to_num_type(&self) -> Option<super::rust_ast::NumType> {
        let rust_type = self.to_rust_type();
        rust_type.try_as_num()
    }
}

impl<TypeRep> std::hash::Hash for TypedFormat<TypeRep> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let disc = core::mem::discriminant(self);
        disc.hash(state);
        match self {
            TypedFormat::FormatCall(_, level, args, views, _) => {
                level.hash(state);
                args.hash(state);
                views.hash(state);
            }
            TypedFormat::SkipRemainder
            | TypedFormat::Pos(_)
            | TypedFormat::Fail(_)
            | TypedFormat::EndOfInput => {}
            TypedFormat::DecodeBytes(_, expr, inner) => {
                expr.hash(state);
                inner.hash(state);
            }
            TypedFormat::ParseFromView(_, view, inner) => {
                view.hash(state);
                inner.hash(state);
            }
            TypedFormat::Align(n) => n.hash(state),
            TypedFormat::Byte(bs) => bs.hash(state),
            TypedFormat::Variant(_tr, lbl, inner) => {
                lbl.hash(state);
                inner.hash(state);
            }
            TypedFormat::Union(_, branches) | TypedFormat::UnionNondet(_, branches) => {
                branches.hash(state)
            }
            TypedFormat::Tuple(_, elts) => elts.hash(state),
            TypedFormat::Sequence(_, elts) => elts.hash(state),
            TypedFormat::RepeatCount(_, n, inner) => {
                n.hash(state);
                inner.hash(state);
            }
            TypedFormat::ForEach(_, expr, lbl, inner) => {
                expr.hash(state);
                lbl.hash(state);
                inner.hash(state);
            }
            TypedFormat::RepeatBetween(_, range, inner) => {
                range.hash(state);
                inner.hash(state);
            }
            TypedFormat::RepeatUntilLast(_, f, inner)
            | TypedFormat::RepeatUntilSeq(_, f, inner) => {
                f.hash(state);
                inner.hash(state);
            }
            TypedFormat::AccumUntil(_, f, g, init, _, inner) => {
                f.hash(state);
                g.hash(state);
                init.hash(state);
                inner.hash(state);
            }
            TypedFormat::Maybe(_, cond, inner) => {
                cond.hash(state);
                inner.hash(state);
            }
            TypedFormat::Repeat(_, inner)
            | TypedFormat::Repeat1(_, inner)
            | TypedFormat::Bits(_, inner)
            | TypedFormat::Peek(_, inner)
            | TypedFormat::PeekNot(_, inner)
            | TypedFormat::Phantom(_, inner)
            | TypedFormat::SkipTo(_, inner) => inner.hash(state),
            TypedFormat::Slice(_, sz, inner) => {
                sz.hash(state);
                inner.hash(state);
            }
            TypedFormat::WithRelativeOffset(_, base_addr, ofs, inner) => {
                base_addr.hash(state);
                ofs.hash(state);
                inner.hash(state);
            }
            TypedFormat::Map(_, orig, f) => {
                orig.hash(state);
                f.hash(state);
            }
            TypedFormat::Where(_, orig, cond) => {
                orig.hash(state);
                cond.hash(state);
            }
            TypedFormat::Compute(_, expr) => expr.hash(state),
            TypedFormat::LetView(_, lb, inner) => {
                lb.hash(state);
                inner.hash(state);
            }
            TypedFormat::Let(_, lb, x, inner) => {
                lb.hash(state);
                x.hash(state);
                inner.hash(state);
            }
            TypedFormat::Match(_, head, cases) => {
                head.hash(state);
                cases.hash(state);
            }
            TypedFormat::Dynamic(_, lb, dynf, inner) => {
                lb.hash(state);
                dynf.hash(state);
                inner.hash(state);
            }
            TypedFormat::Apply(_, lbl, _) => lbl.hash(state),
            TypedFormat::LetFormat(_, f0, lbl, f) => {
                f0.hash(state);
                lbl.hash(state);
                f.hash(state);
            }
            TypedFormat::MonadSeq(_, f0, f) => {
                f0.hash(state);
                f.hash(state);
            }
            TypedFormat::Hint(_, hint, f) => {
                hint.hash(state);
                f.hash(state);
            }
            #[cfg(feature = "format_enforce")]
            TypedFormat::Enforce(_, f) => {
                f.hash(state);
            }
            TypedFormat::Permit(_, f, dft) => {
                f.hash(state);
                dft.hash(state);
            }
            TypedFormat::LiftedOption(_, opt_f) => opt_f.hash(state),
            TypedFormat::WithView(_, ident, vf) => {
                ident.hash(state);
                vf.hash(state);
            }
        }
    }
}

/// Shared, write-once slot for the elaborated body of the level a `FormatCall` refers to.
///
/// An elaboration creates one `LevelCell` per level, and every `FormatCall` occurrence of that
/// level holds a clone of it. The cell is created empty when elaboration of the level's body
/// begins (see `Elaborator::elaborate_format`'s `Format::ItemVar` arm) and set once that body is
/// finished, so an occurrence reached in between (a self- or sibling-reference while the level is
/// still open) sees the same body as every other occurrence once it is set.
///
/// The body of a recursive level contains a `FormatCall` holding its own cell, so a `TypedFormat`
/// tree can be cyclic through `LevelCell`s. Hence:
///
/// - equality is identity: two cells are equal only if they are the same cell. Within one
///   elaboration that coincides with structural equality, since a level has exactly one cell and
///   `FormatCall` compares its level before its cell.
/// - `Debug` prints a cell's body only where that cell is not already being printed, and
///   `<recursive>` where it is.
pub struct LevelCell<TypeRep>(Rc<OnceCell<Rc<TypedFormat<TypeRep>>>>);

impl<TypeRep> LevelCell<TypeRep> {
    /// A cell for a level whose body is not yet elaborated.
    pub(crate) fn open() -> Self {
        LevelCell(Rc::new(OnceCell::new()))
    }

    /// A cell for a level whose body is already elaborated.
    pub(crate) fn resolved(body: Rc<TypedFormat<TypeRep>>) -> Self {
        LevelCell(Rc::new(OnceCell::from(body)))
    }

    /// The level's body, or `None` if its elaboration is still in progress.
    pub(crate) fn get(&self) -> Option<&Rc<TypedFormat<TypeRep>>> {
        self.0.get()
    }

    /// Sets the level's body.
    ///
    /// # Panics
    ///
    /// Panics if the body was already set.
    pub(crate) fn set(&self, body: Rc<TypedFormat<TypeRep>>) {
        if self.0.set(body).is_err() {
            panic!("LevelCell::set: level body already set");
        }
    }

    /// The level's body, for use once elaboration is complete.
    ///
    /// # Panics
    ///
    /// Panics if the level's elaboration is still in progress.
    pub(crate) fn body(&self) -> &TypedFormat<TypeRep> {
        self.get()
            .expect("LevelCell::body: level body read before its elaboration finished")
    }
}

impl<TypeRep> Clone for LevelCell<TypeRep> {
    fn clone(&self) -> Self {
        LevelCell(self.0.clone())
    }
}

impl<TypeRep> PartialEq for LevelCell<TypeRep> {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl<TypeRep> Eq for LevelCell<TypeRep> {}

impl<TypeRep: std::fmt::Debug> std::fmt::Debug for LevelCell<TypeRep> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::thread_local! {
            /// Addresses of the cells whose bodies are currently being printed.
            static PRINTING: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());
        }
        let Some(body) = self.get() else {
            return f.write_str("LevelCell(<open>)");
        };
        let addr = Rc::as_ptr(&self.0) as usize;
        if !PRINTING.with_borrow_mut(|printing| printing.insert(addr)) {
            return f.write_str("LevelCell(<recursive>)");
        }
        let ret = f.debug_tuple("LevelCell").field(body).finish();
        PRINTING.with_borrow_mut(|printing| printing.remove(&addr));
        ret
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypedFormat<TypeRep> {
    FormatCall(
        TypeRep,
        usize,
        Vec<(Label, TypedExpr<TypeRep>)>,
        Vec<(Label, TypedViewExpr<TypeRep>)>,
        LevelCell<TypeRep>,
    ),
    ForEach(
        TypeRep,
        Box<TypedExpr<TypeRep>>,
        Label,
        Box<TypedFormat<TypeRep>>,
    ),
    /// [`Format::FailWith`](crate::Format::FailWith), with its message
    Fail(FailMsg),
    EndOfInput,
    Align(NonZeroUsize),
    Byte(ByteSet),
    Variant(TypeRep, Label, Box<TypedFormat<TypeRep>>),
    Union(TypeRep, Vec<TypedFormat<TypeRep>>),
    UnionNondet(TypeRep, Vec<TypedFormat<TypeRep>>),
    Tuple(TypeRep, Vec<TypedFormat<TypeRep>>),
    Sequence(TypeRep, Vec<TypedFormat<TypeRep>>),
    Repeat(TypeRep, Box<TypedFormat<TypeRep>>),
    Repeat1(TypeRep, Box<TypedFormat<TypeRep>>),
    RepeatCount(TypeRep, Box<TypedExpr<TypeRep>>, Box<TypedFormat<TypeRep>>),
    RepeatBetween(TypeRep, RepeatRange, Box<TypedFormat<TypeRep>>),
    RepeatUntilLast(TypeRep, Box<TypedExpr<TypeRep>>, Box<TypedFormat<TypeRep>>),
    RepeatUntilSeq(TypeRep, Box<TypedExpr<TypeRep>>, Box<TypedFormat<TypeRep>>),
    Maybe(TypeRep, Box<TypedExpr<TypeRep>>, Box<TypedFormat<TypeRep>>),
    Peek(TypeRep, Box<TypedFormat<TypeRep>>),
    PeekNot(TypeRep, Box<TypedFormat<TypeRep>>),
    Slice(TypeRep, Box<TypedExpr<TypeRep>>, Box<TypedFormat<TypeRep>>),
    Bits(TypeRep, Box<TypedFormat<TypeRep>>),
    WithRelativeOffset(
        TypeRep,
        Box<TypedExpr<TypeRep>>,
        Box<TypedExpr<TypeRep>>,
        Box<TypedFormat<TypeRep>>,
    ),
    Map(TypeRep, Box<TypedFormat<TypeRep>>, Box<TypedExpr<TypeRep>>),
    Where(TypeRep, Box<TypedFormat<TypeRep>>, TypedCondition<TypeRep>),
    Compute(TypeRep, Box<TypedExpr<TypeRep>>),
    Let(
        TypeRep,
        Label,
        Box<TypedExpr<TypeRep>>,
        Box<TypedFormat<TypeRep>>,
    ),
    Match(
        TypeRep,
        Box<TypedExpr<TypeRep>>,
        Vec<(TypedPattern<TypeRep>, TypedFormat<TypeRep>)>,
    ),
    Dynamic(
        TypeRep,
        Label,
        TypedDynFormat<TypeRep>,
        Box<TypedFormat<TypeRep>>,
    ),
    Apply(TypeRep, Label, Rc<TypedDynFormat<TypeRep>>),
    Pos(TypeRep),
    SkipRemainder,
    DecodeBytes(TypeRep, Box<TypedExpr<TypeRep>>, Box<TypedFormat<TypeRep>>),
    ParseFromView(TypeRep, TypedViewExpr<TypeRep>, Box<TypedFormat<TypeRep>>),
    LetFormat(
        TypeRep,
        Box<TypedFormat<TypeRep>>,
        Label,
        Box<TypedFormat<TypeRep>>,
    ),
    MonadSeq(
        TypeRep,
        Box<TypedFormat<TypeRep>>,
        Box<TypedFormat<TypeRep>>,
    ),
    Hint(TypeRep, StyleHint, Box<TypedFormat<TypeRep>>),
    AccumUntil(
        TypeRep,
        Box<TypedExpr<TypeRep>>,
        Box<TypedExpr<TypeRep>>,
        Box<TypedExpr<TypeRep>>,
        TypeHint,
        Box<TypedFormat<TypeRep>>,
    ),
    LiftedOption(TypeRep, Option<Box<TypedFormat<TypeRep>>>),
    LetView(TypeRep, Label, Box<TypedFormat<TypeRep>>),
    WithView(TypeRep, TypedViewExpr<TypeRep>, TypedViewFormat<TypeRep>),
    Phantom(TypeRep, Box<TypedFormat<TypeRep>>),
    #[cfg(feature = "format_enforce")]
    Enforce(TypeRep, Box<TypedFormat<TypeRep>>),
    Permit(TypeRep, Box<TypedFormat<TypeRep>>, Box<TypedExpr<TypeRep>>),
    SkipTo(TypeRep, Box<TypedFormat<TypeRep>>),
}

impl TypedFormat<GenType> {
    pub const EMPTY: Self = TypedFormat::Tuple(GenType::Inline(RustType::UNIT), Vec::new());

    /// One-to-one analogue for [`Format::lookahead_bounds`](crate::Format::lookahead_bounds) that can be called referentially
    /// on a `TypedFormat` without needing to clone and erase type information.
    ///
    /// Because `TypedFormat::FormatCall` stores the resolved definition of the format it is calling into,
    /// this method does not need a `&FormatModule` parameter, unlike `Format::lookahead_bounds`.
    pub(crate) fn lookahead_bounds(&self) -> Bounds {
        self.lookahead_bounds_recursive(&mut OpenSet::new())
            .into_bounds()
    }

    /// Analog of [`Format::lookahead_bounds_recursive`](crate::Format::lookahead_bounds_recursive) (`src/format.rs`). Two distinct hazards are
    /// guarded against here, since `FormatCall`'s indirection is resolved once, eagerly, at
    /// elaboration time (unlike `Format::ItemVar`'s always-fresh `module.get_format` lookup):
    ///
    /// - `def` may still be open (see [`LevelCell`]) while the elaborator is inside that level's
    ///   own body, in which case the call reports [`RecursiveBounds::unresolved`].
    /// - once set, `def` of a recursive level leads back to a `FormatCall` of the same level, so
    ///   `open` tracks which `FormatCall` levels this traversal is currently walking.
    fn lookahead_bounds_recursive(&self, open: &mut OpenSet) -> RecursiveBounds {
        match self {
            TypedFormat::FormatCall(_gt, level, _args, _views, def) => {
                let Some(def) = def.get() else {
                    return RecursiveBounds::unresolved();
                };
                guarded_bounds(*level, open, move |open| {
                    def.lookahead_bounds_recursive(open)
                })
            }

            TypedFormat::SkipTo(_, inner) => {
                RecursiveBounds::any() + inner.lookahead_bounds_recursive(open)
            }

            TypedFormat::DecodeBytes(_, _, _)
            | TypedFormat::SkipRemainder
            | TypedFormat::Pos(_)
            | TypedFormat::Compute(_, _)
            | TypedFormat::EndOfInput
            | TypedFormat::ParseFromView(_, _, _)
            | TypedFormat::Fail(_) => RecursiveBounds::exact(0),

            TypedFormat::Peek(_, inner) | TypedFormat::PeekNot(_, inner) => {
                inner.lookahead_bounds_recursive(open)
            }

            TypedFormat::Align(n) => RecursiveBounds::new(0, n.get() - 1),
            TypedFormat::Byte(_) => RecursiveBounds::exact(1),
            TypedFormat::Variant(_, _, f) => f.lookahead_bounds_recursive(open),
            TypedFormat::Union(_, branches) | TypedFormat::UnionNondet(_, branches) => {
                let mut acc: Option<RecursiveBounds> = None;
                for f in branches {
                    let b = f.lookahead_bounds_recursive(open);
                    acc = Some(acc.map_or(b, |a| a.union(b)));
                }
                acc.unwrap()
            }
            // REVIEW - we have a more sophisticated algorithm in Format::lookahead_bounds for Sequence, should we use that here?
            TypedFormat::Tuple(_, elts) | TypedFormat::Sequence(_, elts) => {
                let mut acc: Option<RecursiveBounds> = None;
                for f in elts {
                    let b = f.lookahead_bounds_recursive(open);
                    acc = Some(acc.map_or(b, |a| a + b));
                }
                acc.unwrap_or(RecursiveBounds::exact(0))
            }
            TypedFormat::RepeatCount(_, t_exp, f) => {
                f.lookahead_bounds_recursive(open) * t_exp.bounds()
            }
            TypedFormat::RepeatBetween(_, range, f) => {
                f.lookahead_bounds_recursive(open) * range.bounds()
            }

            TypedFormat::Repeat1(_, f) | TypedFormat::RepeatUntilLast(_, _, f) => {
                f.lookahead_bounds_recursive(open) * Bounds::at_least(1)
            }

            TypedFormat::Repeat(_, _f)
            | TypedFormat::RepeatUntilSeq(_, _, _f)
            | TypedFormat::AccumUntil(.., _f) => RecursiveBounds::any(),
            // REVIEW - can we do any better than this?
            TypedFormat::ForEach(_, _expr, _lbl, _f) => RecursiveBounds::any(),
            TypedFormat::Maybe(_, _, f) => {
                RecursiveBounds::exact(0).union(f.lookahead_bounds_recursive(open))
            }

            TypedFormat::Slice(_, t_expr, _) => RecursiveBounds::resolved(t_expr.bounds()),

            TypedFormat::Bits(_, f) => f.lookahead_bounds_recursive(open).bits_to_bytes(),

            TypedFormat::WithRelativeOffset(_, _base_addr_expr, _offset_expr, _inner) => {
                RecursiveBounds::any()
            }

            TypedFormat::Map(_, f, _)
            | TypedFormat::Where(_, f, _)
            | TypedFormat::Dynamic(_, _, _, f)
            | TypedFormat::Let(_, _, _, f)
            | TypedFormat::LetView(_, _, f) => f.lookahead_bounds_recursive(open),

            TypedFormat::Match(_, _, branches) => {
                let mut acc: Option<RecursiveBounds> = None;
                for (_, f) in branches {
                    let b = f.lookahead_bounds_recursive(open);
                    acc = Some(acc.map_or(b, |a| a.union(b)));
                }
                acc.unwrap()
            }

            TypedFormat::Apply(_, _, _) => RecursiveBounds::at_least(1),
            // `f0` may read up to its own lookahead, or `f` may read up to its lookahead after `f0`'s match
            TypedFormat::LetFormat(_, f0, _, f) | TypedFormat::MonadSeq(_, f0, f) => f0
                .lookahead_bounds_recursive(open)
                .union(f.lookahead_bounds_recursive(open) + f0.match_bounds()),
            #[cfg(feature = "format_enforce")]
            TypedFormat::Enforce(.., inner) => inner.lookahead_bounds_recursive(open),
            TypedFormat::Permit(.., inner, _) | TypedFormat::Hint(.., inner) => {
                inner.lookahead_bounds_recursive(open)
            }
            TypedFormat::LiftedOption(_, f) => f.as_ref().map_or(RecursiveBounds::exact(0), |f| {
                f.lookahead_bounds_recursive(open)
            }),
            // REVIEW[epic=view-format] - is this correct?
            TypedFormat::WithView(_, _ident, _vf) => RecursiveBounds::exact(0),
            TypedFormat::Phantom(..) => RecursiveBounds::exact(0),
        }
    }

    /// Returns `true` if the format will always match zero bytes, i.e. it is non-productive.
    ///
    /// This is a conservative approximation: some formats that can match zero bytes in some cases but not others may return `false` here.
    ///
    /// Test-only since `Next::cat` switched to [`Self::lookahead_effect`].
    #[cfg(test)]
    pub(crate) fn is_nonproductive(&self) -> bool {
        // NOTE - this is a placeholder but the logic itself is sound; we only need to reimplement if we want more precision
        self.match_bounds().as_exact() == Some(0)
    }

    /// One-to-one analogue for [`crate::Format::lookahead_effect`]; `FormatCall` is not descended into,
    /// mirroring `ItemVar` there.
    pub(crate) fn lookahead_effect(&self) -> LookaheadEffect {
        match self {
            TypedFormat::Compute(..)
            | TypedFormat::Pos(_)
            | TypedFormat::Phantom(..)
            | TypedFormat::DecodeBytes(..)
            | TypedFormat::ParseFromView(..)
            | TypedFormat::WithView(..)
            | TypedFormat::LiftedOption(_, None) => LookaheadEffect::Transparent,
            TypedFormat::EndOfInput => LookaheadEffect::Terminal,
            TypedFormat::Variant(_, _, f)
            | TypedFormat::Map(_, f, _)
            | TypedFormat::Where(_, f, _)
            | TypedFormat::Let(_, _, _, f)
            | TypedFormat::LetView(_, _, f)
            | TypedFormat::Permit(_, f, _)
            | TypedFormat::Dynamic(_, _, _, f)
            | TypedFormat::Hint(_, _, f) => f.lookahead_effect(),
            TypedFormat::LiftedOption(_, Some(f)) => f.lookahead_effect(),
            #[cfg(feature = "format_enforce")]
            TypedFormat::Enforce(_, f) => f.lookahead_effect(),
            TypedFormat::Tuple(_, fs) | TypedFormat::Sequence(_, fs) => {
                LookaheadEffect::of_sequence(fs.iter().map(TypedFormat::lookahead_effect))
            }
            TypedFormat::MonadSeq(_, f0, f) | TypedFormat::LetFormat(_, f0, _, f) => {
                LookaheadEffect::of_sequence([f0.lookahead_effect(), f.lookahead_effect()])
            }
            _ => LookaheadEffect::Opaque,
        }
    }

    /// One-to-one analogue for [`Format::match_bounds`](crate::Format::match_bounds) that can be called referentially
    /// on a `TypedFormat` without needing to clone and erase type information.
    ///
    /// Because `TypedFormat::FormatCall` stores the resolved definition of the format it is calling into,
    /// this method does not need a `&FormatModule` parameter, unlike `Format::match_bounds`.
    pub(crate) fn match_bounds(&self) -> Bounds {
        self.match_bounds_recursive(&mut OpenSet::new())
            .into_bounds()
    }

    /// Analog of [`Format::match_bounds_recursive`](crate::Format::match_bounds_recursive) (`src/format.rs`) - see
    /// [`Self::lookahead_bounds_recursive`] for why `open` is needed here.
    fn match_bounds_recursive(&self, open: &mut OpenSet) -> RecursiveBounds {
        match self {
            TypedFormat::FormatCall(_gt, level, _args, _views, def) => {
                let Some(def) = def.get() else {
                    return RecursiveBounds::unresolved();
                };
                guarded_bounds(*level, open, move |open| def.match_bounds_recursive(open))
            }

            TypedFormat::DecodeBytes(_, _, _)
            | TypedFormat::ParseFromView(_, _, _)
            | TypedFormat::Compute(_, _)
            | TypedFormat::Peek(_, _)
            | TypedFormat::PeekNot(_, _)
            | TypedFormat::EndOfInput
            | TypedFormat::Pos(_)
            | TypedFormat::Fail(_) => RecursiveBounds::exact(0),

            TypedFormat::SkipTo(_, inner) => {
                RecursiveBounds::any() + inner.match_bounds_recursive(open)
            }

            TypedFormat::Align(n) => RecursiveBounds::new(0, n.get() - 1),
            TypedFormat::Byte(_) => RecursiveBounds::exact(1),
            TypedFormat::Variant(_, _, f) => f.match_bounds_recursive(open),
            TypedFormat::Union(_, branches) | TypedFormat::UnionNondet(_, branches) => {
                let mut acc: Option<RecursiveBounds> = None;
                for f in branches {
                    let b = f.match_bounds_recursive(open);
                    acc = Some(acc.map_or(b, |a| a.union(b)));
                }
                acc.unwrap()
            }
            TypedFormat::Sequence(_, elts) | TypedFormat::Tuple(_, elts) => {
                let mut total = RecursiveBounds::exact(0);
                for f in elts {
                    let b = f.match_bounds_recursive(open);
                    total = total + b;
                }
                total
            }
            TypedFormat::RepeatCount(_, t_exp, f) => {
                f.match_bounds_recursive(open) * t_exp.bounds()
            }
            TypedFormat::RepeatBetween(_, range, f) => {
                f.match_bounds_recursive(open) * range.bounds()
            }

            TypedFormat::Repeat1(_, f) | TypedFormat::RepeatUntilLast(_, _, f) => {
                f.match_bounds_recursive(open) * Bounds::at_least(1)
            }

            TypedFormat::Repeat(_, _f)
            | TypedFormat::RepeatUntilSeq(_, _, _f)
            | TypedFormat::AccumUntil(.., _f) => RecursiveBounds::any(),
            // REVIEW - can we do any better than this?
            TypedFormat::ForEach(_, _expr, _lbl, _f) => RecursiveBounds::any(),
            TypedFormat::Maybe(_, _, f) => {
                RecursiveBounds::exact(0).union(f.match_bounds_recursive(open))
            }

            TypedFormat::SkipRemainder => RecursiveBounds::any(),

            TypedFormat::Slice(_, t_expr, _) => RecursiveBounds::resolved(t_expr.bounds()),

            TypedFormat::Bits(_, f) => f.match_bounds_recursive(open).bits_to_bytes(),

            TypedFormat::WithRelativeOffset(_, _, _, _) => RecursiveBounds::exact(0),

            TypedFormat::Map(_, f, _)
            | TypedFormat::Where(_, f, _)
            | TypedFormat::Dynamic(_, _, _, f)
            | TypedFormat::Let(_, _, _, f)
            | TypedFormat::LetView(_, _, f) => f.match_bounds_recursive(open),

            TypedFormat::Match(_, _, branches) => {
                let mut acc: Option<RecursiveBounds> = None;
                for (_, f) in branches {
                    let b = f.match_bounds_recursive(open);
                    acc = Some(acc.map_or(b, |a| a.union(b)));
                }
                acc.unwrap()
            }

            TypedFormat::Apply(_, _, _) => RecursiveBounds::at_least(1),
            TypedFormat::LetFormat(_, f0, _, f1) | TypedFormat::MonadSeq(_, f0, f1) => {
                f0.match_bounds_recursive(open) + f1.match_bounds_recursive(open)
            }
            #[cfg(feature = "format_enforce")]
            TypedFormat::Enforce(.., inner) => inner.match_bounds_recursive(open),
            TypedFormat::Permit(.., inner, _) | TypedFormat::Hint(.., inner) => {
                inner.match_bounds_recursive(open)
            }
            TypedFormat::LiftedOption(_, f) => f.as_ref().map_or(RecursiveBounds::exact(0), |f| {
                f.match_bounds_recursive(open)
            }),
            // REVIEW[epic=view-format] - is this correct?
            TypedFormat::WithView(_, _ident, _vf) => RecursiveBounds::exact(0),
            TypedFormat::Phantom(..) => RecursiveBounds::exact(0),
        }
    }

    pub(crate) fn is_nullable(&self) -> bool {
        self.match_bounds().min == 0
    }

    pub(crate) fn tuple(elts: Vec<TypedFormat<GenType>>) -> Self {
        let mut elt_ts = Vec::with_capacity(elts.len());
        for elt in elts.iter() {
            let Some(elt_t) = elt.get_type() else {
                unreachable!("tuple with 'Fail' element can never be parsed successfully")
            };
            elt_ts.push(elt_t.as_ref().clone().to_rust_type());
        }
        let gt = GenType::Inline(RustType::anon_tuple(elt_ts));
        TypedFormat::Tuple(gt, elts)
    }

    /// Provided that no structurally significant Formats intervene, extracts the outermost [`StyleHint`]
    /// attached to `self`.
    ///
    /// If no `StyleHint` is attached to any non-child element of `self`, returns `None`.
    pub(crate) fn get_hint(&self) -> Option<&StyleHint> {
        match self {
            TypedFormat::Hint(_, hint, _) => Some(hint),
            // STUB - there may be cases we simply haven't thought about yet, so this catch-all isn't necessarily final
            // FIXME - figure out which cases are truly None and which might be Some
            _ => None,
        }
    }

    pub(crate) fn get_type(&self) -> Option<Cow<'_, GenType>> {
        match self {
            TypedFormat::Fail(_) => None,
            TypedFormat::SkipRemainder
            | TypedFormat::EndOfInput
            | TypedFormat::Align(_)
            | TypedFormat::Phantom(..) => Some(Cow::Owned(GenType::from(RustType::UNIT))),
            TypedFormat::Byte(_) => Some(Cow::Owned(GenType::from(PrimType::U8))),
            // REVIEW - forcing Pos to be a U64-valued format
            TypedFormat::Pos(gt)
            | TypedFormat::LetFormat(gt, ..)
            | TypedFormat::MonadSeq(gt, ..)
            | TypedFormat::Hint(gt, ..)
            | TypedFormat::Permit(gt, ..)
            | TypedFormat::DecodeBytes(gt, ..)
            | TypedFormat::ParseFromView(gt, ..)
            | TypedFormat::FormatCall(gt, ..)
            | TypedFormat::Variant(gt, ..)
            | TypedFormat::Union(gt, ..)
            | TypedFormat::UnionNondet(gt, ..)
            | TypedFormat::Tuple(gt, ..)
            | TypedFormat::Sequence(gt, ..)
            | TypedFormat::Repeat(gt, ..)
            | TypedFormat::Repeat1(gt, ..)
            | TypedFormat::ForEach(gt, ..)
            | TypedFormat::RepeatCount(gt, ..)
            | TypedFormat::RepeatBetween(gt, ..)
            | TypedFormat::RepeatUntilLast(gt, ..)
            | TypedFormat::RepeatUntilSeq(gt, ..)
            | TypedFormat::AccumUntil(gt, ..)
            | TypedFormat::Maybe(gt, ..)
            | TypedFormat::Peek(gt, ..)
            | TypedFormat::PeekNot(gt, ..)
            | TypedFormat::Slice(gt, ..)
            | TypedFormat::Bits(gt, ..)
            | TypedFormat::WithRelativeOffset(gt, ..)
            | TypedFormat::Map(gt, ..)
            | TypedFormat::Where(gt, ..)
            | TypedFormat::Compute(gt, ..)
            | TypedFormat::Let(gt, ..)
            | TypedFormat::LetView(gt, ..)
            | TypedFormat::WithView(gt, ..)
            | TypedFormat::Match(gt, ..)
            | TypedFormat::Dynamic(gt, ..)
            | TypedFormat::LiftedOption(gt, ..)
            | TypedFormat::Apply(gt, ..) => Some(Cow::Borrowed(gt)),
            #[cfg(feature = "format_enforce")]
            TypedFormat::Enforce(gt, ..) => Some(Cow::Borrowed(gt)),
            TypedFormat::SkipTo(gt, ..) => Some(Cow::Borrowed(gt)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypedDynFormat<TypeRep> {
    Huffman(Box<TypedExpr<TypeRep>>, Option<Box<TypedExpr<TypeRep>>>),
}

impl<TypeRep> std::hash::Hash for TypedDynFormat<TypeRep> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        core::mem::discriminant(self).hash(state);
        match self {
            TypedDynFormat::Huffman(code_lengths, opt_code_values) => {
                code_lengths.hash(state);
                opt_code_values.hash(state);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypedFixedReadKind<TypeRep> {
    Base(BaseKind<Endian>),
    /// `TypeRep` is the resolved Rust type of the referenced format -- the same `GenType` its
    /// own top-level `TypedFormat` node carries (see `Elaborator::elaborate_kind`) -- and
    /// `FormatRef` identifies which defined format it came from.
    FixedFormat(TypeRep, FormatRef),
}

impl<TypeRep> std::hash::Hash for TypedFixedReadKind<TypeRep> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        core::mem::discriminant(self).hash(state);
        match self {
            TypedFixedReadKind::Base(base) => base.hash(state),
            TypedFixedReadKind::FixedFormat(_gt, format_ref) => format_ref.hash(state),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypedViewFormat<TypeRep> {
    CaptureBytes(Box<TypedExpr<TypeRep>>),
    ReadArray(Box<TypedExpr<TypeRep>>, TypedFixedReadKind<TypeRep>),
    ReifyView,
}

impl<TypeRep> std::hash::Hash for TypedViewFormat<TypeRep> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        core::mem::discriminant(self).hash(state);
        match self {
            TypedViewFormat::CaptureBytes(len) => {
                len.hash(state);
            }
            TypedViewFormat::ReadArray(len, kind) => {
                len.hash(state);
                kind.hash(state);
            }
            TypedViewFormat::ReifyView => (),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypedViewExpr<TypeRep> {
    Var(Label),
    Offset(Box<TypedViewExpr<TypeRep>>, Box<TypedExpr<TypeRep>>),
}

impl<TypeRep> std::hash::Hash for TypedViewExpr<TypeRep> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        core::mem::discriminant(self).hash(state);
        match self {
            TypedViewExpr::Var(l) => l.hash(state),
            TypedViewExpr::Offset(base, offs) => {
                base.hash(state);
                offs.hash(state);
            }
        }
    }
}

mod private {
    pub trait Sealed {}

    impl Sealed for crate::Label {}
    impl Sealed for u32 {}
}

pub trait Ident:
    Clone
    + std::fmt::Debug
    + PartialEq
    + Eq
    + PartialOrd
    + Ord
    + std::hash::Hash
    + 'static
    + private::Sealed
{
}

impl Ident for Label {}
impl Ident for u32 {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypedExpr<TypeRep, VarId = Label>
where
    VarId: Ident,
{
    Var(TypeRep, VarId),
    Bool(bool),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    Numeric(TypeRep, Box<TypedNumExpr<TypeRep>>),
    Tuple(TypeRep, Vec<TypedExpr<TypeRep, VarId>>),
    TupleProj(TypeRep, Box<TypedExpr<TypeRep, VarId>>, usize),
    Record(TypeRep, Vec<(Label, TypedExpr<TypeRep, VarId>)>),
    RecordProj(TypeRep, Box<TypedExpr<TypeRep, VarId>>, Label),
    Variant(TypeRep, Label, Box<TypedExpr<TypeRep, VarId>>),
    Seq(TypeRep, Vec<TypedExpr<TypeRep, VarId>>),
    Match(
        TypeRep,
        Box<TypedExpr<TypeRep, VarId>>,
        Vec<(TypedPattern<TypeRep>, TypedExpr<TypeRep, VarId>)>,
    ),
    Lambda((TypeRep, TypeRep), Label, Box<TypedExpr<TypeRep, VarId>>),
    IntRel(
        TypeRep,
        IntRel,
        Box<TypedExpr<TypeRep, VarId>>,
        Box<TypedExpr<TypeRep, VarId>>,
    ),
    Arith(
        TypeRep,
        Arith,
        Box<TypedExpr<TypeRep, VarId>>,
        Box<TypedExpr<TypeRep, VarId>>,
    ),

    AsU8(Box<TypedExpr<TypeRep, VarId>>),
    AsU16(Box<TypedExpr<TypeRep, VarId>>),
    AsU32(Box<TypedExpr<TypeRep, VarId>>),
    AsU64(Box<TypedExpr<TypeRep, VarId>>),
    AsChar(Box<TypedExpr<TypeRep, VarId>>),

    U16Be(Box<TypedExpr<TypeRep, VarId>>),
    U16Le(Box<TypedExpr<TypeRep, VarId>>),
    U32Be(Box<TypedExpr<TypeRep, VarId>>),
    U32Le(Box<TypedExpr<TypeRep, VarId>>),
    U64Be(Box<TypedExpr<TypeRep, VarId>>),
    U64Le(Box<TypedExpr<TypeRep, VarId>>),

    /// Carries its own type, which the `TypeChecker` resolves from context (any unsigned width, `U32` by default).
    SeqLength(TypeRep, Box<TypedExpr<TypeRep, VarId>>),
    SeqIx(
        TypeRep,
        Box<TypedExpr<TypeRep, VarId>>,
        Box<TypedExpr<TypeRep, VarId>>,
    ),
    SubSeq(
        TypeRep,
        Box<TypedExpr<TypeRep, VarId>>,
        Box<TypedExpr<TypeRep, VarId>>,
        Box<TypedExpr<TypeRep, VarId>>,
    ),
    SubSeqInflate(
        TypeRep,
        Box<TypedExpr<TypeRep, VarId>>,
        Box<TypedExpr<TypeRep, VarId>>,
        Box<TypedExpr<TypeRep, VarId>>,
    ),
    FlatMap(
        TypeRep,
        Box<TypedExpr<TypeRep, VarId>>,
        Box<TypedExpr<TypeRep, VarId>>,
    ),
    FlatMapAccum(
        TypeRep,
        Box<TypedExpr<TypeRep, VarId>>,
        Box<TypedExpr<TypeRep, VarId>>,
        TypeHint,
        Box<TypedExpr<TypeRep, VarId>>,
    ),
    LeftFold(
        TypeRep,
        Box<TypedExpr<TypeRep, VarId>>,
        Box<TypedExpr<TypeRep, VarId>>,
        TypeHint,
        Box<TypedExpr<TypeRep, VarId>>,
    ),
    FindByKey(
        TypeRep,
        KeySearch,
        Box<TypedExpr<TypeRep, VarId>>,
        Box<TypedExpr<TypeRep, VarId>>,
        Box<TypedExpr<TypeRep, VarId>>,
    ),
    FlatMapList(
        TypeRep,
        Box<TypedExpr<TypeRep, VarId>>,
        TypeHint,
        Box<TypedExpr<TypeRep, VarId>>,
    ),
    Dup(
        TypeRep,
        Box<TypedExpr<TypeRep, VarId>>,
        Box<TypedExpr<TypeRep, VarId>>,
    ),
    EnumFromTo(
        TypeRep,
        Box<TypedExpr<TypeRep, VarId>>,
        Box<TypedExpr<TypeRep, VarId>>,
    ),
    LiftOption(TypeRep, Option<Box<TypedExpr<TypeRep, VarId>>>),
    Unary(TypeRep, UnaryOp, Box<TypedExpr<TypeRep, VarId>>),
    Destructure(
        TypeRep,
        Box<TypedExpr<TypeRep, VarId>>,
        TypedPattern<TypeRep>,
        Box<TypedExpr<TypeRep, VarId>>,
    ),
    Append(
        TypeRep,
        Box<TypedExpr<TypeRep, VarId>>,
        Box<TypedExpr<TypeRep, VarId>>,
    ),
}

impl<TypeRep> std::hash::Hash for TypedExpr<TypeRep> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        core::mem::discriminant(self).hash(state);
        match self {
            TypedExpr::Var(_, lbl) => lbl.hash(state),
            TypedExpr::Bool(b) => b.hash(state),
            TypedExpr::U8(n) => n.hash(state),
            TypedExpr::U16(n) => n.hash(state),
            TypedExpr::U32(n) => n.hash(state),
            TypedExpr::U64(n) => n.hash(state),
            TypedExpr::Numeric(_, n) => {
                n.hash(state);
            }
            TypedExpr::Tuple(_, ts) => ts.hash(state),
            TypedExpr::TupleProj(_, tup, ix) => {
                tup.hash(state);
                ix.hash(state);
            }
            TypedExpr::Record(_, fs) => fs.hash(state),
            TypedExpr::RecordProj(_, rec, fld) => {
                rec.hash(state);
                fld.hash(state);
            }
            TypedExpr::Variant(_, lbl, inner) => {
                lbl.hash(state);
                inner.hash(state);
            }
            TypedExpr::Seq(_, sq) => sq.hash(state),
            TypedExpr::Match(_, head, cases) => {
                head.hash(state);
                cases.hash(state);
            }
            TypedExpr::Destructure(_, head, pat, expr) => {
                head.hash(state);
                pat.hash(state);
                expr.hash(state);
            }
            TypedExpr::Lambda(_, var, body) => {
                var.hash(state);
                body.hash(state);
            }
            TypedExpr::IntRel(_, rel, lhs, rhs) => {
                rel.hash(state);
                lhs.hash(state);
                rhs.hash(state);
            }
            TypedExpr::Arith(_, ath, lhs, rhs) => {
                ath.hash(state);
                lhs.hash(state);
                rhs.hash(state);
            }
            TypedExpr::Unary(_, op, inner) => {
                op.hash(state);
                inner.hash(state);
            }
            TypedExpr::AsU8(inner)
            | TypedExpr::AsU16(inner)
            | TypedExpr::AsU32(inner)
            | TypedExpr::AsU64(inner)
            | TypedExpr::AsChar(inner)
            | TypedExpr::U16Be(inner)
            | TypedExpr::U16Le(inner)
            | TypedExpr::U32Be(inner)
            | TypedExpr::U32Le(inner)
            | TypedExpr::U64Be(inner)
            | TypedExpr::U64Le(inner)
            | TypedExpr::SeqLength(_, inner) => inner.hash(state),
            TypedExpr::SeqIx(_, sq, ix) => {
                sq.hash(state);
                ix.hash(state);
            }
            TypedExpr::SubSeq(_, sq, start, len) | TypedExpr::SubSeqInflate(_, sq, start, len) => {
                sq.hash(state);
                start.hash(state);
                len.hash(state);
            }
            TypedExpr::FlatMap(_, f, sq) => {
                f.hash(state);
                sq.hash(state);
            }
            TypedExpr::FlatMapAccum(_, f, acc, _vt, seq) => {
                f.hash(state);
                acc.hash(state);
                seq.hash(state);
            }
            TypedExpr::LeftFold(_, f, acc, _vt, seq) => {
                f.hash(state);
                acc.hash(state);
                seq.hash(state);
            }
            TypedExpr::FindByKey(_, mode, f, key, seq) => {
                mode.hash(state);
                f.hash(state);
                key.hash(state);
                seq.hash(state);
            }
            TypedExpr::FlatMapList(_, f, _vt, seq) => {
                f.hash(state);
                seq.hash(state);
            }
            TypedExpr::Dup(_, n, x) => {
                n.hash(state);
                x.hash(state);
            }
            TypedExpr::EnumFromTo(_, from, to) => {
                from.hash(state);
                to.hash(state);
            }
            TypedExpr::LiftOption(_, opt) => opt.hash(state),
            TypedExpr::Append(_, lhs, rhs) => {
                lhs.hash(state);
                rhs.hash(state);
            }
        }
    }
}

impl<TypeRep: Clone> TypedExpr<TypeRep> {
    /// Performs the same computation as [`Expr::bounds`](crate::Expr::bounds) over a borrowed [`TypedExpr`] with arbitrary type-rep value.
    ///
    /// Avoids deep cloning and descends purely by reference, but the logic has to be duplicated and kept up-to-date with
    /// the implementation of [`Expr::bounds`](crate::Expr::bounds) itself.
    ///
    /// # Notes
    ///
    /// Care should be taken to ensure that the implementation does not diverge from what [`Expr::bounds`](crate::Expr::bounds) would return
    /// over the analogous `Expr` tree (e.g. cloning, mapping via `Expr::from`, and calling `.bounds()` on the resulting value).
    pub(crate) fn bounds(&self) -> Bounds {
        match self {
            TypedExpr::U8(n) => Bounds::exact(usize::from(*n)),
            TypedExpr::U16(n) => Bounds::exact(usize::from(*n)),
            TypedExpr::U32(n) => Bounds::exact(*n as usize),
            TypedExpr::U64(n) => Bounds::exact(*n as usize),

            TypedExpr::AsU8(x) => x
                .bounds()
                .clamp(0, u8::MAX as usize)
                .unwrap_or(Bounds::any()),
            TypedExpr::AsU16(x) => x
                .bounds()
                .clamp(0, u16::MAX as usize)
                .unwrap_or(Bounds::any()),
            TypedExpr::AsU32(x) => x
                .bounds()
                .clamp(0, u32::MAX as usize)
                .unwrap_or(Bounds::any()),
            TypedExpr::AsU64(x) => x
                .bounds()
                .clamp(0, u64::MAX as usize)
                .unwrap_or(Bounds::any()),

            TypedExpr::Arith(_t, arith, a, b) => {
                let lhs = a.bounds();
                let rhs = b.bounds();
                Bounds::arith(*arith, lhs, rhs)
            }
            TypedExpr::Unary(_, op, a) => match op {
                UnaryOp::BoolNot => Bounds::any(),
                UnaryOp::IntPred => a.bounds() - Bounds::exact(1),
                UnaryOp::IntSucc => a.bounds() + Bounds::exact(1),
            },
            TypedExpr::Numeric(_, n) => {
                let n = crate::numeric::core::Expr::from((**n).clone());
                let tmp = n.eval_strict(VOID);
                if let Ok(sv) = tmp
                    && sv.is_valid()
                    && let Some(n) = sv.value.as_usize()
                {
                    Bounds::exact(n)
                } else {
                    // NOTE - no distinction is made between num-exprs carrying variables, ones with temporary underflow/overflow, final values outside of their nominal type range, values exceeding usize::MAX, and bad arithemtic (e.g. division by zero)
                    Bounds::any()
                }
            }

            _ => Bounds::any(),
        }
    }
}

impl TypedExpr<GenType> {
    /// Returns the `GenType` associated with `self`.
    ///
    /// Returns `None` if and only if `self` is `TypedExpr::Lambda`.
    pub(crate) fn get_type(&self) -> Option<Cow<'_, GenType>> {
        match self {
            TypedExpr::Lambda(..) => None,

            TypedExpr::Bool(_) => Some(Cow::Owned(GenType::from(PrimType::Bool))),
            TypedExpr::AsU8(_) | TypedExpr::U8(_) => Some(Cow::Owned(GenType::from(PrimType::U8))),
            TypedExpr::U16Le(_) | TypedExpr::U16Be(_) | TypedExpr::AsU16(_) | TypedExpr::U16(_) => {
                Some(Cow::Owned(GenType::from(PrimType::U16)))
            }
            TypedExpr::U32Be(_) | TypedExpr::U32Le(_) | TypedExpr::AsU32(_) | TypedExpr::U32(_) => {
                Some(Cow::Owned(GenType::from(PrimType::U32)))
            }
            TypedExpr::U64Be(_) | TypedExpr::U64Le(_) | TypedExpr::AsU64(_) | TypedExpr::U64(_) => {
                Some(Cow::Owned(GenType::from(PrimType::U64)))
            }
            TypedExpr::AsChar(_) => Some(Cow::Owned(GenType::from(PrimType::Char))),

            TypedExpr::Numeric(gt, ..)
            | TypedExpr::Var(gt, ..)
            | TypedExpr::Tuple(gt, ..)
            | TypedExpr::TupleProj(gt, ..)
            | TypedExpr::Record(gt, ..)
            | TypedExpr::RecordProj(gt, ..)
            | TypedExpr::Variant(gt, ..)
            | TypedExpr::Seq(gt, ..)
            | TypedExpr::SeqLength(gt, ..)
            | TypedExpr::SeqIx(gt, ..)
            | TypedExpr::Match(gt, ..)
            | TypedExpr::Destructure(gt, ..)
            | TypedExpr::IntRel(gt, ..)
            | TypedExpr::Arith(gt, ..)
            | TypedExpr::Unary(gt, ..)
            | TypedExpr::SubSeq(gt, ..)
            | TypedExpr::SubSeqInflate(gt, ..)
            | TypedExpr::Append(gt, ..)
            | TypedExpr::FlatMap(gt, ..)
            | TypedExpr::FlatMapAccum(gt, ..)
            | TypedExpr::LeftFold(gt, ..)
            | TypedExpr::FindByKey(gt, ..)
            | TypedExpr::FlatMapList(gt, ..)
            | TypedExpr::LiftOption(gt, ..)
            | TypedExpr::Dup(gt, ..)
            | TypedExpr::EnumFromTo(gt, ..) => Some(Cow::Borrowed(gt)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypedPattern<TypeRep> {
    Binding(TypeRep, Label),
    Wildcard(TypeRep),
    Bool(bool),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    Int(TypeRep, Bounds),
    ZConst(TypeRep, BigInt),
    ZRange(TypeRep, NumBounds),
    Char(char),
    Tuple(TypeRep, Vec<TypedPattern<TypeRep>>),
    Variant(TypeRep, Label, Box<TypedPattern<TypeRep>>),
    Seq(TypeRep, Vec<TypedPattern<TypeRep>>),
    Option(TypeRep, Option<Box<TypedPattern<TypeRep>>>),
}

impl TypedPattern<GenType> {
    pub(crate) fn get_type(&self) -> Cow<'_, GenType> {
        match self {
            TypedPattern::U8(..) => Cow::Owned(GenType::from(PrimType::U8)),
            TypedPattern::U16(..) => Cow::Owned(GenType::from(PrimType::U16)),
            TypedPattern::U32(..) => Cow::Owned(GenType::from(PrimType::U32)),
            TypedPattern::U64(..) => Cow::Owned(GenType::from(PrimType::U64)),
            TypedPattern::Char(..) => Cow::Owned(GenType::from(PrimType::Char)),
            TypedPattern::Bool(..) => Cow::Owned(GenType::from(PrimType::Bool)),

            TypedPattern::Wildcard(gt)
            | TypedPattern::Binding(gt, ..)
            | TypedPattern::Tuple(gt, ..)
            | TypedPattern::Option(gt, ..)
            | TypedPattern::Int(gt, ..)
            | TypedPattern::ZConst(gt, ..)
            | TypedPattern::ZRange(gt, ..)
            | TypedPattern::Variant(gt, ..)
            | TypedPattern::Seq(gt, ..) => Cow::Borrowed(gt),
        }
    }
}

impl<TypeRep> std::hash::Hash for TypedPattern<TypeRep> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        core::mem::discriminant(self).hash(state);
        match self {
            TypedPattern::Binding(_, lbl) => lbl.hash(state),
            TypedPattern::Wildcard(_) => {}
            TypedPattern::Bool(b) => b.hash(state),
            TypedPattern::U8(n) => n.hash(state),
            TypedPattern::U16(n) => n.hash(state),
            TypedPattern::U32(n) => n.hash(state),
            TypedPattern::U64(n) => n.hash(state),
            TypedPattern::Int(_, bounds) => bounds.hash(state),
            TypedPattern::ZConst(_, z) => z.hash(state),
            TypedPattern::ZRange(_, range) => range.hash(state),
            TypedPattern::Char(c) => c.hash(state),
            TypedPattern::Tuple(_, tup) => tup.hash(state),
            TypedPattern::Variant(_, lbl, inner) => {
                lbl.hash(state);
                inner.hash(state);
            }
            TypedPattern::Seq(_, elts) => elts.hash(state),
            TypedPattern::Option(_, opt) => opt.hash(state),
        }
    }
}

mod __impls {
    use super::{GenType, TypedDynFormat, TypedExpr, TypedFormat, TypedPattern, TypedViewFormat};
    use crate::FixedReadKind;
    use crate::codegen::typed_format::TypedFixedReadKind;
    use crate::numeric::elaborator::IntType as ExtIntType;
    use crate::util::rebox;
    use crate::{
        DynFormat, Expr, Format, Pattern, ViewExpr, ViewFormat,
        codegen::{
            IxLabel,
            rust_ast::{AtomType, CompType, PrimType, RustType, RustTypeDecl},
            typed_format::TypedViewExpr,
        },
    };

    impl From<RustType> for GenType {
        fn from(value: RustType) -> Self {
            GenType::Inline(value)
        }
    }

    impl From<(IxLabel, RustTypeDecl)> for GenType {
        fn from(value: (IxLabel, RustTypeDecl)) -> Self {
            let ix = value.0.to_usize();
            let lbl = value.0.into();
            GenType::Def((ix, lbl), value.1)
        }
    }

    impl From<PrimType> for GenType {
        fn from(value: PrimType) -> Self {
            GenType::Inline(RustType::from(value))
        }
    }

    impl From<ExtIntType> for GenType {
        fn from(value: ExtIntType) -> Self {
            GenType::Inline(RustType::from(value))
        }
    }

    impl From<CompType> for GenType {
        fn from(value: CompType) -> Self {
            GenType::Inline(RustType::from(value))
        }
    }

    impl From<AtomType> for GenType {
        fn from(value: AtomType) -> Self {
            GenType::Inline(RustType::from(value))
        }
    }

    fn revec<T, U: From<T>>(v: Vec<T>) -> Vec<U> {
        v.into_iter().map(U::from).collect()
    }

    fn revec_pair<A, X: From<A>, B, Y: From<B>>(v: Vec<(A, B)>) -> Vec<(X, Y)> {
        v.into_iter()
            .map(|(a, b)| (X::from(a), Y::from(b)))
            .collect()
    }

    impl<TypeRep> From<TypedExpr<TypeRep>> for Expr {
        fn from(value: TypedExpr<TypeRep>) -> Self {
            match value {
                TypedExpr::Var(_, lbl) => Expr::Var(lbl),
                TypedExpr::Bool(b) => Expr::Bool(b),
                TypedExpr::U8(n) => Expr::U8(n),
                TypedExpr::U16(n) => Expr::U16(n),
                TypedExpr::U32(n) => Expr::U32(n),
                TypedExpr::U64(n) => Expr::U64(n),
                TypedExpr::Tuple(_, t_elts) => Expr::Tuple(revec(t_elts)),
                TypedExpr::TupleProj(_, tup, ix) => Expr::TupleProj(rebox(tup), ix),
                TypedExpr::Record(_, t_flds) => Expr::Record(revec_pair(t_flds)),
                TypedExpr::RecordProj(_, rec, fld) => Expr::RecordProj(rebox(rec), fld),
                TypedExpr::Variant(_, name, inner) => Expr::Variant(name, rebox(inner)),
                TypedExpr::Seq(_, t_elems) => Expr::Seq(revec(t_elems)),
                TypedExpr::Match(_, head, branches) => {
                    Expr::Match(rebox(head), revec_pair(branches))
                }
                TypedExpr::Destructure(_, head, pattern, expr) => {
                    Expr::Destructure(rebox(head), pattern.into(), rebox(expr))
                }
                TypedExpr::Numeric(_, n) => Expr::Numeric(rebox(n)),
                TypedExpr::Lambda(_, name, inner) => Expr::Lambda(name, rebox(inner)),
                TypedExpr::IntRel(_, rel, x, y) => Expr::IntRel(rel, rebox(x), rebox(y)),
                TypedExpr::Arith(_, op, x, y) => Expr::Arith(op, rebox(x), rebox(y)),
                TypedExpr::Unary(_, op, x) => Expr::Unary(op, rebox(x)),
                TypedExpr::AsU8(x) => Expr::AsU8(rebox(x)),
                TypedExpr::AsU16(x) => Expr::AsU16(rebox(x)),
                TypedExpr::AsU32(x) => Expr::AsU32(rebox(x)),
                TypedExpr::AsU64(x) => Expr::AsU64(rebox(x)),
                TypedExpr::AsChar(x) => Expr::AsChar(rebox(x)),
                TypedExpr::U16Be(x) => Expr::U16Be(rebox(x)),
                TypedExpr::U16Le(x) => Expr::U16Le(rebox(x)),
                TypedExpr::U32Be(x) => Expr::U32Be(rebox(x)),
                TypedExpr::U32Le(x) => Expr::U32Le(rebox(x)),
                TypedExpr::U64Be(x) => Expr::U64Be(rebox(x)),
                TypedExpr::U64Le(x) => Expr::U64Le(rebox(x)),
                TypedExpr::SeqLength(_, x) => Expr::SeqLength(rebox(x)),
                TypedExpr::SeqIx(_, seq, index) => Expr::SeqIx(rebox(seq), rebox(index)),
                TypedExpr::SubSeq(_, seq, start, len) => {
                    Expr::SubSeq(rebox(seq), rebox(start), rebox(len))
                }
                TypedExpr::SubSeqInflate(_, seq, start, len) => {
                    Expr::SubSeqInflate(rebox(seq), rebox(start), rebox(len))
                }
                TypedExpr::FlatMap(_, lambda, seq) => Expr::FlatMap(rebox(lambda), rebox(seq)),
                TypedExpr::FlatMapAccum(_, lambda, acc, vt, seq) => {
                    Expr::FlatMapAccum(rebox(lambda), rebox(acc), vt, rebox(seq))
                }
                TypedExpr::LeftFold(_, lambda, acc, vt, seq) => {
                    Expr::LeftFold(rebox(lambda), rebox(acc), vt, rebox(seq))
                }
                TypedExpr::FindByKey(_, mode, lambda, key, seq) => {
                    Expr::FindByKey(mode, rebox(lambda), rebox(key), rebox(seq))
                }
                TypedExpr::FlatMapList(_, lambda, vt, seq) => {
                    Expr::FlatMapList(rebox(lambda), vt, rebox(seq))
                }
                TypedExpr::Dup(_, count, x) => Expr::Dup(rebox(count), rebox(x)),
                TypedExpr::Append(_, lhs, rhs) => Expr::Append(rebox(lhs), rebox(rhs)),
                TypedExpr::EnumFromTo(_, start, stop) => {
                    Expr::EnumFromTo(rebox(start), rebox(stop))
                }
                TypedExpr::LiftOption(_, None) => Expr::LiftOption(None),
                TypedExpr::LiftOption(_, Some(x)) => Expr::LiftOption(Some(rebox(x))),
            }
        }
    }

    impl<TypeRep> From<TypedFormat<TypeRep>> for Format {
        fn from(value: TypedFormat<TypeRep>) -> Self {
            match value {
                TypedFormat::FormatCall(_gt, level, t_args, t_views, _) => {
                    let args = t_args
                        .into_iter()
                        .map(|(_lbl, arg)| Expr::from(arg))
                        .collect();
                    let views = t_views
                        .into_iter()
                        .map(|(_lbl, view)| ViewExpr::from(view))
                        .collect();
                    Format::ItemVar(level, args, views)
                }
                TypedFormat::DecodeBytes(_, expr, inner) => {
                    Format::DecodeBytes(rebox(expr), rebox(inner))
                }
                TypedFormat::ParseFromView(_, view, inner) => {
                    Format::ParseFromView(ViewExpr::from(view), rebox(inner))
                }
                TypedFormat::SkipRemainder => Format::SkipRemainder,
                TypedFormat::Pos(_) => Format::Pos,
                TypedFormat::Fail(msg) => Format::FailWith(msg.clone()),
                TypedFormat::EndOfInput => Format::EndOfInput,
                TypedFormat::Align(n) => Format::Align(n),
                TypedFormat::Byte(b) => Format::Byte(b),
                TypedFormat::Variant(_, lbl, inner) => Format::Variant(lbl, rebox(inner)),
                TypedFormat::LetFormat(_, f0, name, f) => {
                    Format::LetFormat(rebox(f0), name, rebox(f))
                }
                TypedFormat::MonadSeq(_, f0, f) => Format::MonadSeq(rebox(f0), rebox(f)),
                TypedFormat::Hint(_, hint, f) => Format::Hint(hint.clone(), rebox(f)),
                TypedFormat::Union(_, branches) => {
                    Format::Union(branches.into_iter().map(Format::from).collect())
                }
                TypedFormat::UnionNondet(_, branches) => {
                    Format::UnionNondet(branches.into_iter().map(Format::from).collect())
                }
                TypedFormat::Tuple(_, elts) => Format::Tuple(revec(elts)),
                TypedFormat::Sequence(_, elts) => Format::Sequence(revec(elts)),
                TypedFormat::Repeat(_, inner) => Format::Repeat(rebox(inner)),
                TypedFormat::Repeat1(_, inner) => Format::Repeat1(rebox(inner)),
                TypedFormat::RepeatCount(_, count, inner) => {
                    Format::RepeatCount(rebox(count), rebox(inner))
                }
                TypedFormat::RepeatBetween(_, range, inner) => {
                    Format::RepeatBetween(range, rebox(inner))
                }
                TypedFormat::RepeatUntilLast(_, lambda, inner) => {
                    Format::RepeatUntilLast(rebox(lambda), rebox(inner))
                }
                TypedFormat::RepeatUntilSeq(_, lambda, inner) => {
                    Format::RepeatUntilSeq(rebox(lambda), rebox(inner))
                }
                TypedFormat::AccumUntil(_, cond, update, init, vt, inner) => {
                    Format::AccumUntil(rebox(cond), rebox(update), rebox(init), vt, rebox(inner))
                }
                TypedFormat::Maybe(_, is_present, inner) => {
                    Format::Maybe(rebox(is_present), rebox(inner))
                }
                TypedFormat::ForEach(_, expr, lbl, inner) => {
                    Format::ForEach(rebox(expr), lbl, rebox(inner))
                }
                TypedFormat::Peek(_, inner) => Format::Peek(rebox(inner)),
                TypedFormat::PeekNot(_, inner) => Format::PeekNot(rebox(inner)),
                TypedFormat::Slice(_, sz, inner) => Format::Slice(rebox(sz), rebox(inner)),
                TypedFormat::Bits(_, inner) => Format::Bits(rebox(inner)),
                TypedFormat::WithRelativeOffset(_, base_addr, ofs, inner) => {
                    Format::WithRelativeOffset(rebox(base_addr), rebox(ofs), rebox(inner))
                }
                TypedFormat::Map(_, inner, lambda) => Format::Map(rebox(inner), rebox(lambda)),
                TypedFormat::Where(_, inner, cond) => Format::Where(rebox(inner), cond.forget()),
                TypedFormat::Compute(_, expr) => Format::Compute(rebox(expr)),
                TypedFormat::Let(_, name, val, inner) => {
                    Format::Let(name, rebox(val), rebox(inner))
                }
                TypedFormat::LetView(_, name, inner) => Format::LetView(name, rebox(inner)),
                TypedFormat::WithView(_, view, vf) => {
                    Format::WithView(ViewExpr::from(view), ViewFormat::from(vf))
                }
                TypedFormat::Match(_, head, t_branches) => {
                    let branches = t_branches
                        .into_iter()
                        .map(|(p, f)| (Pattern::from(p), Format::from(f)))
                        .collect();
                    Format::Match(rebox(head), branches)
                }
                TypedFormat::Dynamic(_, name, dynf, inner) => {
                    Format::Dynamic(name, DynFormat::from(dynf), rebox(inner))
                }
                TypedFormat::Apply(_, name, _) => Format::Apply(name),
                TypedFormat::LiftedOption(_, inner) => Format::LiftedOption(inner.map(rebox)),
                TypedFormat::Phantom(_, inner) => Format::Phantom(rebox(inner)),
                #[cfg(feature = "format_enforce")]
                TypedFormat::Enforce(_, inner) => Format::Enforce(rebox(inner)),
                TypedFormat::Permit(_, inner, dft) => Format::Permit(rebox(inner), rebox(dft)),
                TypedFormat::SkipTo(_, inner) => Format::SkipTo(rebox(inner)),
            }
        }
    }

    impl<TypeRep> From<TypedDynFormat<TypeRep>> for DynFormat {
        fn from(value: TypedDynFormat<TypeRep>) -> Self {
            match value {
                TypedDynFormat::Huffman(code_values, opt_code_lengths) => {
                    DynFormat::Huffman(rebox(code_values), opt_code_lengths.map(rebox))
                }
            }
        }
    }

    impl<TypeRep> From<TypedViewFormat<TypeRep>> for ViewFormat {
        fn from(value: TypedViewFormat<TypeRep>) -> Self {
            match value {
                TypedViewFormat::CaptureBytes(len) => ViewFormat::CaptureBytes(rebox(len)),
                TypedViewFormat::ReadArray(len, kind) => {
                    ViewFormat::ReadArray(rebox(len), kind.into())
                }
                TypedViewFormat::ReifyView => ViewFormat::ReifyView,
            }
        }
    }

    impl<TypeRep> From<TypedFixedReadKind<TypeRep>> for FixedReadKind {
        fn from(value: TypedFixedReadKind<TypeRep>) -> Self {
            match value {
                TypedFixedReadKind::Base(base_kind) => FixedReadKind::Base(base_kind),
                TypedFixedReadKind::FixedFormat(_gt, format_ref) => {
                    FixedReadKind::FixedFormat(format_ref)
                }
            }
        }
    }

    impl<TypeRep> From<TypedPattern<TypeRep>> for Pattern {
        fn from(value: TypedPattern<TypeRep>) -> Self {
            match value {
                TypedPattern::Binding(_, name) => Pattern::Binding(name),
                TypedPattern::Wildcard(_) => Pattern::Wildcard,
                TypedPattern::Bool(b) => Pattern::Bool(b),
                TypedPattern::U8(n) => Pattern::U8(n),
                TypedPattern::U16(n) => Pattern::U16(n),
                TypedPattern::U32(n) => Pattern::U32(n),
                TypedPattern::U64(n) => Pattern::U64(n),
                TypedPattern::Int(_, bounds) => Pattern::Int(bounds),
                TypedPattern::ZConst(_, z) => Pattern::ZConst(z),
                TypedPattern::ZRange(_, bounds) => Pattern::ZRange(bounds),
                TypedPattern::Char(c) => Pattern::Char(c),
                TypedPattern::Tuple(_, elts) => Pattern::Tuple(revec(elts)),
                TypedPattern::Variant(_, name, inner) => Pattern::Variant(name, rebox(inner)),
                TypedPattern::Seq(_, elts) => Pattern::Seq(revec(elts)),
                TypedPattern::Option(_, Some(inner)) => Pattern::Option(Some(rebox(inner))),
                TypedPattern::Option(_, None) => Pattern::Option(None),
            }
        }
    }

    impl<TypeRep> From<TypedViewExpr<TypeRep>> for ViewExpr {
        fn from(value: TypedViewExpr<TypeRep>) -> Self {
            match value {
                TypedViewExpr::Var(ident) => ViewExpr::Var(ident),
                TypedViewExpr::Offset(base, offs) => ViewExpr::Offset(rebox(base), rebox(offs)),
            }
        }
    }
}
