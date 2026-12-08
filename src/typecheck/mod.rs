use std::{
    cell::{Cell, OnceCell},
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    rc::Rc,
};

use crate::valuetype::{BaseNumType, SeqBorrowHint, augmented::AugValueType};
use crate::{
    Arith, BaseType, DynFormat, Expr, Format, FormatModule, Label, Pattern, UnaryOp, ValueType,
    ViewExpr, ViewFormat,
};
use crate::{FixedReadKind, try_with};
use crate::{
    base_set::PrimIntSet,
    numeric::{
        MachineRep, NumRep,
        core::{BitWidth, Bounds as ZBounds, Expr as NExpr},
        elaborator::{IntType, PrimInt},
    },
};
use crate::{fixed::analyze_fixed_shape, util::ErrTrace as _};

pub mod base_set;
use base_set::{BaseSet, IntSet, UintSet};

pub(crate) mod error;
use error::{
    CrossLayerNumericError, InferenceError, Polarity, TCError, TCErrorKind, UnificationError,
};

pub(crate) mod inference;

mod construct;
mod expand;
pub(crate) use expand::*;
mod invariants;
mod rules;
mod unify;
mod utype;
pub use utype::*;

/// Helper function for constructing a tuple of the form `(min(a, b), max(a, b))`.
///
/// Used primarily for case-analysis in aliasing logic.
#[inline(always)]
fn min_max<T: PartialOrd>(a: T, b: T) -> (T, T) {
    if a < b { (a, b) } else { (b, a) }
}

pub(crate) mod scope;
use scope::{Ctxt, UMultiScope, UScope, USingleScope, ViewMultiScope};

/// Mutably updated state-engine for performing complete type-inference on a top-level `Format`.
#[derive(Debug)]
pub struct TypeChecker {
    // TODO - implement segmented store to keep dep-format solving from interfering with proper sequencing
    /// Stores, at each index `ix`, the incrementally refined constraints on the types that are valid assignments to meta-variable `?ix`
    constraints: Vec<Constraints>,
    /// Stores, at each index `ix`, the set of unique meta-variables that are aliased to meta-variable `?ix` (excluding `?ix` itself)
    aliases: Vec<Alias>,
    /// Associations between VMId in meta-variable constraints and the incrementally refined VarMap for the union-type it corresponds to
    varmaps: VarMapMap,
    /// Association between ItemVar/FormatRef levels in the FormatModule and the UVar they are mapped to
    level_vars: HashMap<usize, UVar>,
    /// Memoized void-judgements (see [`TypeChecker::is_empty_var`]), indexed by canonical `UVar`.
    ///
    /// Initialized on the first void-query, which (like every other `expand_*`/`reify*` call) is only made after
    /// inference over the full module has completed. No upkeep is performed by the `infer_*`/`unify_*` methods,
    /// so any mutation of the meta-context after the first query would leave this table stale.
    void_table: OnceCell<Vec<Cell<VoidState>>>,
    /// Whether the occurs-check requires every recursive cycle to pass through a nominal type
    /// (see [`TypeChecker::occurs`]). `true` except in [`TypeChecker::solve_batch_types`]: the
    /// interpreter represents an anonymous recursive value without difficulty, so only codegen
    /// needs the stricter rule.
    nominal_cycles_only: bool,
    /// Type annotations of the form [`ValueType::Rec(level)`](ValueType::Rec) whose `level` had
    /// no variable yet (in `level_vars`) when the annotation was unified, as `(var, level)`.
    ///
    /// The `Expr`-level inference that meets most annotations has no access to the module, so
    /// these are resolved by [`Self::resolve_pending_recs`], from the entry points that do.
    pending_recs: Vec<(UVar, usize)>,
    /// Operands of numeric casts whose representation was not yet known when the cast was
    /// inferred, with the cast's output representation, as `(operand, rep)`.
    ///
    /// A cast says nothing about its operand's representation, but an operand that nothing else
    /// determines (such as an `Auto` constant) needs one, and takes the cast's. That can only be
    /// decided once inference is otherwise done, by [`Self::apply_cast_defaults`]: pinning the
    /// operand when the cast is inferred would also pin a variable whose type is merely not yet
    /// known (such as a lambda parameter), and conflict with the type it has.
    pending_cast_defaults: Vec<(UVar, NumRep)>,
    // /// Scaffolding for compartmentalized external type inference in the arithmetic extension grammar
    // sub_extension: EmbeddedResolver,
}

/// Context for converting a recursive batch's solved types into registration's `ValueType`s (see
/// [`TypeChecker::solve_batch_types`]).
struct LegacyCtxt<'a> {
    module: &'a FormatModule,
    /// Levels of the batch being registered
    batch: std::ops::Range<usize>,
    /// The level(s) each canonical level-variable was allocated for
    level_of: HashMap<UVar, Vec<usize>>,
}

/// Perform a standalone type-inference on a format within a format-module, returning
/// the inferred value-type, if one could be inferred.
///
/// Will return `Ok(None)` if there were no typechecking errors, but a concrete ValueType
/// could not be inferred.
///
/// Will return `Err(_)` if any type-error is encountered.
///
/// Otherwise returns `Ok(Some(vt))` where `vt` is the inferred value-type of `f`
pub fn typecheck(module: &FormatModule, f: &Format) -> TCResult<Option<ValueType>> {
    let mut tc = TypeChecker::new();
    let scope = UScope::new();
    let ctxt = Ctxt::new(module, &scope);
    let _ut = tc.infer_utype_format(f, ctxt)?;
    tc.resolve_pending_recs(module)?;
    tc.apply_cast_defaults()?;
    // FIXME - there should be a lot more that goes on under the covers here, especially since we want to detect errors
    let ret = Ok(tc.reify(_ut).map(|aug_t| aug_t.into()));
    tc.check_uvar_sanity();
    ret
}

pub type TCResult<T> = Result<T, TCError>;

#[cfg(test)]
mod tests;
