use crate::format::FailMsg;
use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::BTreeSet,
    hash::{Hash, Hasher},
    rc::Rc,
};

use trace::get_and_increment_seed;

use crate::{
    Arith, BaseType, CommonOp, DynFormat, Expr, FixedReadKind, Format, FormatModule, FormatRef,
    IntRel, IntoLabel, KeySearch, Label, MatchTree, Pattern, RepeatRange, StyleHint, UnaryOp,
    ViewExpr, ViewFormat,
    bounds::Bounds,
    byte_set::ByteSet,
    codegen::typed_format::TypedFixedReadKind,
    decoder::extract_pair,
    numeric::elaborator::{TypedBinOp, TypedCast, TypedUnaryOp},
    parser::error::TraceHash,
    typecheck::{TypeChecker, UType, UVar, WHNFSolution},
    validation::{Severity, TypedCondition},
    valuetype::{BaseNumType, SeqBorrowHint, ValueType},
};
use intmap::IntMap;

use crate::numeric::{
    core::Expr as NumExpr,
    elaborator::{IntType as NumIntType, TypedExpr as TypedNumExpr},
};

pub(crate) mod catalog;

mod ixlabel;
use ixlabel::IxLabel;

pub(crate) mod model;
use model::traits::TraitObject;
mod name;
use name::{Derivation, NameAtom, PathLabel};
mod path_names;
use path_names::NameGen;

pub(crate) mod rust_ast;
pub use rust_ast::ToFragment;
use rust_ast::{
    analysis::{
        CopyEligible,
        heap_optimize::{HeapOptimize, HeapStrategy},
    },
    rebind::Rebindable,
    resolve::Resolvable,
    *,
};

mod tests;

mod trace;

mod typed_decoder;
pub(crate) use typed_decoder::{GTCompiler, GTDecoder, TypedDecoder};

pub(crate) mod typed_format;
use typed_format::{
    GenType, LevelCell, TypedDynFormat, TypedExpr, TypedFormat, TypedPattern, TypedViewExpr,
    TypedViewFormat,
};

mod util;
use util::{BTree, MapLike, StableMap};

pub(crate) type Typed<T> = (T, GenType);

/// Produces a probabilistically unique TraceHash based on the value of a thread-local counter-state
/// (and post-increments the counter).
///
/// In order to produce output values that are more lexically distinct than the initially small
/// seed-values, performs a hashing operation over the raw seed.
fn get_trace(_salt: &impl std::hash::Hash) -> TraceHash {
    let mut hasher = std::hash::DefaultHasher::new();
    let seed = get_and_increment_seed();

    // Because the seed will always be unique, salting is unnecessary in the current model
    // In a context where we want the seed to remain small, we might re-use it with different
    // locally-distinct salt values

    // _salt.hash(&mut hasher);
    seed.hash(&mut hasher);

    hasher.finish()
}

pub struct CodeGen {
    name_gen: NameGen,
    defined_types: Vec<RustTypeDecl>,
    metavariables: StableMap<UVar, RustTypeDecl, util::BTree>,
    /// Vars whose `RustTypeDecl` is currently being constructed (`Expansion::Record`/`Union`
    /// handling in `lift_uvar`), so a self-reference reached during that construction (which can
    /// only ever arise from a `Format::Phantom` - the one context in which `Format::ItemVar` may
    /// validly name a level whose own elaboration is still in progress) resolves here instead of
    /// recursing into `lift_uvar` for the same var without bound.
    ///
    /// The reservation itself is populated lazily, on the *first* self-reference actually
    /// encountered (`None` until then) rather than eagerly for every var: `NameGen::get_name`'s
    /// ordinary, decl-content-keyed path deduplicates any two *non*-recursive vars that happen to
    /// produce structurally identical decls into a single Rust type, and eagerly reserving a
    /// fresh index for every var (most of which are never self-referenced) would bypass that
    /// dedup and allocate a same-shaped type twice. A genuinely self-referential decl can never
    /// collide with anything else this way, since its own content embeds its own reserved index -
    /// so it's safe to skip dedup specifically (and only) for the vars that escalate here.
    in_progress: StableMap<UVar, Option<(Label, usize, PathLabel)>, util::FxHash>,
    /// Vars for which an entry in `in_progress` was actually read by a self-reference while their
    /// decl was under construction, mapped to whether that var needs a lifetime parameter at all
    /// (per [`Self::var_needs_lifetime`], computed once on first self-reference and reused for any
    /// further ones). Tracked so the finished decl can be forced to carry the same lifetime
    /// verdict its self-referencing placeholder already promised to callers, rather than trusting
    /// a field/variant-only computation that cannot see that promise. A bare cycle through
    /// `Format::Phantom` never independently justifies a lifetime - forcing `Some` unconditionally
    /// produces a struct whose lifetime parameter is otherwise unused (rustc E0392) whenever
    /// nothing else in the type borrows anything - hence the need to predict this correctly rather
    /// than guess.
    recursion_lt_needed: StableMap<UVar, bool, util::FxHash>,
    /// Maps the `defined_types` index of a generated struct to the `FormatRef` it was elaborated
    /// from, for the subset of generated structs that were reached via a
    /// `FixedReadKind::FixedFormat`-kinded `ReadArray`. Populated in `Elaborator::elaborate_kind`.
    /// Consulted by `generate_code` to decide which types need a `ReadUnchecked` impl generated,
    /// and to recover (via `record_fmt::analyze_fixed_shape`) the per-field primitive-read
    /// sequence that `RustType`/`SourceContext` cannot reconstruct on their own (in particular,
    /// per-field endianness).
    fixed_format_defs: IntMap<usize, FormatRef>,
    /// `true` while resolving a type reachable only through `Format::Phantom`'s content (i.e.
    /// transitively inside `Expansion::PhantomData`'s own recursive descent, not just its
    /// immediate child - an in-between `Option`/`Tuple`/etc. layer still counts). Suppresses
    /// `RecBox`-insertion at an `in_progress`-ancestor reference (see `lift_whnf_solution`):
    /// `std::marker::PhantomData<T>` never actually stores a `T` no matter how deeply `T` is
    /// nested, so a self-reference reached anywhere under it needs no `Box` to close the cycle,
    /// unlike the same reference reached through a genuinely-decoded structural position. Without
    /// this, Phase 3's `RecBox`-insertion (correctly needed for a *real* recursive reference)
    /// would also incorrectly fire for `Format::Phantom`'s own, pre-existing self-reference case
    /// (`doodle-formats/src/format/opentype/colr.rs`'s `paint`), changing its generated output.
    in_phantom_context: bool,
    /// The subset of `in_progress` vars that were already in-progress when the current
    /// `Expansion::Seq` element type began resolving. A reference back to one of these from inside
    /// the element type is already heap-indirected by the enclosing `Vec<..>` (or borrowed slice),
    /// so it needs no `RecBox` to close the cycle - and adding one would only yield a redundant
    /// `Vec<Box<T>>`. Vars that become in-progress *inside* the element type are not included,
    /// as a self-reference closing a cycle entirely within one element still needs a `Box`.
    seq_indirected: std::collections::HashSet<UVar>,
}

impl CodeGen {
    pub fn new() -> Self {
        let name_gen = NameGen::new();
        let defined_types = Vec::new();
        let metavariables = StableMap::<_, _, util::BTree>::new();
        let fixed_format_defs = IntMap::new();
        CodeGen {
            name_gen,
            defined_types,
            metavariables,
            in_progress: StableMap::<_, _, util::FxHash>::default(),
            recursion_lt_needed: StableMap::<_, _, util::FxHash>::default(),
            fixed_format_defs,
            in_phantom_context: false,
            seq_indirected: std::collections::HashSet::new(),
        }
    }

    /// Read-only, side-effect-free walk of `tc`'s solved type-graph to determine whether
    /// resolving `var` would require a lifetime parameter, without performing any of the
    /// (mutating) codegen work `lift_uvar` would do for the same purpose.
    ///
    /// A var reached while already being visited (a self- or mutually-recursive reference, the
    /// only way such a cycle can arise given `Format::Phantom`'s role as the sole gateway for
    /// self-reference) contributes nothing on its own - only genuinely borrowed leaf data
    /// (`ReadArray`, a borrowed buffer slice, `ViewObj`) or a transitive dependency on one does.
    fn var_needs_lifetime(
        tc: &TypeChecker,
        var: UVar,
        visiting: &mut std::collections::HashSet<UVar>,
    ) -> bool {
        use super::typecheck::Expansion;
        let var = tc.get_canonical_uvar(var);
        if !visiting.insert(var) {
            return false;
        }
        let ret = match tc.expand_var(var) {
            Expansion::Empty | Expansion::Base(_) | Expansion::Int(_) => false,
            Expansion::Record(fields) => fields
                .iter()
                .any(|(_, sol)| Self::solution_needs_lifetime(tc, *sol, visiting)),
            Expansion::Union(vars) => vars
                .iter()
                .any(|(_, sol)| Self::solution_needs_lifetime(tc, *sol, visiting)),
            Expansion::Seq(sol, hint) => {
                matches!(hint, SeqBorrowHint::ReadArray | SeqBorrowHint::BufferView)
                    || Self::solution_needs_lifetime(tc, sol, visiting)
            }
            Expansion::Option(sol) | Expansion::PhantomData(sol) => {
                Self::solution_needs_lifetime(tc, sol, visiting)
            }
            Expansion::Tuple(vs) => vs
                .iter()
                .any(|sol| Self::solution_needs_lifetime(tc, *sol, visiting)),
            Expansion::ViewObj => true,
        };
        visiting.remove(&var);
        ret
    }

    fn solution_needs_lifetime(
        tc: &TypeChecker,
        sol: WHNFSolution,
        visiting: &mut std::collections::HashSet<UVar>,
    ) -> bool {
        match sol {
            WHNFSolution::Base(_) | WHNFSolution::Int(_) => false,
            WHNFSolution::Var(v) => Self::var_needs_lifetime(tc, v, visiting),
        }
    }

    /// Updates `fixed_format_defs` to record that the generated struct at index `ix` (in `defined_types`)
    /// originated from the format referenced by `format_ref`, for later lookup when generating a `ReadUnchecked` impl.
    ///
    /// May be called more than once for the same `(ix, format_ref)` pair (elaboration of a given
    /// `FixedReadKind::FixedFormat` is memoized by level, but a level may be referenced from more
    /// than one `ReadArray` site) -- such repeated calls are idempotent.
    fn register_fixed_format_target(&mut self, ix: usize, format_ref: FormatRef) {
        self.fixed_format_defs.insert(ix, format_ref);
    }

    fn lift_base<T>(bt: BaseType) -> T
    where
        T: From<PrimType>,
    {
        match bt {
            BaseType::Bool => PrimType::Bool.into(),
            BaseType::U8 => PrimType::U8.into(),
            BaseType::U16 => PrimType::U16.into(),
            BaseType::U32 => PrimType::U32.into(),
            BaseType::U64 => PrimType::U64.into(),
            BaseType::Char => PrimType::Char.into(),
        }
    }

    fn lift_int<T>(int_t: NumIntType) -> T
    where
        T: From<AtomType>,
    {
        AtomType::from(int_t).into()
    }

    /// Whether a reference to the (canonical) var `canonical` closes a recursive cycle that must be
    /// broken by `RecBox`: it must be an in-progress ancestor, reached through neither
    /// `Format::Phantom` (see `in_phantom_context`) nor an intervening sequence (see
    /// `seq_indirected`).
    fn needs_rec_box(&self, canonical: UVar) -> bool {
        !self.in_phantom_context
            && self.in_progress.contains_key(&canonical)
            && !self.seq_indirected.contains(&canonical)
    }

    /// Takes a [`WHNFSolution`] from a solved TypeChecker and lifts it to the corresponding `RustType`.
    fn lift_whnf_solution(&mut self, tc: &TypeChecker, sol: WHNFSolution, lt: &RustLt) -> RustType {
        match sol {
            WHNFSolution::Base(bt) => Self::lift_base(bt),
            WHNFSolution::Int(it) => Self::lift_int(it),
            WHNFSolution::Var(var) => {
                let canonical = tc.get_canonical_uvar(var);
                let needs_rec_box = self.needs_rec_box(canonical);
                let rt = self.lift_uvar(tc, var, lt).to_rust_type();
                if needs_rec_box {
                    RustType::from(CompType::RecBox(Box::new(rt)))
                } else {
                    rt
                }
            }
        }
    }

    /// Resolves a metavariable type in a solved TypeChecker into a `GenType`, potentially creating new ad-hoc names
    /// for any records or unions encountered, and registering any new ad-hoc type definitions
    /// in `self`.
    fn lift_uvar(&mut self, tc: &TypeChecker, var: UVar, lt: &RustLt) -> GenType {
        use super::typecheck::Expansion;
        let var = tc.get_canonical_uvar(var);
        match tc.expand_var(var) {
            Expansion::Empty => RustType::UNIT.into(),
            Expansion::Base(bt) => Self::lift_base(bt),
            Expansion::Int(it) => Self::lift_int(it.into()),
            Expansion::Record(fields) => {
                if let Some(decl) = self.metavariables.get(&var) {
                    let (type_name, (ix, is_new)) = self.name_gen.get_name(decl);
                    if cfg!(debug_assertions) && is_new {
                        log::error!(
                            "expansion of {var} -> Record(..) found previously-stored type-declaration, but name-generation generated a new name for it:\nfields: {fields:#?}\ndecl: {decl:?}\nType({ix}), is_new=true: {type_name:?}"
                        );
                    }
                    return GenType::Def((ix, type_name), decl.clone());
                }
                // A self-reference reached while resolving `var`'s own fields below (always via
                // a `Format::Phantom`, the only place this can validly occur) resolves here
                // instead of recursing back into this branch. Its decl content is never actually
                // read - `to_rust_type()` (the only consumer reachable through `PhantomData`'s
                // handling) only needs `(ix, name, lt)` - but its `lt` must match whatever this
                // call ends up settling on, which is why that's forced below whenever this fires.
                if let Some(reservation) = self.in_progress.get(&var) {
                    let (name, ix, _) = match reservation {
                        Some(r) => r.clone(),
                        None => {
                            let r = self.name_gen.reserve_name();
                            self.in_progress.insert(var, Some(r.clone()));
                            r
                        }
                    };
                    let needs_lt = *self.recursion_lt_needed.entry(var).or_insert_with(|| {
                        Self::var_needs_lifetime(tc, var, &mut Default::default())
                    });
                    let placeholder = RustTypeDecl {
                        def: RustTypeDef::Struct(RustStruct::Record(Vec::new())),
                        lt: lt.as_named().filter(|_| needs_lt).cloned(),
                    };
                    // Only push on the first reservation: at that point `ix == len`.
                    // Subsequent self-refs (Same(r) path) must not push again.
                    if self.defined_types.len() == ix {
                        self.defined_types.push(placeholder.clone());
                    }
                    return GenType::Def((ix, name), placeholder);
                }
                // Mark `var` in-progress (with no reservation yet - see the field's doc comment
                // for why this is deferred rather than eager) before recursing into fields.
                self.in_progress.insert(var, None);

                let mut lt_bound = None;
                let mut rt_fields = Vec::new();
                for (lab, f_sol) in fields.iter() {
                    self.name_gen
                        .ctxt
                        .push_atom(NameAtom::RecordField(lab.clone()));
                    let rt_field = self.lift_whnf_solution(tc, *f_sol, lt);
                    if let Some(lt) = rt_field.lt_param() {
                        // REVIEW - is it likely to have clashing lifetimes?
                        let _ = lt_bound.get_or_insert(lt.clone());
                    }
                    rt_fields.push((lab.clone(), rt_field));
                    self.name_gen.ctxt.escape();
                }
                let reservation = self.in_progress.remove(&var).unwrap();
                // If a self-reference consulted `recursion_lt_needed` above, honor the same
                // verdict here, so the placeholder's promised `lt` (already baked into whatever
                // field embedded it) matches what this decl actually ends up declaring.
                if let Some(true) = self.recursion_lt_needed.remove(&var) {
                    lt_bound = lt.as_named().cloned();
                }
                let rt_def = RustTypeDef::Struct(RustStruct::Record(rt_fields));
                let rt_decl = RustTypeDecl {
                    def: rt_def,
                    lt: lt_bound,
                };
                let (type_name, ix) = match reservation {
                    // A self-reference occurred: its placeholder already committed to this
                    // (ix, name), and dedup against other decls is moot (see field doc comment).
                    Some((name, ix, path)) => {
                        self.name_gen
                            .commit_reservation(ix, name.clone(), path, rt_decl.clone());
                        self.defined_types[ix] = rt_decl.clone();
                        (name, ix)
                    }
                    // Ordinary, non-recursive case: preserve the original content-based dedup.
                    None => {
                        let (name, (ix, is_new)) = self.name_gen.get_name(&rt_decl);
                        if is_new {
                            self.defined_types.push(rt_decl.clone());
                        }
                        (name, ix)
                    }
                };
                self.metavariables.insert(var, rt_decl.clone());
                GenType::Def((ix, type_name), rt_decl)
            }
            Expansion::Union(vars) => {
                if let Some(decl) = self.metavariables.get(&var) {
                    let (type_name, (ix, is_new)) = self.name_gen.get_name(decl);
                    assert!(!is_new);
                    return GenType::Def((ix, type_name), decl.clone());
                }
                // See the symmetric comment in the `Expansion::Record` branch above: a
                // self-reference reached while resolving `var`'s own variants below resolves
                // here instead of recursing back into this branch.
                if let Some(reservation) = self.in_progress.get(&var) {
                    let (name, ix, _) = match reservation {
                        Some(r) => r.clone(),
                        None => {
                            let r = self.name_gen.reserve_name();
                            self.in_progress.insert(var, Some(r.clone()));
                            r
                        }
                    };
                    let needs_lt = *self.recursion_lt_needed.entry(var).or_insert_with(|| {
                        Self::var_needs_lifetime(tc, var, &mut Default::default())
                    });
                    let placeholder = RustTypeDecl {
                        def: RustTypeDef::Enum(Vec::new()),
                        lt: lt.as_named().filter(|_| needs_lt).cloned(),
                    };
                    // Only push on the first reservation: at that point `ix == len`.
                    // Subsequent self-refs (Same(r) path) must not push again.
                    if self.defined_types.len() == ix {
                        self.defined_types.push(placeholder.clone());
                    }
                    return GenType::Def((ix, name), placeholder);
                }

                // Mark `var` in-progress (no reservation yet) before recursing into variants -
                // see the symmetric comment in the `Expansion::Record` branch above.
                self.in_progress.insert(var, None);

                let mut rt_vars = Vec::new();
                let mut lt_bound = None;
                for (name, branch_sol) in vars.iter() {
                    self.name_gen
                        .ctxt
                        .push_atom(NameAtom::Variant(name.clone()));
                    let name = name.clone();
                    let variant = match branch_sol {
                        WHNFSolution::Base(bt) => {
                            RustVariant::Tuple(name, vec![Self::lift_base(*bt)])
                        }
                        WHNFSolution::Int(it) => {
                            RustVariant::Tuple(name, vec![Self::lift_int(*it)])
                        }
                        WHNFSolution::Var(branch_v) => {
                            let def = tc.expand_var(*branch_v);
                            match def {
                                Expansion::Empty => RustVariant::Unit(name),
                                Expansion::Tuple(args) => match &args[..] {
                                    [] => RustVariant::Unit(name),
                                    [sol_arg] => RustVariant::Tuple(
                                        name,
                                        vec![self.lift_whnf_solution(tc, *sol_arg, lt)],
                                    ),
                                    _ => {
                                        let mut v_args = Vec::new();
                                        self.name_gen.ctxt.push_atom(NameAtom::Positional(0));
                                        for sol_arg in args {
                                            v_args.push(self.lift_whnf_solution(tc, sol_arg, lt));
                                            self.name_gen.ctxt.increment_index();
                                        }
                                        self.name_gen.ctxt.escape();
                                        RustVariant::Tuple(name, v_args)
                                    }
                                },
                                _ => {
                                    let canonical = tc.get_canonical_uvar(*branch_v);
                                    let needs_rec_box = self.needs_rec_box(canonical);
                                    let inner = {
                                        let raw = self.lift_uvar(tc, *branch_v, lt).to_rust_type();
                                        if needs_rec_box {
                                            RustType::from(CompType::RecBox(Box::new(raw)))
                                        } else {
                                            raw
                                        }
                                    };
                                    RustVariant::Tuple(name, vec![inner])
                                }
                            }
                        }
                    };
                    if let Some(lt) = variant.lt_param() {
                        let _ = lt_bound.get_or_insert(lt.clone());
                    }
                    rt_vars.push(variant);
                    self.name_gen.ctxt.escape();
                }
                let reservation = self.in_progress.remove(&var).unwrap();
                if let Some(true) = self.recursion_lt_needed.remove(&var) {
                    lt_bound = lt.as_named().cloned();
                }
                let rt_def = RustTypeDef::Enum(rt_vars);
                let rt_decl = RustTypeDecl {
                    def: rt_def,
                    lt: lt_bound,
                };
                let (tname, ix) = match reservation {
                    // A self-reference occurred: its placeholder already committed to this
                    // (ix, name), and dedup against other decls is moot (see field doc comment
                    // on `in_progress`, above the `Expansion::Record` branch's identical logic).
                    Some((name, ix, path)) => {
                        self.name_gen
                            .commit_reservation(ix, name.clone(), path, rt_decl.clone());
                        self.defined_types[ix] = rt_decl.clone();
                        (name, ix)
                    }
                    // Ordinary, non-recursive case: preserve the original content-based dedup.
                    None => {
                        let (name, (ix, is_new)) = self.name_gen.get_name(&rt_decl);
                        if is_new {
                            self.defined_types.push(rt_decl.clone());
                        }
                        (name, ix)
                    }
                };
                self.metavariables.insert(var, rt_decl.clone());
                GenType::Def((ix, tname), rt_decl)
            }
            Expansion::Seq(sol, hint) => {
                // `Vec<..>` is always heap-indirected (as is every other sequence representation
                // below, being a borrow), so a reference to an *ancestor* var reached via `sol`
                // needs no `RecBox` - every var already in-progress at this point is recorded in
                // `seq_indirected` for the duration of `sol`'s resolution, which suppresses the
                // `RecBox` that `lift_whnf_solution` (the reference site) would otherwise insert.
                // The only thing this guards against is `var` (this Seq's own identity) being
                // reached again from within its own element type - a `Vec<..>` that would need to
                // recursively contain itself with no Tuple/Record/Union boundary in between. That
                // shape has no legitimate construction path from any current `Format` combinator,
                // so rather than silently mishandling it (or looping forever), it's reported
                // loudly - matching this codebase's existing convention for other structurally
                // out-of-scope shapes (e.g. `CompType::Result`'s "unexpected result in structural
                // type" elsewhere in this module).
                if self.in_progress.contains_key(&var) {
                    unreachable!(
                        "Expansion::Seq({var:?}) is directly self-referential (a Vec<..> whose \
                         element type is itself, with no Tuple/Record/Union boundary in between) \
                         - not yet supported by codegen"
                    );
                }
                let newly_indirected: Vec<UVar> = self
                    .in_progress
                    .keys()
                    .copied()
                    .filter(|v| !self.seq_indirected.contains(v))
                    .collect();
                self.seq_indirected.extend(newly_indirected.iter().copied());
                self.in_progress.insert(var, None);
                let inner = self.lift_whnf_solution(tc, sol, lt);
                self.in_progress.remove(&var);
                for v in newly_indirected.iter() {
                    self.seq_indirected.remove(v);
                }
                match hint {
                    SeqBorrowHint::ReadArray => {
                        if let Some(p) = inner.try_as_prim()
                            && let Ok(mt) = MarkerType::try_from(p)
                        {
                            RustType::ReadArray(lt.clone(), FixedSizeType::Marker(mt)).into()
                        } else if let RustType::Atom(AtomType::TypeRef(
                            local_type @ LocalType::LocalDef(..),
                        )) = &inner
                        {
                            RustType::ReadArray(
                                lt.clone(),
                                FixedSizeType::Adhoc(local_type.clone()),
                            )
                            .into()
                        } else {
                            unreachable!(
                                "unsound ReadArray over non-prim, non-adhoc type {inner:?}"
                            )
                        }
                    }
                    SeqBorrowHint::Constructed => CompType::Vec(Box::new(inner)).into(),
                    SeqBorrowHint::Empty => {
                        log::warn!("found empty-sequence hint during code-generation");
                        CompType::Borrow(
                            Some(RustLt::Static),
                            Mut::Immutable,
                            Box::new(CompType::RawSlice(Box::new(inner)).into()),
                        )
                        .into()
                    }
                    SeqBorrowHint::BufferView => CompType::Borrow(
                        Some(lt.clone()),
                        Mut::Immutable,
                        Box::new(CompType::RawSlice(Box::new(inner)).into()),
                    )
                    .into(),
                }
            }
            Expansion::Option(sol) => {
                // Same reasoning as `Expansion::Seq` just above: `Option<..>` needs `Box` around
                // a reference to an *ancestor* (already handled at the `lift_whnf_solution`
                // reference site via Step 2), but guards here against `var` itself being reached
                // again with no intervening Tuple/Record/Union boundary - not constructible from
                // any current `Format` combinator, so reported loudly rather than looped forever.
                if self.in_progress.contains_key(&var) {
                    unreachable!(
                        "Expansion::Option({var:?}) is directly self-referential (an Option<..> \
                         whose payload type is itself, with no Tuple/Record/Union boundary in \
                         between) - not yet supported by codegen"
                    );
                }
                self.in_progress.insert(var, None);
                let inner = self.lift_whnf_solution(tc, sol, lt);
                self.in_progress.remove(&var);
                GenType::Inline(CompType::Option(Box::new(inner)).into())
            }
            Expansion::PhantomData(sol) => {
                // Suppress `RecBox`-insertion (see `in_phantom_context`'s doc comment) for the
                // whole subtree resolved below, not just `sol` itself directly - an in-between
                // `Option`/`Tuple`/etc. layer between here and the actual self-reference (as in
                // the real `opentype/colr.rs` `paint` case, which nests an `Option` here) must
                // still see the suppression.
                let outer_in_phantom_context =
                    std::mem::replace(&mut self.in_phantom_context, true);
                let inner = self.lift_whnf_solution(tc, sol, lt);
                self.in_phantom_context = outer_in_phantom_context;
                GenType::Inline(CompType::PhantomData(Box::new(inner)).into())
            }
            Expansion::Tuple(vs) => {
                // Same reasoning as `Expansion::Seq`/`Expansion::Option` above: a reference to an
                // *ancestor* reached via one of `vs` is already handled at the `lift_whnf_solution`
                // reference site (Step 2). This only guards against `var` itself (this Tuple's own
                // identity) being reached again with no intervening Record/Union boundary - a
                // genuinely self-referential anonymous tuple, which has no name to close the cycle
                // through and so cannot simply be `Box`-wrapped like a Record/Union field can.
                // Neither of Phase 3's target recursive shapes (peano, ping/pong) ever hits this -
                // both close their cycle through a `Union`. Rather than build promotion-to-a-real-
                // struct support for a shape with no concrete requirements yet, this is rejected
                // loudly here, matching `Expansion::Seq`/`Expansion::Option`'s own treatment just
                // above - if a real format ever needs this, its actual requirements (nominal name?
                // field layout? doodle-rec parity?) can be worked out against that concrete case
                // instead of speculatively now.
                if self.in_progress.contains_key(&var) {
                    unreachable!(
                        "Expansion::Tuple({var:?}) is directly self-referential (an anonymous \
                         tuple whose own element type is itself, with no Record/Union boundary in \
                         between) - not yet supported by codegen"
                    );
                }
                self.in_progress.insert(var, None);
                let rt = match &vs[..] {
                    [] => RustType::AnonTuple(Vec::new()),
                    // REVIEW - should one-tuples be preserved?
                    [v] => RustType::AnonTuple(vec![self.lift_whnf_solution(tc, *v, lt)]),
                    _ => {
                        let mut buf = Vec::with_capacity(vs.len());
                        self.name_gen.ctxt.push_atom(NameAtom::Positional(0));
                        for v in vs.iter() {
                            buf.push(self.lift_whnf_solution(tc, *v, lt));
                            self.name_gen.ctxt.increment_index();
                        }
                        self.name_gen.ctxt.escape();
                        RustType::AnonTuple(buf)
                    }
                };
                self.in_progress.remove(&var);
                rt.into()
            }
            Expansion::ViewObj => GenType::Inline(model::view_obj_type(lt.clone())),
        }
    }

    /// If `ty` is `RecBox`-wrapped (see `lift_uvar`'s own `RecBox`-insertion on the type side),
    /// wraps the constructed value of `cl` in `Box::new(..)` to match - the value-construction
    /// counterpart of that type-side decision, needed wherever a decoded sub-value is placed into
    /// a position whose declared type may have been promoted to `RecBox` by a self/mutually-
    /// recursive reference.
    fn box_wrap_if_needed(cl: CaseLogic<GTExpr>, ty: &RustType) -> CaseLogic<GTExpr> {
        if matches!(ty, RustType::Atom(AtomType::Comp(CompType::RecBox(_)))) {
            CaseLogic::Derived(DerivedLogic::WrapBox(Box::new(cl)))
        } else {
            cl
        }
    }

    fn translate(&self, decoder: &GTDecoder) -> CaseLogic<GTExpr> {
        match decoder {
            TypedDecoder::Call(_gt, ix, (args, views)) => {
                CaseLogic::Simple(SimpleLogic::Invoke(*ix, args.clone(), views.clone()))
            }
            TypedDecoder::Fail(msg) => CaseLogic::Simple(SimpleLogic::Fail(msg.clone())),
            TypedDecoder::EndOfInput => CaseLogic::Simple(SimpleLogic::ExpectEnd),
            TypedDecoder::Align(n) => CaseLogic::Simple(SimpleLogic::SkipToNextMultiple(n.get())),
            TypedDecoder::Pos(nt) => CaseLogic::Simple(SimpleLogic::YieldCurrentOffsetAs(*nt)),
            TypedDecoder::SkipRemainder => CaseLogic::Simple(SimpleLogic::SkipRemainder),
            TypedDecoder::Phantom => CaseLogic::Simple(SimpleLogic::PhantomData),
            TypedDecoder::Byte(bs) => CaseLogic::Simple(SimpleLogic::ByteIn(*bs)),
            TypedDecoder::Variant(gt, name, inner) => {
                let (type_name, def) = {
                    let Some((ix, lab, _)) = gt.try_as_adhoc() else {
                        panic!("unexpected type_hint for Decoder::Variant: {gt:?}")
                    };
                    (lab.clone(), &self.defined_types[ix])
                };
                let constr = Constructor::Compound(type_name.clone(), name.clone());
                match &def.def {
                    RustTypeDef::Enum(vars) => {
                        let matching = vars
                            .iter()
                            .find(|var| var.get_label().as_ref() == name.as_ref());
                        // REVIEW - should we enforce exact matches (i.e. `inner` must conform to the exact specification of the defined type)?
                        match matching {
                            Some(RustVariant::Unit(_)) => {
                                CaseLogic::Derived(DerivedLogic::UnitVariantOf(
                                    constr,
                                    Box::new(self.translate(inner.get_dec())),
                                ))
                            }
                            Some(RustVariant::Tuple(con_name, types)) => {
                                if types.is_empty() {
                                    unreachable!(
                                        "unexpected Tuple-Variant with 0 positional arguments"
                                    );
                                }
                                match inner.get_dec() {
                                    TypedDecoder::Tuple(_, decs) => {
                                        if decs.len() != types.len() {
                                            // NOTE - this branch is reserved for special-cases where a tuple-decoder and the variant-definition have different arities; panics are expected but certain exceptions are allowed
                                            log::warn!(
                                                "mismatched arity between decoder {name} (== {}) and variant {type_name}::{con_name} (== {})",
                                                decs.len(),
                                                types.len()
                                            );
                                            // NOTE - if the variant definition expects only 1 argument but the decoder has `N > 1`, we accept it if the variant's argument is a tuple-type with arity `N`
                                            if types.len() == 1 {
                                                match &types[0] {
                                                    RustType::AnonTuple(vs) => {
                                                        // this checks that the inner tuple actually has the proper arity; if it doesn't, we shouldn't dodge the panic
                                                        assert_eq!(decs.len(), vs.len());
                                                        let cl_mono_tuple =
                                                            self.translate(inner.get_dec());
                                                        CaseLogic::Derived(DerivedLogic::VariantOf(
                                                            constr,
                                                            Box::new(cl_mono_tuple),
                                                        ))
                                                    }
                                                    other => panic!(
                                                        "unable to translate Decoder::Tuple with hint ({other:?}) implied by {type_name}::{name}"
                                                    ),
                                                }
                                            } else {
                                                unreachable!(
                                                    "mismatched arity between decoder (== {}) and variant {type_name}::{name} (== {})",
                                                    decs.len(),
                                                    types.len()
                                                );
                                            }
                                        } else {
                                            let mut cl_args = Vec::new();
                                            for (dec, ty) in decs.iter().zip(types.iter()) {
                                                let cl_arg = self.translate(dec.get_dec());
                                                cl_args.push(Self::box_wrap_if_needed(cl_arg, ty));
                                            }
                                            CaseLogic::Sequential(SequentialLogic::AccumTuple {
                                                constructor: Some(constr),
                                                elements: cl_args,
                                            })
                                        }
                                    }
                                    _ => {
                                        if types.len() == 1 {
                                            let cl_mono = self.translate(inner.get_dec());
                                            let cl_mono =
                                                Self::box_wrap_if_needed(cl_mono, &types[0]);
                                            CaseLogic::Derived(DerivedLogic::VariantOf(
                                                constr,
                                                Box::new(cl_mono),
                                            ))
                                        } else {
                                            panic!(
                                                "Variant {type_name}::{name}({types:#?}) mismatches non-tuple Decoder {inner:?}"
                                            );
                                        }
                                    }
                                }
                            }
                            None => unreachable!(
                                "VariantOf called for nonexistent variant `{name}` of enum-type `{type_name}`"
                            ),
                        }
                    }
                    RustTypeDef::Struct(_) => {
                        unreachable!("Decoder::Variant incoherent against type defined as struct")
                    }
                }
            }
            TypedDecoder::Parallel(_, alts) => CaseLogic::Parallel(ParallelLogic::Alts(
                alts.iter()
                    .map(|alt| self.translate(alt.get_dec()))
                    .collect(),
            )),
            TypedDecoder::Branch(_, tree, flat) => CaseLogic::Other(OtherLogic::Descend(
                tree.clone(),
                flat.iter()
                    .map(|alt| self.translate(alt.get_dec()))
                    .collect(),
            )),
            TypedDecoder::Tuple(gt, elts) => match gt {
                GenType::Inline(RustType::AnonTuple(tys)) => {
                    CaseLogic::Sequential(SequentialLogic::AccumTuple {
                        constructor: None,
                        elements: elts
                            .iter()
                            .zip(tys.iter())
                            .map(|(elt, ty)| {
                                Self::box_wrap_if_needed(self.translate(elt.get_dec()), ty)
                            })
                            .collect(),
                    })
                }
                GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::Unit)))
                    if elts.is_empty() =>
                {
                    CaseLogic::Simple(SimpleLogic::Eval(RustExpr::UNIT))
                }
                other => unreachable!(
                    "TypedDecoder::Tuple expected to have type RustType::AnonTuple(..) (or UNIT if empty), found {other:?}"
                ),
            },
            TypedDecoder::Sequence(gt, elts) => match gt {
                GenType::Inline(RustType::Atom(AtomType::Comp(CompType::Vec(_t)))) => {
                    let as_array = _t.prefer_array(elts.len());
                    let elements = elts
                        .iter()
                        .map(|elt| self.translate(elt.get_dec()))
                        .collect();
                    CaseLogic::Sequential(SequentialLogic::AccumSeq { as_array, elements })
                }
                other => unreachable!(
                    "TypedDecoder::Sequence expected to have type CompType::Vec(..), found {other:?}"
                ),
            },
            TypedDecoder::Repeat0While(_gt, tree_continue, single) => {
                CaseLogic::Repeat(RepeatLogic::Repeat0ContinueOnMatch(
                    tree_continue.clone(),
                    Box::new(self.translate(single.get_dec())),
                ))
            }

            TypedDecoder::Repeat1Until(_gt, tree_break, single) => {
                CaseLogic::Repeat(RepeatLogic::Repeat1BreakOnMatch(
                    tree_break.clone(),
                    Box::new(self.translate(single.get_dec())),
                ))
            }
            TypedDecoder::ForEach(_gt, expr, lbl, single) => {
                // REVIEW[epic=zealous-clone] - do we need to ensure this is cloned?
                let cl_expr = embed_expr_owned(expr);
                CaseLogic::Repeat(RepeatLogic::ForEach(
                    Box::new(cl_expr),
                    lbl.clone(),
                    Box::new(self.translate(single.get_dec())),
                ))
            }
            TypedDecoder::DecodeBytes(_gt, expr, inner) => {
                let cl_expr = embed_expr_nat(expr);
                let cl_inner = self.translate(inner.get_dec());
                CaseLogic::Derived(DerivedLogic::DecodeBytes(
                    Box::new(cl_expr),
                    Box::new(cl_inner),
                ))
            }
            TypedDecoder::ParseFromView(_t, view, inner) => {
                let cl_view = embed_view_expr(view);
                let cl_inner = self.translate(inner.get_dec());
                CaseLogic::Derived(DerivedLogic::ParseView(
                    Box::new(cl_view),
                    Box::new(cl_inner),
                ))
            }
            TypedDecoder::RepeatCount(_gt, expr_count, single) => {
                CaseLogic::Repeat(RepeatLogic::ExactCount(
                    Box::new(embed_expr_nat(expr_count)),
                    Box::new(self.translate(single.get_dec())),
                ))
            }
            TypedDecoder::RepeatBetween(_gt, tree, range, single) => {
                CaseLogic::Repeat(RepeatLogic::BetweenCounts(
                    tree.clone(),
                    *range,
                    Box::new(self.translate(single.get_dec())),
                ))
            }
            TypedDecoder::RepeatUntilLast(_gt, pred_terminal, single) => {
                CaseLogic::Repeat(RepeatLogic::ConditionTerminal(
                    Box::new(GenLambda::from_expr(
                        *pred_terminal.clone(),
                        ClosureKind::Predicate,
                    )),
                    Box::new(self.translate(single.get_dec())),
                ))
            }
            TypedDecoder::RepeatUntilSeq(_gt, pred_complete, single) => {
                CaseLogic::Repeat(RepeatLogic::ConditionComplete(
                    Box::new(GenLambda::from_expr(
                        *pred_complete.clone(),
                        ClosureKind::Predicate,
                    )),
                    Box::new(self.translate(single.get_dec())),
                ))
            }
            TypedDecoder::AccumUntil(_gt, f, g, init, single) => {
                CaseLogic::Repeat(RepeatLogic::AccumUntil(
                    Box::new(GenLambda::from_expr(
                        *f.clone(),
                        ClosureKind::PairOwnedBorrow,
                    )),
                    Box::new(GenLambda::from_expr(*g.clone(), ClosureKind::Transform)),
                    (
                        Box::new(embed_expr_nat(init)),
                        init.get_type().unwrap().into_owned(),
                    ),
                    (
                        Box::new(self.translate(single.get_dec())),
                        single.get_dec().get_type().unwrap().into_owned(),
                    ),
                ))
            }
            TypedDecoder::Maybe(_gt, cond, inner) => CaseLogic::Derived(DerivedLogic::Maybe(
                Box::new(embed_expr_nat(cond)),
                Box::new(self.translate(inner.get_dec())),
            )),
            TypedDecoder::Map(_gt, inner, f) => {
                let cl_inner = self.translate(inner.get_dec());
                CaseLogic::Derived(DerivedLogic::MapOf(
                    Box::new(GenLambda::from_expr(*f.clone(), ClosureKind::Transform)),
                    Box::new(cl_inner),
                ))
            }
            TypedDecoder::Where(_gt, inner, cond) => {
                let cl_inner = self.translate(inner.get_dec());
                let f = *cond.expr.clone();
                CaseLogic::Derived(DerivedLogic::Where(
                    Box::new(GenLambda::from_expr(f, ClosureKind::Transform)),
                    cond.severity,
                    Box::new(cl_inner),
                ))
            }
            TypedDecoder::Compute(_t, expr) =>
            // REVIEW[epic=zealous-clone] - try to gate Clone when Move, Copy or reference is possible
            {
                CaseLogic::Simple(SimpleLogic::Eval(embed_expr_owned(expr)))
            }
            TypedDecoder::Let(_t, name, expr, inner) => {
                let cl_inner = self.translate(inner.get_dec());
                CaseLogic::Derived(DerivedLogic::Let(
                    name.clone(),
                    Box::new(embed_expr_owned(expr)),
                    Box::new(cl_inner),
                ))
            }
            TypedDecoder::LetView(_t, name, inner) => {
                let cl_inner = self.translate(inner.get_dec());
                CaseLogic::View(ViewLogic::LetView(name.clone(), Box::new(cl_inner)))
            }
            TypedDecoder::LetFormat(_t, f0, name, f) => {
                let cl_f0 = self.translate(f0.get_dec());
                let cl_f = self.translate(f.get_dec());
                CaseLogic::Other(OtherLogic::LetFormat(
                    Box::new(cl_f0),
                    name.clone(),
                    Box::new(cl_f),
                ))
            }
            TypedDecoder::MonadSeq(_t, f0, f) => {
                let cl_f0 = self.translate(f0.get_dec());
                let cl_f = self.translate(f.get_dec());
                CaseLogic::Other(OtherLogic::MonadSeq(Box::new(cl_f0), Box::new(cl_f)))
            }
            TypedDecoder::Hint(_t, hint, inner) => {
                let cl_inner = self.translate(inner.get_dec());
                CaseLogic::Other(OtherLogic::Hint(hint.clone(), Box::new(cl_inner)))
            }
            TypedDecoder::SkipTo((nt, _), inner) => {
                let cl_inner = self.translate(inner.get_dec());
                CaseLogic::Derived(DerivedLogic::CountedSkipTo(*nt, Box::new(cl_inner)))
            }
            TypedDecoder::Match(_t, scrutinee, cases) => {
                let scrutinized = embed_expr_nat(scrutinee);
                let head = match scrutinee.get_type().unwrap().as_ref() {
                    GenType::Inline(RustType::Atom(AtomType::Comp(CompType::Vec(..)))) => {
                        scrutinized.vec_as_slice()
                    }
                    _ => scrutinized,
                };
                let mut cl_cases = Vec::new();
                for (pat, dec) in cases.iter() {
                    cl_cases.push((
                        MatchCaseLHS::Pattern(embed_pattern(pat)),
                        self.translate(dec.get_dec()),
                    ));
                }
                let ck = refutability_check(
                    scrutinee
                        .get_type()
                        .expect("bad lambda in scrutinee position")
                        .as_ref(),
                    cases,
                );
                CaseLogic::Other(OtherLogic::ExprMatch(head, cl_cases, ck))
            }
            TypedDecoder::Dynamic(
                _t,
                name,
                TypedDynFormat::Huffman(lengths, opt_values),
                inner,
            ) => {
                let cl_inner = self.translate(inner.get_dec());
                CaseLogic::Derived(DerivedLogic::Dynamic(
                    DynamicLogic::Huffman(
                        name.clone(),
                        lengths.as_ref().clone(),
                        opt_values.as_deref().cloned(),
                    ),
                    Box::new(cl_inner),
                ))
            }
            TypedDecoder::Apply(_t, lab) => {
                CaseLogic::Simple(SimpleLogic::CallDynamic(lab.clone()))
            }
            TypedDecoder::Peek(_t, inner) => {
                let cl_inner = self.translate(inner.get_dec());
                CaseLogic::Engine(EngineLogic::Peek(Box::new(cl_inner)))
            }
            TypedDecoder::PeekNot(_t, inner) => {
                let cl_inner = self.translate(inner.get_dec());
                CaseLogic::Engine(EngineLogic::PeekNot(Box::new(cl_inner)))
            }
            TypedDecoder::Slice(_t, width, inner) => {
                let re_width = embed_expr_nat(width);
                let cl_inner = self.translate(inner.get_dec());
                CaseLogic::Engine(EngineLogic::Slice(re_width, Box::new(cl_inner)))
            }
            TypedDecoder::Bits(_t, inner) => {
                let cl_inner = self.translate(inner.get_dec());
                CaseLogic::Engine(EngineLogic::Bits(Box::new(cl_inner)))
            }
            TypedDecoder::WithRelativeOffset(_t, base_addr, offset, inner) => {
                let re_base_addr = embed_expr_nat(base_addr);
                let re_offset = embed_expr_nat(offset);
                let cl_inner = self.translate(inner.get_dec());
                CaseLogic::Engine(EngineLogic::OffsetPeek(
                    re_base_addr,
                    re_offset,
                    Box::new(cl_inner),
                ))
            }
            TypedDecoder::LiftedOption(_, None) => {
                // REVIEW - do we ever need to preserve the type of the None value?
                CaseLogic::Simple(SimpleLogic::ConstNone)
            }
            TypedDecoder::LiftedOption(_, Some(da)) => {
                let cl_inner = self.translate(da.get_dec());
                CaseLogic::Derived(DerivedLogic::WrapSome(Box::new(cl_inner)))
            }
            TypedDecoder::CaptureBytes(_, view, len) => CaseLogic::View(ViewLogic::CaptureBytes(
                embed_view_expr(view),
                embed_expr_nat(len),
            )),
            TypedDecoder::ReadArray(_, view, len, kind) => CaseLogic::View(ViewLogic::ReadArray(
                embed_view_expr(view),
                embed_expr_nat(len),
                kind.clone(),
            )),
            TypedDecoder::ReifyView(_, view) => {
                CaseLogic::View(ViewLogic::ReifyView(embed_view_expr(view)))
            }
            TypedDecoder::Permit(_, inner, dft) => {
                let cl_inner = self.translate(inner.get_dec());
                CaseLogic::Derived(DerivedLogic::Permit(
                    Box::new(cl_inner),
                    Box::new(embed_expr_nat(dft)),
                ))
            }
            #[cfg(feature = "format_enforce")]
            TypedDecoder::Enforce(_, inner) => {
                let cl_inner = self.translate(inner.get_dec());
                CaseLogic::Derived(DerivedLogic::Enforce(Box::new(cl_inner)))
            }
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
enum ByteCriterion {
    Any,
    MustBe(u8),         // singleton
    OtherThan(u8),      // negated singleton
    WithinSet(ByteSet), // use embed_byteset to bridge to RustExpr
}

impl ByteCriterion {
    /// Returns `true` if the ByteCriterion is satisfied by every possible byte from 0 to 255.
    pub fn is_always_true(&self) -> bool {
        matches!(self, ByteCriterion::Any)
    }

    /// Returns a RustExpr that evaluates to `true` if the argument (`arg`) satisfies the criterion
    /// represented by `self`.
    fn as_predicate(&self, arg: RustExpr) -> RustExpr {
        match self {
            ByteCriterion::Any => RustExpr::TRUE,
            ByteCriterion::MustBe(byte) => {
                RustExpr::Operation(RustOp::op_eq(arg, RustExpr::num_lit(*byte)))
            }
            ByteCriterion::OtherThan(byte) => {
                RustExpr::Operation(RustOp::op_neq(arg, RustExpr::num_lit(*byte)))
            }
            ByteCriterion::WithinSet(bs) => embed_byteset(bs).call_method_with("contains", [arg]),
        }
    }
}

fn embed_byteset(bs: &ByteSet) -> RustExpr {
    if bs.is_full() {
        RustExpr::scoped(["ByteSet"], "full").call()
    } else if bs.len() == 1 {
        let Some(elt) = bs.min_elem() else {
            unreachable!("len == 1 but no min_elem")
        };
        RustExpr::scoped(["ByteSet"], "singleton").call_with([RustExpr::num_lit(elt)])
    } else {
        let [q0, q1, q2, q3] = bs.to_bits();
        RustExpr::scoped(["ByteSet"], "from_bits").call_with([RustExpr::ArrayLit(vec![
            RustExpr::u64lit(q0),
            RustExpr::u64lit(q1),
            RustExpr::u64lit(q2),
            RustExpr::u64lit(q3),
        ])])
    }
}

/// this production should be a RustExpr whose compiled type is usize, and whose
/// runtime value is the index of the successful match relative to the input
fn invoke_matchtree(tree: &MatchTree, ctxt: ProdCtxt<'_>) -> RustExpr {
    embed_matchtree(tree, ctxt).into()
}

// follows the same rules as CaseLogic::to_ast as far as the expression type of the generated code
fn embed_matchtree(tree: &MatchTree, ctxt: ProdCtxt<'_>) -> GenBlock {
    fn expand_matchtree(tree: &MatchTree, ctxt: ProdCtxt<'_>) -> GenBlock {
        match &tree.branches[..] {
            [] => {
                if let Some(ix) = tree.accept {
                    GenBlock::simple_expr(RustExpr::num_lit(ix))
                } else {
                    let err_val = RustExpr::scoped(["ParseError"], "ExcludedBranch")
                        .call_with([RustExpr::u64lit(get_trace(&(tree, "empty-non-accepting")))]);
                    GenBlock::explicit_return(RustExpr::err(err_val))
                }
            }
            [(bs, branch)] => {
                let bc = ByteCriterion::from(bs);

                let call = ctxt.parser().call_method("read_byte").wrap_try();

                if bc.is_always_true() {
                    // this always accepts, but needs to read a byte
                    let ignore_byte = GenStmt::Embed(RustStmt::Expr(call));
                    let branch_block = expand_matchtree(branch, ctxt);
                    // REVIEW - need append-stable indexing, or dedicated method for prepend/append
                    let all_stmts =
                        Iterator::chain(std::iter::once(ignore_byte), branch_block.stmts).collect();
                    GenBlock {
                        stmts: all_stmts,
                        ..branch_block
                    }
                } else {
                    let bind = RustStmt::assign("b", call);
                    let guard = Box::new(bc.as_predicate(RustExpr::local("b")));
                    let b_true: Vec<RustStmt> = expand_matchtree(branch, ctxt).flatten();
                    let b_false = {
                        if let Some(ix) = tree.accept {
                            vec![RustStmt::Return(
                                ReturnKind::Implicit,
                                RustExpr::num_lit(ix),
                            )]
                        } else {
                            let err_val = RustExpr::scoped(["ParseError"], "ExcludedBranch")
                                .call_with([RustExpr::u64lit(get_trace(&(
                                    tree,
                                    "failed-descent-condition",
                                )))]);
                            vec![RustStmt::Return(
                                ReturnKind::Keyword,
                                RustExpr::err(err_val),
                            )]
                        }
                    };
                    GenBlock::lift_block(
                        [bind],
                        RustExpr::Control(Box::new(RustControl::If(guard, b_true, Some(b_false)))),
                    )
                }
            }
            _ => {
                let call = Box::new(ctxt.parser().call_method("read_byte").wrap_try());
                let mut cases = Vec::new();

                for (bs, branch) in tree.branches.iter() {
                    let crit = ByteCriterion::from(bs);
                    match crit {
                        ByteCriterion::Any => {
                            unreachable!("unconditional descent with more than one branch");
                        }
                        ByteCriterion::MustBe(b) => {
                            let lhs = MatchCaseLHS::Pattern(RustPattern::PrimLiteral(
                                RustPrimLit::Numeric(RustNumLit::U8(b)),
                            ));
                            let rhs = expand_matchtree(branch, ctxt).flatten();
                            cases.push((lhs, rhs));
                        }
                        ByteCriterion::OtherThan(_) | ByteCriterion::WithinSet(_) => {
                            let guard = crit.as_predicate(RustExpr::local("byte"));
                            let lhs = MatchCaseLHS::WithGuard(
                                RustPattern::CatchAll(Some(Label::from("byte"))),
                                guard,
                            );
                            let rhs = expand_matchtree(branch, ctxt).flatten();
                            cases.push((lhs, rhs));
                        }
                    }
                }

                let value = Box::new(RustExpr::err(
                    RustExpr::scoped(["ParseError"], "ExcludedBranch")
                        .call_with([RustExpr::u64lit(get_trace(&(tree, "catchall-nomatch")))]),
                ));
                let match_block = RustControl::Match(
                    call,
                    RustMatchBody::Refutable(cases, RustCatchAll::ReturnErrorValue { value }),
                );
                GenBlock::simple_expr(RustExpr::Control(Box::new(match_block)))
            }
        }
    }

    let open_peek = GenStmt::Embed(RustStmt::Expr(
        ctxt.parser().call_method("open_peek_context"),
    ));

    // this is a stub for alternate parsing models to replace the `Parser` argument in the context of the expansion
    let ll_context = ProdCtxt { ..ctxt };

    let mut tree_block = expand_matchtree(tree, ll_context);
    let close_peek = GenStmt::Embed(RustStmt::Expr(
        ctxt.parser().call_method("close_peek_context").wrap_try(),
    ));

    // REVIEW - we could definitely clean up the structural grouping of the pieces below
    let mut stmts =
        Vec::with_capacity(tree_block.stmts.len() + if tree_block.ret.is_some() { 1 } else { 2 });

    stmts.push(open_peek);
    stmts.append(&mut tree_block.stmts);
    let ret = match tree_block.ret {
        None => {
            stmts.push(close_peek);
            None
        }
        Some(expr) => Some(GenExpr::BlockScope(Box::new(GenBlock {
            stmts: vec![
                GenStmt::assign("ret", GenBlock::single_expr(expr)),
                close_peek,
            ],
            ret: Some(GenExpr::Embed(RustExpr::local("ret"))),
        }))),
    };
    GenBlock { stmts, ret }
}

fn embed_view_expr(view: &TypedViewExpr<GenType>) -> RustExpr {
    match view {
        TypedViewExpr::Var(name) => RustExpr::local(name.clone()),
        TypedViewExpr::Offset(base, offset) => {
            let offset = embed_expr_nat(offset);
            model::view_offset(embed_view_expr(base), offset.cast_as_usize())
        }
    }
}

fn embed_pattern(pat: &GTPattern) -> RustPattern {
    match pat {
        TypedPattern::Tuple(_, elts) => match elts.as_slice() {
            [TypedPattern::Wildcard(..)] => RustPattern::Fill,
            _ => RustPattern::TupleLiteral(elts.iter().map(embed_pattern).collect()),
        },
        TypedPattern::Variant(gt, vname, inner) => match gt {
            GenType::Def((_, tname), _def) => {
                let constr = Constructor::Compound(tname.clone(), vname.clone());
                let inner_pat = match inner.as_ref() {
                    TypedPattern::Wildcard(..) => RustPattern::Fill,
                    _ => {
                        let inner_t = inner.get_type();
                        let tmp = embed_pattern(inner);
                        // TODO[epic=multiphase] - replace with Phase2 copy_hint
                        if inner_t.is_copy() {
                            tmp
                        } else {
                            tmp.ref_hack()
                        }
                    }
                };
                RustPattern::Variant(constr, Box::new(inner_pat))
            }
            other => {
                unreachable!("cannot inline TypedPattern::Variant with abstract GenType: {other:?}")
            }
        },
        TypedPattern::Option(gt, inner) => match gt {
            GenType::Inline(RustType::Atom(AtomType::Comp(CompType::Option(t)))) => {
                match inner.as_ref() {
                    Some(inner_pat) => {
                        RustPattern::Option(Some(Box::new({
                            let tmp = embed_pattern(inner_pat);
                            // NOTE - when T is Copy, we want `Option<T>` to be destructed to allow direct arithmetic
                            if t.is_copy() {
                                tmp
                            } else {
                                // FIXME - this is a hack to get `Some(ref x)` when matching on Option over non-Copy types
                                tmp.ref_hack()
                            }
                        })))
                    }
                    None => RustPattern::Option(None),
                }
            }
            _ => unreachable!("cannot inline TypedPattern::Option with non-Option GenType: {gt:?}"),
        },
        TypedPattern::Seq(_t, elts) => {
            RustPattern::ArrayLiteral(elts.iter().map(embed_pattern).collect())
        }
        TypedPattern::Wildcard(_) => RustPattern::CatchAll(None),
        TypedPattern::Binding(_, name) => RustPattern::CatchAll(Some(name.clone())),
        TypedPattern::Bool(b) => RustPattern::PrimLiteral(RustPrimLit::Boolean(*b)),
        TypedPattern::U8(n) => RustPattern::PrimLiteral(RustPrimLit::Numeric(RustNumLit::U8(*n))),
        TypedPattern::U16(n) => RustPattern::PrimLiteral(RustPrimLit::Numeric(RustNumLit::U16(*n))),
        TypedPattern::U32(n) => RustPattern::PrimLiteral(RustPrimLit::Numeric(RustNumLit::U32(*n))),
        TypedPattern::U64(n) => RustPattern::PrimLiteral(RustPrimLit::Numeric(RustNumLit::U64(*n))),
        TypedPattern::ZConst(_, z) => {
            RustPattern::PrimLiteral(RustPrimLit::Numeric(RustNumLit::SomeInt(z.clone())))
        }
        TypedPattern::ZRange(_, range) => RustPattern::PrimRange(
            RustPrimLit::Numeric(RustNumLit::SomeInt(range.min.clone())),
            Some(RustPrimLit::Numeric(RustNumLit::SomeInt(range.max.clone()))),
        ),
        TypedPattern::Int(gt, bounds) => match bounds.as_exact() {
            Some(n) => RustPattern::PrimLiteral(RustPrimLit::Numeric(RustNumLit::Usize(n))),
            None => match gt {
                GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::U8))) => {
                    let Ok((min, opt_max)): Result<(u8, Option<u8>), _> = (*bounds).try_into()
                    else {
                        panic!(
                            "ascribed type PrimType::U8 does not match with inherent value-range of bounds: {bounds:?}"
                        )
                    };
                    RustPattern::PrimRange(
                        RustPrimLit::Numeric(RustNumLit::U8(min)),
                        opt_max.map(|n| RustPrimLit::Numeric(RustNumLit::U8(n))),
                    )
                }
                GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::U16))) => {
                    let Ok((min, opt_max)): Result<(u16, Option<u16>), _> = (*bounds).try_into()
                    else {
                        panic!(
                            "ascribed type PrimType::U16 does not match with inherent value-range of bounds: {bounds:?}"
                        )
                    };
                    RustPattern::PrimRange(
                        RustPrimLit::Numeric(RustNumLit::U16(min)),
                        opt_max.map(|n| RustPrimLit::Numeric(RustNumLit::U16(n))),
                    )
                }
                GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::U32))) => {
                    let Ok((min, opt_max)): Result<(u32, Option<u32>), _> = (*bounds).try_into()
                    else {
                        panic!(
                            "ascribed type PrimType::U32 does not match with inherent value-range of bounds: {bounds:?}"
                        )
                    };
                    RustPattern::PrimRange(
                        RustPrimLit::Numeric(RustNumLit::U32(min)),
                        opt_max.map(|n| RustPrimLit::Numeric(RustNumLit::U32(n))),
                    )
                }
                GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::U64))) => {
                    let Ok((min, opt_max)): Result<(u64, Option<u64>), _> = (*bounds).try_into()
                    else {
                        panic!(
                            "ascribed type PrimType::U64 does not match with inherent value-range of bounds: {bounds:?}"
                        )
                    };
                    RustPattern::PrimRange(
                        RustPrimLit::Numeric(RustNumLit::U64(min)),
                        opt_max.map(|n| RustPrimLit::Numeric(RustNumLit::U64(n))),
                    )
                }
                _ => unreachable!("incoherent type for integer bounds: {bounds:?}"),
            },
        },
        TypedPattern::Char(c) => RustPattern::PrimLiteral(RustPrimLit::Char(*c)),
    }
}

/// Helper type that dictates the ownership model when transcribing a `GTExpr` into a `RustExpr`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum ExprInfo {
    #[default]
    /// Uses implicit copy-or-move semantics on referenced local variables
    Natural,
    /// Applies type-aware owned-value coercion to referenced local variables
    EmbedOwned,
}

fn embed_expr(expr: &GTExpr, info: ExprInfo) -> RustExpr {
    match expr {
        TypedExpr::Numeric(_gt, num) => embed_numeric_expr(num),
        TypedExpr::Record(gt, fields) => {
            // `field_types` is `None` only for the `Inline(LocalDef)` case, which (unlike `Def`)
            // carries no inline struct definition to consult - no known case has ever needed a
            // `RecBox` field there, so it's left as a plain pass-through rather than speculatively
            // threading a `defined_types` table into this free function to cover it.
            let (tname, field_types) = match gt {
                GenType::Def((_, tname), decl) => {
                    let field_types = match &decl.def {
                        RustTypeDef::Struct(RustStruct::Record(fts)) => Some(fts.as_slice()),
                        other => unreachable!(
                            "TypedExpr::Record's Def-type is not a Record struct: {other:?}"
                        ),
                    };
                    (tname, field_types)
                }
                GenType::Inline(RustType::Atom(AtomType::TypeRef(LocalType::LocalDef(
                    _ix,
                    tname,
                    _,
                )))) => (tname, None),
                other => unreachable!(
                    "TypedExpr::Record has unexpected type (looking for Def or Inline LocalDef): {other:?}"
                ),
            };
            RustExpr::Struct(
                Constructor::Simple(tname.clone()),
                StructExpr::Record(
                    fields
                        .iter()
                        .map(|(name, val)| {
                            // Mirrors `box_wrap_if_needed` (used for `Variant`/`Tuple`
                            // construction) for a record field: if this field's own declared type
                            // was promoted to `RecBox` (a self/mutually-recursive reference closing
                            // a cycle through this record - see `CodeGen::lift_uvar`), the
                            // constructed value must be `Box::new(..)`-wrapped to match, which also
                            // rules out the field-init shorthand (`{ name }`) below. A field of
                            // type `Option<RecBox<..>>` gets `.map(Box::new)` instead: the value
                            // it is built from (e.g. a `LiftedOption` local) has the unboxed type
                            // `Option<T>`, as `RecBox` is only inserted on the declared field type.
                            let field_ty = field_types.and_then(|fts| {
                                fts.iter().find(|(lbl, _)| lbl == name).map(|(_, ty)| ty)
                            });
                            let embedded = embed_expr_nat(val);
                            let embedded = match field_ty {
                                Some(RustType::Atom(AtomType::Comp(CompType::RecBox(_)))) => {
                                    embedded.wrap_box()
                                }
                                Some(RustType::Atom(AtomType::Comp(CompType::Option(inner))))
                                    if matches!(
                                        inner.as_ref(),
                                        RustType::Atom(AtomType::Comp(CompType::RecBox(_)))
                                    ) =>
                                {
                                    embedded.map_box()
                                }
                                _ => embedded,
                            };
                            let value = match embedded {
                                RustExpr::Entity(RustEntity::Local(ref v)) if v == name => None,
                                other => Some(other),
                            };
                            (name.clone(), value)
                        })
                        .collect(),
                ),
            )
        }
        TypedExpr::Variant(gt, vname, inner) => {
            match gt {
                GenType::Def((_ix, tname), def) => {
                    match &def.def {
                        RustTypeDef::Enum(vars) => {
                            // NOTE - `this` is the definition-level layout of the variant whose name matches `vname` in the enum-declaration found in `gt`
                            let Some(this) = vars.iter().find(|var| var.get_label() == vname)
                            else {
                                unreachable!("Variant not found: {:?}::{:?}", tname, vname)
                            };
                            let constr = Constructor::Compound(tname.clone(), vname.clone());
                            match this {
                                RustVariant::Unit(_vname) => {
                                    // NOTE - the variant we are ultimately constructing (`this`) is found to be a Unit variant, so `inner` does not produce a final value (or implicitly produces `()`).
                                    // REVIEW - determine whether there are any cases where `();` statements end up persisting in the output
                                    RustExpr::BlockScope(
                                        // REVIEW - EmbedCloned would be necessary in the rare case that the block `{ .. } : ()` contains variable references that might be subject to use-after-move issues
                                        vec![RustStmt::Expr(embed_expr_nat(inner))],
                                        Box::new(RustExpr::Struct(constr, StructExpr::Empty)),
                                    )
                                }
                                RustVariant::Tuple(_vname, _elts) => {
                                    // REVIEW - we have no strategy to avoid embedding a value of an N-tuple type as the member of a 1-tuple variant, but this is mostly a cosmetic concern and not a critical flaw
                                    RustExpr::Struct(
                                        constr,
                                        StructExpr::Tuple(vec![embed_expr_nat(inner)]),
                                    )
                                }
                            }
                        }
                        RustTypeDef::Struct(_) => {
                            unreachable!("Variant has non-enum type information")
                        }
                    }
                }
                other => unreachable!(
                    "Cannot embed variant expression with inlined (abstract) GenType: {other:?}"
                ),
            }
        }
        TypedExpr::Destructure(_t, bound_value, pattern, inner) => {
            // NOTE - registration (`Pattern::is_irrefutable_for`) has already rejected any
            // refutable `Destructure`, so only the precision of this layer's judgement varies.
            match destructure_refutability(pattern) {
                // `Indeterminate` arises where this layer cannot confirm irrefutability (e.g. a
                // variant of an inline `LocalDef` type, whose definition is not available here);
                // the registration-time guarantee is trusted, and rustc rejects a plain `let`
                // should the emitted type nonetheless admit other values. Under the
                // `embed_destructure_always_fallback` feature, such a `let` instead carries an
                // `else { unreachable!() }` fallback.
                //
                // NOTE - `embed_pattern` cannot yet lower a variant pattern of inline `LocalDef`
                // type (it requires `GenType::Def` to determine the variant's shape), so the
                // `Indeterminate` case is presently unreachable in practice.
                ck @ (Refutability::Irrefutable | Refutability::Indeterminate) => {
                    // REVIEW - confirm ExprInfo pragmatics of these choices
                    let value = embed_expr(bound_value, info);
                    let pattern = embed_pattern(pattern);
                    let inner = embed_expr(inner, info);

                    let fallback = cfg_select! {
                        feature = "embed_destructure_always_fallback" => {
                            (ck == Refutability::Indeterminate).then(|| {
                                Box::new(RustStmt::Expr(
                                    RustExpr::macro_fn("unreachable").call_with([]),
                                ))
                            })
                        }
                        _ => {{
                            let _ = ck;
                            None
                        }}
                    };
                    inner.prepend_stmt(RustStmt::LetPattern(pattern, value, fallback))
                }
                Refutability::Refutable => panic!(
                    "Destructure pattern judged refutable by codegen but admitted at registration (by `Pattern::is_irrefutable_for`): {pattern:?}"
                ),
            }
        }
        TypedExpr::Match(t, scrutinee, cases) => {
            embed_match_expr(expr, t, scrutinee.as_ref(), cases, info)
        }
        TypedExpr::Tuple(_t, tup) => {
            RustExpr::Tuple(tup.iter().map(|x| embed_expr(x, info)).collect())
        }
        TypedExpr::TupleProj(_, expr_tup, ix) => embed_expr(expr_tup, info).at_pos(*ix),
        TypedExpr::SeqIx(_, expr_seq, ix) => {
            // REVIEW - there is needless cruft generated in the case of `Expr::SeqIx(Expr::EnumFromTo(..))`, but there is a low likelihood of this construction ending up in any practical format
            let ix_expr = RustExpr::Operation(RustOp::AsCast(
                Box::new(embed_expr_nat(ix)),
                PrimType::Usize.into(),
            ));
            embed_expr(expr_seq, info).index(ix_expr)
        }
        TypedExpr::RecordProj(_, expr_rec, fld) => embed_expr(expr_rec, info).field(fld.clone()),
        TypedExpr::Seq(_, elts) => {
            RustExpr::ArrayLit(elts.iter().map(|x| embed_expr(x, info)).collect())
                .call_method("to_vec")
        }
        TypedExpr::Arith(_gt, arith, lhs, rhs) => {
            // NOTE - because arith only deals with Copy types, we oughtn't need any embedded clones
            let mut alt = None;
            let x = embed_expr_nat(lhs);
            let y = embed_expr_nat(rhs);
            let op = match arith {
                Arith::BitAnd => InfixOperator::BitAnd,
                Arith::BitOr => InfixOperator::BitOr,
                Arith::BoolAnd => InfixOperator::BoolAnd,
                Arith::BoolOr => InfixOperator::BoolOr,
                Arith::Add => InfixOperator::Add,
                Arith::Sub => {
                    alt.replace(RustExpr::macro_fn("try_sub").call_with([
                        x.clone(),
                        y.clone(),
                        RustExpr::u64lit(get_trace(&())),
                    ]));
                    InfixOperator::Sub
                }
                Arith::Mul => InfixOperator::Mul,
                Arith::Div => {
                    // TODO - implement try_div! to avoid panic on divide-by-zero
                    InfixOperator::Div
                }
                Arith::Rem => {
                    // TODO - implement try_rem! to avoid panic on remainder-by-zero
                    InfixOperator::Rem
                }
                Arith::Shl => InfixOperator::Shl,
                Arith::Shr => InfixOperator::Shr,
            };
            match alt {
                Some(alt) => alt,
                None => RustExpr::infix(x, op, y),
            }
        }
        TypedExpr::EnumFromTo(_, from, to) => {
            let start = embed_expr_nat(from);
            let stop = embed_expr_nat(to);
            RustExpr::RangeExclusive(Box::new(start), Box::new(stop))
        }
        TypedExpr::IntRel(_, rel, lhs, rhs) => {
            // NOTE - because IntRel only deals with Copy types, we oughtn't need any embedded clones
            let x = embed_expr_nat(lhs);
            let y = embed_expr_nat(rhs);
            let op = match rel {
                IntRel::Eq => InfixOperator::Eq,
                IntRel::Ne => InfixOperator::Neq,
                IntRel::Lt => InfixOperator::Lt,
                IntRel::Gt => InfixOperator::Gt,
                IntRel::Lte => InfixOperator::Lte,
                IntRel::Gte => InfixOperator::Gte,
            };
            RustExpr::infix(x, op, y)
        }
        TypedExpr::Unary(_, op, inner) => {
            // NOTE - because Unary only deals with Copy types, we oughtn't need any embedded clones
            let x = embed_expr_nat(inner);
            match op {
                UnaryOp::BoolNot => {
                    let op = PrefixOperator::BoolNot;
                    RustExpr::Operation(RustOp::PrefixOp(op, Box::new(x)))
                }
                UnaryOp::IntPred => {
                    RustExpr::FunctionCall(Box::new(RustExpr::local("pred")), vec![x])
                }
                UnaryOp::IntSucc => {
                    RustExpr::FunctionCall(Box::new(RustExpr::local("succ")), vec![x])
                }
            }
        }
        TypedExpr::AsU8(x) => embed_as_cast(x, PrimType::U8),
        TypedExpr::AsU16(x) => embed_as_cast(x, PrimType::U16),
        TypedExpr::AsU32(x) => embed_as_cast(x, PrimType::U32),
        TypedExpr::AsU64(x) => embed_as_cast(x, PrimType::U64),
        TypedExpr::U16Be(be_bytes) => {
            RustExpr::local("u16be").call_with([embed_expr_nat(be_bytes)])
        }
        TypedExpr::U16Le(le_bytes) => {
            RustExpr::local("u16le").call_with([embed_expr_nat(le_bytes)])
        }
        TypedExpr::U32Be(be_bytes) => {
            RustExpr::local("u32be").call_with([embed_expr_nat(be_bytes)])
        }
        TypedExpr::U32Le(le_bytes) => {
            RustExpr::local("u32le").call_with([embed_expr_nat(le_bytes)])
        }
        TypedExpr::U64Be(be_bytes) => {
            RustExpr::local("u64be").call_with([embed_expr_nat(be_bytes)])
        }
        TypedExpr::U64Le(le_bytes) => {
            RustExpr::local("u64le").call_with([embed_expr_nat(le_bytes)])
        }
        TypedExpr::AsChar(codepoint) => RustExpr::scoped(["char"], "from_u32")
            .call_with([embed_expr_nat(codepoint)])
            .call_method("unwrap"),
        TypedExpr::SeqLength(gt, seq) => {
            // NOTE - the natural `.len(): _ -> usize` is cast to whichever unsigned type the TypeChecker resolved for this node
            RustExpr::Operation(RustOp::AsCast(
                Box::new(embed_expr_nat(seq).vec_len()),
                gt.to_rust_type(),
            ))
        }
        TypedExpr::Append(_, seq0, seq1) => {
            let lhs = embed_expr(seq0, info);
            let rhs = embed_expr(seq1, info);
            RustExpr::FunctionCall(Box::new(RustExpr::local("seq_append")), vec![lhs, rhs])
        }
        TypedExpr::SubSeq(_, seq, ix, len) => {
            let start_expr = embed_expr_nat(ix);
            let bind_ix = RustStmt::assign(
                "ix",
                RustExpr::Operation(RustOp::AsCast(Box::new(start_expr), PrimType::Usize.into())),
            );
            let end_expr = RustExpr::infix(
                RustExpr::local("ix"),
                InfixOperator::Add,
                RustExpr::Operation(RustOp::AsCast(
                    Box::new(embed_expr_nat(len)),
                    PrimType::Usize.into(),
                )),
            );
            RustExpr::BlockScope(
                vec![bind_ix],
                Box::new(
                    // REVIEW - in some cases, we might be able to get away with slice-typed expressions, but in practice it is easier to vec everything for now and worry about performance later
                    RustExpr::scoped(["Vec"], "from").call_with([RustExpr::Borrow(Box::new(
                        RustExpr::Slice(
                            Box::new(embed_expr_nat(seq)),
                            Box::new(RustExpr::local("ix")),
                            Box::new(end_expr),
                        ),
                    ))]),
                ),
            )
        }
        TypedExpr::SubSeqInflate(_, seq, ix, len) => {
            let start_expr = embed_expr_nat(ix);

            let bind_ix = RustStmt::assign(
                "ix",
                RustExpr::Operation(RustOp::AsCast(Box::new(start_expr), PrimType::Usize.into())),
            );
            let end_expr = RustExpr::infix(
                RustExpr::local("ix"),
                InfixOperator::Add,
                RustExpr::Operation(RustOp::AsCast(
                    Box::new(embed_expr_nat(len)),
                    PrimType::Usize.into(),
                )),
            );

            let range =
                RustExpr::RangeExclusive(Box::new(RustExpr::local("ix")), Box::new(end_expr));

            RustExpr::BlockScope(
                vec![bind_ix],
                Box::new(
                    RustExpr::local("slice_ext")
                        .call_with(vec![embed_expr_nat(seq), range])
                        .call_method("to_vec"),
                ),
            )
        }
        TypedExpr::FlatMap(_, f, seq) => RustExpr::local("try_flat_map_vec")
            .call_with([
                embed_expr_nat(seq)
                    .call_method("iter")
                    .call_method("cloned"),
                embed_lambda(f, ClosureKind::Transform, true, ExprInfo::EmbedOwned),
            ])
            .wrap_try(),
        TypedExpr::FlatMapAccum(_, f, acc_init, _acc_type, seq) => {
            RustExpr::local("try_fold_map_curried")
                .call_with([
                    embed_expr_nat(seq)
                        .call_method("iter")
                        .call_method("cloned"),
                    embed_expr(acc_init, info /* ExprInfo::EmbedCloned */),
                    embed_lambda(f, ClosureKind::Transform, true, ExprInfo::EmbedOwned),
                ])
                .wrap_try()
        }
        TypedExpr::LeftFold(_, f, acc_init, _acc_type, seq) => {
            RustExpr::local("try_fold_left_curried")
                .call_with([
                    embed_expr_nat(seq)
                        .call_method("iter")
                        .call_method("cloned"),
                    embed_expr(acc_init, info /* ExprInfo::EmbedCloned */),
                    embed_lambda(f, ClosureKind::Transform, true, ExprInfo::EmbedOwned),
                ])
                .wrap_try()
        }
        TypedExpr::FlatMapList(_, f, _ret_type, seq) => RustExpr::local("try_flat_map_append_vec")
            .call_with([
                embed_expr_nat(seq)
                    .call_method("iter")
                    .call_method("cloned"),
                embed_lambda_dft(f, ClosureKind::PairBorrowOwned, true),
            ])
            .wrap_try(),
        TypedExpr::FindByKey(ty, mode, f, query, seq) => {
            // A byte-string key is borrowed as a slice (by the key closure, and for the query), and
            // any other key, an unsigned integer, is copied
            let is_bytes = query
                .get_type()
                .is_some_and(|t| t.to_rust_type().is_seq_or_slice());
            // identifier-string for the correct prelude-function to call, based on the search mode and key type
            let which_fn = match (mode, is_bytes) {
                (KeySearch::Sorted, false) => "find_by_key_sorted",
                (KeySearch::First, false) => "find_by_key_first",
                (KeySearch::Last, false) => "find_by_key_last",
                (KeySearch::Sorted, true) => "find_by_bytes_key_sorted",
                (KeySearch::First, true) => "find_by_bytes_key_first",
                (KeySearch::Last, true) => "find_by_bytes_key_last",
            };
            let (key_kind, query) = if is_bytes {
                (
                    ClosureKind::ExtractKeyRef,
                    embed_expr(query, ExprInfo::Natural).vec_as_slice(),
                )
            } else {
                (
                    ClosureKind::ExtractKey,
                    embed_expr(query, ExprInfo::Natural),
                )
            };
            let seq = embed_expr_nat(seq).vec_as_slice();
            // The prelude searches a slice. A `Vec`-typed sequence may be an owned `Vec` (e.g.
            // decoded locally) or a slice (a decoder argument), and `vec_as_slice` suits both.
            let f_extract_key = embed_lambda_dft(f, key_kind, false);
            RustExpr::local(which_fn)
                .call_with([f_extract_key, query, seq])
                .owned_opt_ref(ty.to_rust_type())
        }
        TypedExpr::Dup(_, n, expr) => {
            // NOTE - the dup count should be simple, but the duplicated expression must be move-safe
            let count = RustExpr::Operation(RustOp::AsCast(
                Box::new(embed_expr_nat(n)),
                PrimType::Usize.into(),
            ));
            RustExpr::local("dup_n").call_with([count, embed_expr_owned(expr)])
        }
        TypedExpr::Var(t, vname) => {
            // TODO[epic=soundness] - implement proper checks for proper scoping and variable-name sanitization; review the set of identifiers that are generated by codegen itself, and ensure that they do not shadow format-level variables
            let loc = RustExpr::local(vname.clone());
            let expr_type = t.to_rust_type();
            match info {
                ExprInfo::EmbedOwned => RustExpr::owned(loc, expr_type),
                ExprInfo::Natural => loc,
            }
        }
        TypedExpr::Bool(b) => RustExpr::bool_lit(*b),
        TypedExpr::U8(n) => RustExpr::u8lit(*n),
        TypedExpr::U16(n) => RustExpr::u16lit(*n),
        TypedExpr::U32(n) => RustExpr::u32lit(*n),
        TypedExpr::U64(n) => RustExpr::u64lit(*n),
        TypedExpr::Lambda(_, _, _) => unreachable!(
            "TypedExpr::Lambda unsupported as first-class embed (requires embed_lambda with proper ClosureKind argument)"
        ),
        // TODO - determine if we need to type-annotate the Some call based on the gt we are currently ignoring
        TypedExpr::LiftOption(_, Some(x)) => embed_expr(x, info).wrap_some(),
        TypedExpr::LiftOption(_, None) => RustExpr::option_none(),
    }
}

/// Constructs the appropriate `RustExpr` for an embedded (typed) numeric-subtree expression.
fn embed_numeric_expr(num: &TypedNumExpr<GenType>) -> RustExpr {
    use crate::numeric::codegen::synthesize;
    synthesize(num)
}

/// Embeds a `match` expression, given the scrutinee and its type, and the set of patterns and their corresponding branch-values.
fn embed_match_expr(
    expr: &GTExpr,
    expr_type: &GenType,
    scrutinee: &GTExpr,
    cases: &Vec<(GTPattern, GTExpr)>,
    info: ExprInfo,
) -> RustExpr {
    let head = match scrutinee
        .get_type()
        .as_deref()
        .and_then(GenType::as_vec_type)
    {
        // if the scrutinee is a `Vec`, we need to ensure that it is not moved into the match, so we borrow such scrutinees as a slice
        Some(..) => embed_expr_nat(scrutinee).vec_as_slice(),
        None => embed_expr_nat(scrutinee),
    };

    if matches!(
        expr_type,
        GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::Bool)))
    ) {
        if let Some(positive_patterns) = try_as_matches_macro_cases(cases, true) {
            return RustExpr::Macro(RustMacro::Matches(Box::new(head), positive_patterns));
        }
        if let Some(negative_patterns) = try_as_matches_macro_cases(cases, false) {
            return RustExpr::Macro(RustMacro::Matches(Box::new(head), negative_patterns)).negate();
        }
    }

    let ck = refutability_check(
        &scrutinee
            .get_type()
            .expect("unexpected lambda in match-scrutinee position"),
        cases,
    );

    let rust_cases = cases
        .iter()
        .map(|(pat, rhs)| {
            (
                MatchCaseLHS::Pattern(embed_pattern(pat)),
                vec![RustStmt::Return(
                    ReturnKind::Implicit,
                    embed_expr(rhs, info),
                )],
            )
        })
        .collect::<Vec<RustMatchCase>>();
    let rust_body = match ck {
        Refutability::Refutable | Refutability::Indeterminate => RustMatchBody::Refutable(
            rust_cases,
            RustCatchAll::ReturnErrorValue {
                value: Box::new(RustExpr::err(
                    RustExpr::scoped(["ParseError"], "ExcludedBranch")
                        .call_with([RustExpr::u64lit(get_trace(&expr))]),
                )),
            },
        ),
        Refutability::Irrefutable => RustMatchBody::Irrefutable(rust_cases),
    };
    RustExpr::Control(Box::new(RustControl::Match(Box::new(head), rust_body)))
}

/// Speculatively collects the RustPatterns corresponding to the match-set of a `matches!`-like `match` expression,
/// given a set of patterns and their corresponding branch-values.
///
/// Collects the set as a positive-match if `branch_sel` is `true` (for `matches!(x, positive)`)
/// and as a negated-match if `branch_sel` is `false` (for `!matches!(x, negative)`)
fn try_as_matches_macro_cases(
    cases: &[(GTPattern, GTExpr)],
    branch_sel: bool,
) -> Option<Vec<RustPattern>> {
    let mut accum = Vec::new();
    for (pat, branch_val) in cases {
        match branch_val {
            TypedExpr::Bool(bval) => {
                if *bval == branch_sel {
                    if matches!(pat, TypedPattern::Wildcard(..)) && cases.len() > 1 {
                        return None;
                    }
                    accum.push(embed_pattern(pat));
                } else if !matches!(pat, TypedPattern::Wildcard(..)) {
                    return None;
                }
            }
            _other => return None,
        }
    }
    Some(accum)
}

/// Shorthand for embedding an expression with `ExprInfo::Natural`
fn embed_expr_nat(expr: &TypedExpr<GenType>) -> RustExpr {
    embed_expr(expr, ExprInfo::Natural)
}

/// Embeds an explicit `AsU*` cast of `x` to `target`.
///
/// If the `GenType` of `x` is already exactly `target`, the cast would be a no-op, so `x` is embedded as-is
/// (e.g. `AsU32(SeqLength(..))` emits `(x.len()) as u32` rather than `((x.len()) as u32) as u32`).
fn embed_as_cast(x: &TypedExpr<GenType>, target: PrimType) -> RustExpr {
    let inner = embed_expr_nat(x);
    if x.get_type().as_deref() == Some(&GenType::from(target)) {
        inner
    } else {
        RustExpr::Operation(RustOp::AsCast(Box::new(inner), target.into()))
    }
}

/// Shorthand for embedding an expression with `ExprInfo::EmbedOwned`
fn embed_expr_owned(x: &TypedExpr<GenType>) -> RustExpr {
    embed_expr(x, ExprInfo::EmbedOwned)
}

#[cfg(test)]
mod embed_expr_tests {
    use super::*;

    #[test]
    /// Regression test for the unoptimized case of `Expr::SeqIx(Expr::EnumFromTo(a, b), c)`
    ///
    /// Current behavior results in `(a..b)[c]`, which isn't even valid Rust-code. Because there are
    /// no compiler warnings to this effect, we can be sure that this case isn't happening in practice.
    ///
    /// Properly speaking, the outcome should be `a + c`, or a panic if `c >= b - a`.
    fn test_regression_unoptimized_seqix_of_enum_from_to() {
        let range = {
            let min = GTExpr::U32(0);
            let max = GTExpr::U32(100);
            let seq_type = GenType::from(RustType::Atom(AtomType::Comp(CompType::Vec(Box::new(
                RustType::from(MachineUint::U32),
            )))));
            GTExpr::EnumFromTo(seq_type, Box::new(min), Box::new(max))
        };
        let ix = GTExpr::U32(42);
        let expr = GTExpr::SeqIx(
            GenType::from(RustType::from(MachineUint::U32)),
            Box::new(range),
            Box::new(ix),
        );
        let actual = embed_expr_nat(&expr);
        if let RustExpr::Index(lhs, rhs) = &actual
            && let (
                RustExpr::RangeExclusive(start, stop),
                RustExpr::Operation(RustOp::AsCast(
                    ix,
                    RustType::Atom(AtomType::Prim(PrimType::Usize)),
                )),
            ) = (lhs.as_ref(), rhs.as_ref())
            && let (
                RustExpr::PrimitiveLit(RustPrimLit::Numeric(RustNumLit::U32(a))),
                RustExpr::PrimitiveLit(RustPrimLit::Numeric(RustNumLit::U32(b))),
                RustExpr::PrimitiveLit(RustPrimLit::Numeric(RustNumLit::U32(c))),
            ) = (start.as_ref(), stop.as_ref(), ix.as_ref())
            && *a == 0
            && *b == 100
            && *c == 42
        {
            ()
        } else {
            panic!("assertion failed! {actual:?} does not match expected shape")
        }
    }
}

#[derive(Clone, Copy, Debug, PartialOrd, PartialEq, Ord, Eq, Default)]
enum Refutability {
    Refutable,
    #[default]
    Indeterminate,
    Irrefutable,
}

impl Refutability {
    fn and(self, other: Self) -> Self {
        Ord::min(self, other)
    }

    fn or(self, other: Self) -> Self {
        Ord::max(self, other)
    }
}

/// Determines the 'refutability' of a set of match-branches `cases`,
/// when matching against a value of the given `head_type`.
///
/// If it is determined that the match-set is exhaustive over the given `head_type`, returns `Refutability::Irrefutable`.
/// This is typically the case when `cases` contains a wildcard or unconditional bindin-pattern, or when `head_type` has
/// a small enumerable set of possible shapes each of which are matched irrefutably.
///
/// If it is determined that at least one value of `head_type` satisfies no pattern-match, returns `Refutability::Refutable`.
///
/// If neither determination can be made before reaching prohibitive complexity limits, returns `Refutability::Indeterminate`.
///
/// # Notes
///
/// `cases` is typed as `&[(TypedPattern, A)]` to allow this function to be called over the original
/// list of branches in a match-construction, and the `A` values are left out of the analysis; the
/// overall branch-set may be formatted using `std::fmt::Debug` in certain edge-cases, hence the
/// requirement that `A` be `Debug`. Furthermore, to allow this function to recurse into itself
/// after modifying the pattern-set, `A` is also provisionally required to be `Clone`, though this
/// is not a hard requirement and merely exists to preserve identifying information for the aforementioned
/// debug-panics.
fn refutability_check<A: std::fmt::Debug + Clone>(
    head_type: &GenType,
    cases: &[(TypedPattern<GenType>, A)],
) -> Refutability {
    if contains_irrefutable_pattern(cases) {
        return Refutability::Irrefutable;
    }
    match head_type {
        GenType::Inline(rt) => match rt {
            RustType::Atom(at) => match at {
                AtomType::TypeRef(lt) => match lt {
                    LocalType::LocalDef(ix, lbl, _) => unreachable!(
                        "inline LocalDef ({ix}, {lbl}) cannot be resolved without external context, use GenType::Def instead"
                    ),
                    LocalType::External(t) => unreachable!(
                        "external type '{t}' cannot be resolved without further information"
                    ),
                },
                AtomType::Signed(pxt) => match pxt {
                    // NOTE[epic=embedded-num] - Int can't cover negative values yet, so these are all refutable
                    MachineSint::I8 | MachineSint::I16 | MachineSint::I32 | MachineSint::I64 => {
                        Refutability::Refutable
                    }
                },
                AtomType::Prim(pt) => match pt {
                    PrimType::Unit => {
                        if cases.is_empty() {
                            Refutability::Refutable
                        } else {
                            Refutability::Irrefutable
                        }
                    }
                    PrimType::Unsigned(uint_t) => {
                        let coverage =
                            util::IntCoverage::from_iter(cases.iter().map(|(pat, _)| pat));
                        if coverage.covers_all(0..=uint_t.upper_bound()) {
                            Refutability::Irrefutable
                        } else {
                            Refutability::Refutable
                        }
                    }
                    // we cannot exhaustively cover char values because they can only be matched one-at-a-time (unlike integers) and there are too many cases
                    PrimType::Char => Refutability::Indeterminate,
                    PrimType::Bool => {
                        // mask for inclusion with indices 0: false, 1: true
                        let mut cover_mask = [false, false];
                        for (pat, _) in cases {
                            match pat {
                                TypedPattern::Bool(b) => {
                                    let ix = if *b { 1 } else { 0 };
                                    cover_mask[ix] = true;
                                }
                                _ => {
                                    continue;
                                }
                            }
                        }
                        if cover_mask[0] && cover_mask[1] {
                            Refutability::Irrefutable
                        } else {
                            Refutability::Refutable
                        }
                    }
                    // any match on usize is only exhaustive with a catch-all, which we have precluded above
                    PrimType::Usize => Refutability::Refutable,
                },
                AtomType::Comp(ct) => match ct {
                    CompType::Vec(_) | CompType::RawSlice(_) => Refutability::Refutable, // Vec can have any length, so no match can be exhaustive without catchalls
                    CompType::RecBox(_t) => {
                        unreachable!("Box is not a sensible scrutinee for match-expressions");
                    }
                    CompType::PhantomData(..) => {
                        unreachable!("PhantomData is not a sensible scrutinee");
                        // Refutability::Irrefutable
                    }
                    CompType::Option(t) => {
                        let none_covered = cases
                            .iter()
                            .any(|(pat, _)| matches!(pat, TypedPattern::Option(_, None)));
                        if !none_covered {
                            return Refutability::Refutable;
                        }

                        let some_cases: Vec<(TypedPattern<GenType>, A)> = cases
                            .iter()
                            .filter_map(|(pat, rhs)| match pat {
                                TypedPattern::Option(_, Some(x)) => {
                                    Some(((**x).clone(), rhs.clone()))
                                }
                                _ => None,
                            })
                            .collect();
                        let rust_type = (**t).clone();
                        refutability_check(&GenType::Inline(rust_type), &some_cases)
                    }
                    CompType::Result(_, _) => {
                        unreachable!("unexpected result in pattern head-type")
                    }
                    CompType::Borrow(_, _, t) => {
                        refutability_check(&GenType::Inline((**t).clone()), cases)
                    }
                },
            },
            RustType::AnonTuple(ts) => {
                // we have already checked in contains_irrefutable_pattern that there is no (_x0, ..., _xN) pattern
                if ts.is_empty() && !cases.is_empty() {
                    Refutability::Irrefutable
                } else {
                    Refutability::Indeterminate
                }
            }
            RustType::Verbatim(_, _) => {
                unreachable!("verbatim types not expected in generated match-expressions")
            }
            RustType::ReadArray(..) => {
                unreachable!("ReadArray not expected in generated match-expressions")
            }
            RustType::ViewObject(..) => {
                unreachable!("ViewObject not expected in generated match-expressions")
            }
        },
        GenType::Def(_, def) => {
            match &def.def {
                RustTypeDef::Enum(vars) => {
                    // NOTE - we encounter badness when attempting to check full-variant coverage using subtyped partial unions
                    // NOTE - we can only check for every possible value being covered for every possible variant
                    let mut variant_coverage: StableMap<Label, Refutability, BTree> = vars
                        .iter()
                        .map(|x| (x.get_label().clone(), Refutability::Refutable))
                        .collect();
                    for (pat, _) in cases {
                        match pat {
                            TypedPattern::Variant(_, vname, inner_pat) => {
                                let entry = variant_coverage.entry(vname.clone());

                                if is_pattern_irrefutable(inner_pat) {
                                    entry.and_modify(|prior| {
                                        *prior = prior.or(Refutability::Irrefutable);
                                    });
                                } else {
                                    entry.and_modify(|prior| {
                                        *prior = prior.or(Refutability::Indeterminate);
                                    });
                                }
                            }
                            _ => {
                                continue;
                            }
                        }
                    }
                    variant_coverage
                        .values()
                        .cloned()
                        .reduce(Refutability::and)
                        .unwrap()
                }
                RustTypeDef::Struct(st) => {
                    unreachable!(
                        "there are no patterns that match simple structures in place: {st:?}, {cases:#?}"
                    );
                }
            }
        }
    }
}

/// Returns `true` if the given pattern is irrefutable, i.e. it is satisfied by every possible value of a given type
///
/// Determined inductively from a base-case of atomic irrefutable patterns `TypedPattern::Binding` and `TypedPattern::WildCard`;
/// a pattern whose head-normal form is invariant for its type is also irrefutable if every sub-pattern within its head-normal form
/// is irrefutale by this same token.
///
/// E.g. `(_, _, _)` is irrefutable because the tuple-shape is implicitly invariant for the type it matches, whereas `[_]` is easily refuted
/// by sequences of length not equal to one.
fn is_pattern_irrefutable(pat: &TypedPattern<GenType>) -> bool {
    match pat {
        TypedPattern::Binding(..) | TypedPattern::Wildcard(..) => true,
        TypedPattern::Tuple(_, elts) => elts.iter().all(is_pattern_irrefutable),
        TypedPattern::Seq(..) => false, // there is no exhaustive pattern-set for sequences as they can have any length...
        TypedPattern::Variant(gt, lab, inner) => {
            // a variant pattern is irrefutable if there are no other variants and the inner expression is also irrefutable
            is_pattern_irrefutable(inner)
                && (match gt {
                    GenType::Def(_, def) => match &def.def {
                        RustTypeDef::Enum(vars) => vars.len() == 1 && vars[0].get_label() == lab,
                        _ => unreachable!("variant pattern will never match struct-typed value"),
                    },
                    GenType::Inline(RustType::Atom(AtomType::TypeRef(LocalType::LocalDef(..)))) => {
                        false
                    } // we cannot identify mono-variants at this layer
                    _ => unreachable!("variant pattern cannot match non-LocalDef type"),
                })
        }
        TypedPattern::Int(
            GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::Unsigned(uint)))),
            Bounds { min: 0, max },
        ) => {
            // compared in `u64`, as registration's `bounds_cover_base` does: on a 32-bit target,
            // `u64::MAX as usize` would truncate to `u32::MAX`
            let type_max = match uint {
                MachineUint::U8 => u8::MAX as u64,
                MachineUint::U16 => u16::MAX as u64,
                MachineUint::U32 => u32::MAX as u64,
                MachineUint::U64 => u64::MAX,
            };
            max.is_none_or(|v| v as u64 == type_max)
        }
        _ => false, // all the other cases are prim-types that cover only one of N > 1 possible values
    }
}

/// Judges the refutability of the pattern of a `Destructure`, as [`is_pattern_irrefutable`] does,
/// except that a variant pattern over an inline `LocalDef` type, whose variant set is not
/// available at this layer, is `Indeterminate` rather than refutable.
fn destructure_refutability(pat: &TypedPattern<GenType>) -> Refutability {
    match pat {
        TypedPattern::Binding(..) | TypedPattern::Wildcard(..) => Refutability::Irrefutable,
        TypedPattern::Tuple(_, elts) => elts
            .iter()
            .map(destructure_refutability)
            .fold(Refutability::Irrefutable, Refutability::and),
        TypedPattern::Variant(gt, lab, inner) => {
            let outer = match gt {
                GenType::Def(_, def) => match &def.def {
                    RustTypeDef::Enum(vars) if vars.len() == 1 && vars[0].get_label() == lab => {
                        Refutability::Irrefutable
                    }
                    _ => Refutability::Refutable,
                },
                GenType::Inline(RustType::Atom(AtomType::TypeRef(LocalType::LocalDef(..)))) => {
                    Refutability::Indeterminate
                }
                _ => Refutability::Refutable,
            };
            outer.and(destructure_refutability(inner))
        }
        other if is_pattern_irrefutable(other) => Refutability::Irrefutable,
        _ => Refutability::Refutable,
    }
}

#[cfg(test)]
mod destructure_refutability_tests {
    use super::*;

    fn u8_type() -> GenType {
        GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::Unsigned(
            MachineUint::U8,
        ))))
    }

    fn inline_local_def() -> GenType {
        GenType::Inline(RustType::Atom(AtomType::TypeRef(LocalType::LocalDef(
            0,
            Label::from("Foo"),
            None,
        ))))
    }

    #[test]
    fn tuple_of_bindings_is_irrefutable() {
        let pat = TypedPattern::Tuple(
            GenType::Inline(RustType::AnonTuple(vec![])),
            vec![
                TypedPattern::Binding(u8_type(), Label::from("x")),
                TypedPattern::Wildcard(u8_type()),
            ],
        );
        assert_eq!(destructure_refutability(&pat), Refutability::Irrefutable);
    }

    #[test]
    fn inline_local_def_variant_is_indeterminate() {
        let pat = TypedPattern::Variant(
            inline_local_def(),
            Label::from("A"),
            Box::new(TypedPattern::Binding(u8_type(), Label::from("x"))),
        );
        assert_eq!(destructure_refutability(&pat), Refutability::Indeterminate);
    }

    #[test]
    fn literal_under_inline_local_def_variant_is_refutable() {
        let pat = TypedPattern::Variant(
            inline_local_def(),
            Label::from("A"),
            Box::new(TypedPattern::U8(2)),
        );
        assert_eq!(destructure_refutability(&pat), Refutability::Refutable);
    }

    #[test]
    fn seq_is_refutable() {
        let pat = TypedPattern::Seq(
            u8_type(),
            vec![TypedPattern::Binding(u8_type(), Label::from("x"))],
        );
        assert_eq!(destructure_refutability(&pat), Refutability::Refutable);
    }
}

/// Returns `true` if any pattern-lhs among the match-cases `head_cases` is irrefutable,
/// i.e. it cannot fail to match for any value.
///
/// Only true of
fn contains_irrefutable_pattern<A>(head_cases: &[(TypedPattern<GenType>, A)]) -> bool {
    for (pat, _) in head_cases {
        if is_pattern_irrefutable(pat) {
            return true;
        }
    }
    false
}

/// Marker-type for different syntactic categories of closure, with respect to what type of
/// capture they perform (i.e. move or borrow)
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum ClosureKind {
    /// Category for closures that take a single borrowed argument, most commonly for predicates: `|_: &T| -> bool`, or `|_: &T| -> _` in general
    Predicate,
    /// Category for closures that take a single owned argument and return another owned value: `|_: T| -> T`, `|_: T| -> U`
    Transform,
    /// Hybrid category for closures taking a 2-tuple (pair) whose first element is borrowed: `|(x, y): (&T, U)| -> _`
    PairBorrowOwned,
    /// Hybrid category for closures taking an pair-argument, the first element of which is owned and the second of which is borrowed
    PairOwnedBorrow,
    /// Category for closures that 'extract' a `Copy`able key-element from a borrowed complex type, most commonly for `Expr::FindByKey`: `|_: &T| -> K`
    ///
    /// Operationally similar to [`ClosureKind::Predicate`], but specialized for `Expr::FindByKey`. In general, if the returned value is a `Copy`-typed
    /// data-member of the argument, e.g. a field or positional argument thereof, `FindByKey` is preferred over `Predicate`. For boolean predicates or
    /// general computations that don't uniquely identify the argument, `Predicate` is preferred.
    ExtractKey,
    /// Category for closures that extract a byte-string key from a borrowed complex type, for
    /// `Expr::FindByKey` on `Seq(U8)` keys: `|_: &T| -> Cow<[u8]>`. A key stored in the element is
    /// borrowed as a slice rather than copied out; one the closure builds is returned owned.
    ExtractKeyRef,
}

impl ClosureKind {
    /// Shapes the embedded body (`body`, embedded from `src`) of a closure of this kind.
    ///
    /// An `ExtractKeyRef` body becomes a `Cow<[u8]>`. When `src` is a place (a variable, or a
    /// field or tuple member of one), it is borrowed as a slice, which is valid whether it is a
    /// `Vec<u8>` or already a slice. Otherwise its value is a temporary that a borrow would not
    /// outlive, so it is converted as-is (`Cow::from` takes a `Vec<u8>` or a slice).
    fn shape_body(self, src: &GTExpr, body: RustExpr) -> RustExpr {
        match self {
            ClosureKind::ExtractKeyRef => {
                let key = if is_place_expr(src) {
                    body.vec_as_slice()
                } else {
                    body
                };
                RustExpr::scoped(["std", "borrow", "Cow"], "from").call_with([key])
            }
            _ => body,
        }
    }
}

/// Whether `expr` is embedded as a place expression (a variable, or a field or tuple member of
/// one), which a closure may return a borrow of.
fn is_place_expr(expr: &GTExpr) -> bool {
    match expr {
        TypedExpr::Var(..) => true,
        TypedExpr::RecordProj(_, inner, _) | TypedExpr::TupleProj(_, inner, _) => {
            is_place_expr(inner)
        }
        _ => false,
    }
}

/// Transcribes `GTExpr::Lambda` instances into RustExpr values.
///
/// When `kind` is `ClosureKind::Predicate` or `ClosureKind::ExtractKey`,
/// the resulting RustExpr will be a closure that operates on a **reference** to its associated argument-type.
///
/// When `kind` is `ClosureKind::Transform`, the resulting RustExpr will be a closure that operates on an **owned** value of its associated argument-type.
///
/// For hybrid `kind`s `PairBorrowOwned` and `PairOwnedBorrow`, the closure in question operates on a 2-tuple with one member borrowed and one member owned.
///
/// The `needs_ok` argument controls whether the overall body of the closure expression will be wrapped in `Ok` or not, which depends on whether
/// there are any short-circuiting code-paths within the embedded lambda body. If `true`, an `Ok(...)` will be produced. Otherwise, the body will be
/// transcribed as-is.
///
/// Additionally takes an argument `info` that dictates how the body is to be transcribed, according to the
/// implied `ExprInfo`-dependent semantics used in [`embed_expr`].
fn embed_lambda(expr: &GTExpr, kind: ClosureKind, needs_ok: bool, info: ExprInfo) -> RustExpr {
    match expr {
        TypedExpr::Lambda((head_t, _), head, body) => match kind {
            ClosureKind::Predicate | ClosureKind::ExtractKey | ClosureKind::ExtractKeyRef => {
                let expansion = kind.shape_body(body, embed_expr(body, info));
                // NOTE - despite the name, `new_predicate` also applies for ExtractKey-style closures
                RustExpr::Closure(RustClosure::new_predicate(
                    head.clone(),
                    Some(head_t.clone().to_rust_type()),
                    if needs_ok {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
            ClosureKind::Transform => {
                let expansion = embed_expr(body, info);
                RustExpr::Closure(RustClosure::new_transform(
                    head.clone(),
                    Some(head_t.clone().to_rust_type()),
                    if needs_ok {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
            ClosureKind::PairBorrowOwned => {
                let RustType::AnonTuple(args) = head_t.clone().to_rust_type() else {
                    panic!("type {head_t:?} does not look like a tuple...")
                };
                let point_t = {
                    let (fst, snd) = extract_pair(args);
                    RustType::AnonTuple(vec![fst.borrow_immutable_elided(), snd])
                };
                let expansion = embed_expr(body, info);
                RustExpr::Closure(RustClosure::new_transform(
                    head.clone(),
                    Some(point_t),
                    if needs_ok {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
            ClosureKind::PairOwnedBorrow => {
                let RustType::AnonTuple(args) = head_t.clone().to_rust_type() else {
                    panic!("type {head_t:?} does not look like a tuple...")
                };
                let point_t = {
                    let (fst, snd) = extract_pair(args);
                    RustType::AnonTuple(vec![fst, snd.borrow_immutable_elided()])
                };
                let expansion = embed_expr(body, info);
                RustExpr::Closure(RustClosure::new_transform(
                    head.clone(),
                    Some(point_t),
                    if needs_ok {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
        },
        _other => unreachable!("embed_lambda_t expects a lambda, found {_other:?}"),
    }
}

/// Version of [`embed_lambda`] that uses the implied-default `ExprInfo` argument.
fn embed_lambda_dft(expr: &GTExpr, kind: ClosureKind, needs_ok: bool) -> RustExpr {
    embed_lambda(expr, kind, needs_ok, ExprInfo::Natural)
}

#[derive(Debug, Clone)]
struct TypedLambda<TypeRep> {
    head: Label,
    head_type: TypeRep,
    kind: ClosureKind,
    // REVIEW - we might be able to deprecate this field and use is_short_circuiting instead
    body: Rc<TypedExpr<TypeRep>>,
    __beta_reducible: OnceCell<bool>,
    __needs_ok: OnceCell<bool>,
}

/// REVIEW - consider how GenLambda and GenBlock interoperate (or, possibly, fail to)
type GenLambda = TypedLambda<GenType>;

impl GenLambda {
    pub fn get_head_var(&self) -> &Label {
        &self.head
    }

    /// Fallibly constructs a `GenLambda` from a `TypedExpr<GenType>`, panicking if it is not a Lambda variant.
    ///
    /// Additionally takes in the `kind` and `needs_ok` parameters that would normally be
    /// passed to [`GenLambda::new`] or [`embed_lambda_dft`].
    pub fn from_expr(expr: GTExpr, kind: ClosureKind) -> Self {
        let TypedExpr::Lambda((head_type, _), head, body) = expr else {
            unreachable!("GenLambda::from_expr expects a lambda, found {expr:?}")
        };
        let body = Rc::new(*body);
        Self::new(head, head_type, kind, body)
    }

    fn new(head: Label, head_type: GenType, kind: ClosureKind, body: Rc<GTExpr>) -> Self {
        Self {
            head,
            head_type,
            kind,
            body,
            __beta_reducible: OnceCell::new(),
            __needs_ok: OnceCell::new(),
        }
    }

    fn try_alpha_convert(&self, new_head: &Label) -> Option<Self> {
        assert_ne!(&self.head, new_head, "alpha conversion would be no-op");
        let _trial_conv = self.clone();
        // TOOD - implement alpha conversion
        None
    }

    fn beta_reduce(&self, param: RustExpr, body_info: ExprInfo) -> RustExpr {
        match param.as_local() {
            Some(outer) => {
                if **outer == *self.head {
                    self.kind
                        .shape_body(&self.body, embed_expr(&self.body, body_info))
                } else if let Some(rebound) = self.try_alpha_convert(outer) {
                    self.kind
                        .shape_body(&rebound.body, embed_expr(&rebound.body, body_info))
                } else {
                    let bind_param_and_head = match self.kind {
                        ClosureKind::Predicate
                        | ClosureKind::ExtractKey
                        | ClosureKind::ExtractKeyRef => {
                            let bind_param_to_head =
                                RustStmt::assign(self.head.clone(), RustExpr::borrow_of(param));
                            vec![bind_param_to_head]
                        }
                        ClosureKind::Transform => {
                            let bind_param_to_head = RustStmt::assign(self.head.clone(), param);
                            vec![bind_param_to_head]
                        }
                        ClosureKind::PairBorrowOwned => {
                            use rust_ast::CaptureSemantics::*;
                            // REVIEW - This may lead to redundancy if the body itself de-structures the pair
                            const PAIR_BIND: [&str; 2] = ["fst", "snd"];
                            const SEMANTICS: [CaptureSemantics; 2] = [Ref, Owned];
                            let bind_param_to_tuple = RustStmt::destructure(
                                RustPattern::tuple_capture(PAIR_BIND, SEMANTICS),
                                param,
                            );
                            let bind_tuple_to_head = RustStmt::assign(
                                self.head.clone(),
                                RustExpr::local_tuple(PAIR_BIND),
                            );
                            vec![bind_param_to_tuple, bind_tuple_to_head]
                        }
                        ClosureKind::PairOwnedBorrow => {
                            use rust_ast::CaptureSemantics::*;
                            // REVIEW - This may lead to redundancy if the body itself de-structures the pair
                            const PAIR_BIND: [&str; 2] = ["fst", "snd"];
                            const SEMANTICS: [CaptureSemantics; 2] = [Owned, Ref];
                            let bind_param_to_tuple = RustStmt::destructure(
                                RustPattern::tuple_capture(PAIR_BIND, SEMANTICS),
                                param,
                            );
                            let bind_tuple_to_head = RustStmt::assign(
                                self.head.clone(),
                                RustExpr::local_tuple(PAIR_BIND),
                            );
                            vec![bind_param_to_tuple, bind_tuple_to_head]
                        }
                    };
                    let expansion = self
                        .kind
                        .shape_body(&self.body, embed_expr(&self.body, body_info));
                    RustExpr::BlockScope(bind_param_and_head, Box::new(expansion))
                }
            }
            None => {
                let head_bind = RustStmt::assign(self.head.clone(), param);
                let expansion = embed_expr(&self.body, body_info);
                RustExpr::BlockScope(vec![head_bind], Box::new(expansion))
            }
        }
    }

    /// Internal driver for [`Self::apply_pair`] after the beta-reduction criterion has been settled,
    /// which takes the final form of `param0` and `param1` without any further modifications.
    ///
    /// Specifically, this method expands the body of `self` and performs a deep traversal that
    /// appropriately substitutes the parameter-pair wherever the head variable is referenced.
    fn __apply_pair(&self, param0: RustExpr, param1: RustExpr, body_info: ExprInfo) -> RustExpr {
        let raw_expansion = embed_expr(&self.body, body_info);
        match raw_expansion {
            RustExpr::BlockScope(stmts, tail) => match stmts.as_slice() {
                // NOTE - if we are producing a RustExpr::BlockScope with an empty block, the code-generation engine is broken somehow and so we are willing to panic
                [] => unreachable!("empty RustStmt-array in RustExpr::BlockScope"),
                // NOTE - based on the `crate::helper::lambda_tuple` helper, we assume and specialize for pair-lambdas that immediately de-structure the pair (as the first statement)
                [first, rest @ ..] => match first {
                    RustStmt::LetPattern(pat, rhs, None) if rhs.as_local() == Some(&self.head) => {
                        match pat {
                            RustPattern::TupleLiteral(pair) => match &pair[..] {
                                [RustPattern::CatchAll(fst), RustPattern::CatchAll(snd)] => {
                                    let mut out_stmts = Vec::new();
                                    if let Some(fst_lbl) = fst {
                                        if rest.contains_var_ref(fst_lbl)
                                            || tail.contains_var_ref(fst_lbl)
                                        {
                                            let fst_bind =
                                                RustStmt::assign(fst_lbl.clone(), param0);
                                            out_stmts.push(fst_bind);
                                        }
                                    }
                                    if let Some(snd_lbl) = snd {
                                        if rest.contains_var_ref(snd_lbl)
                                            || tail.contains_var_ref(snd_lbl)
                                        {
                                            let snd_bind =
                                                RustStmt::assign(snd_lbl.clone(), param1);
                                            out_stmts.push(snd_bind);
                                        }
                                    }
                                    out_stmts.extend_from_slice(rest.as_ref());
                                    RustExpr::BlockScope(out_stmts, tail)
                                }
                                // NOTE - the only case of LetPattern we ever expect to see at the start of a pair-lambda body is `let (<ident0>, <ident1>) = <head-var>`. We don't mind panicking for the time being to reduce the amount of edge-case support we would otherwise have to write.
                                other => unreachable!(
                                    "expected pair-var capture pattern in lhs, found {other:?}"
                                ),
                            },
                            // NOTE - because we are presumptively a Pair-lambda, anything besides a tuple in a LetPattern statement is a sign we are calling this in the wrong place, or else earlier code-generation steps are broken
                            other => unreachable!(
                                "expected pair-var capture pattern in lhs, found {other:?}"
                            ),
                        }
                    }
                    _ => {
                        // NOTE - if we do not immediately capture the pair using a destructuring pattern, we have no reason to beta-reduce it and so we fall-back to calling our lambda with a pair argument without any specialization.
                        let arg = RustExpr::Tuple(vec![param0, param1]);
                        self.apply(arg, body_info)
                    }
                },
            },
            RustExpr::Control(ctrl) => match ctrl.as_ref() {
                // NOTE - Match is the only case where destructuring can
                RustControl::Match(scrutinee, match_body) => {
                    // NOTE - the panic within this block are mostly watermarks for exotic cases we haven't had to encounter yet, and we will drop any panic if it turns out there is a legitimate case where said branch should be handled gracefully
                    if scrutinee.as_local() != Some(&self.head) {
                        unreachable!(
                            "unexpected outer scrutinee in expansion of pair-lambda (head: {head}): {scrutinee:?}",
                            head = &self.head
                        );
                    }
                    match match_body {
                        RustMatchBody::Irrefutable(cases) => match &cases[..] {
                            [(lhs, rhs)] => match lhs {
                                MatchCaseLHS::Pattern(RustPattern::TupleLiteral(pair)) => {
                                    match &pair[..] {
                                        [fst, snd] => match (fst, snd) {
                                            (
                                                RustPattern::CatchAll(Some(fst_lbl)),
                                                RustPattern::CatchAll(Some(snd_lbl)),
                                            ) => {
                                                let fst_bind =
                                                    RustStmt::assign(fst_lbl.clone(), param0);
                                                let snd_bind =
                                                    RustStmt::assign(snd_lbl.clone(), param1);
                                                match stmts_to_block(Cow::Borrowed(rhs)) {
                                                    Some((block, ret)) => {
                                                        let all_stmts = [fst_bind, snd_bind]
                                                            .into_iter()
                                                            .chain(block.iter().cloned())
                                                            .collect();
                                                        RustExpr::BlockScope(
                                                            all_stmts,
                                                            Box::new(ret.into_owned()),
                                                        )
                                                    }
                                                    None => unreachable!(
                                                        "unexpected short-circuit: {rhs:?}"
                                                    ),
                                                }
                                            }
                                            other => unreachable!(
                                                "expected pair-var capture pattern in lhs, found {other:?}"
                                            ),
                                        },
                                        other => unreachable!("expected 2-tuple, found {other:?}"),
                                    }
                                }
                                other => unreachable!(
                                    "unexpected if-guarded or non-tuple MatchCaseLHS {other:?}"
                                ),
                            },
                            [] => unreachable!("unexpected empty match-block"),
                            other => unreachable!(
                                "unexpected multi-branch RustMatchBody in pair-lambda expansion: {other:?}"
                            ),
                        },
                        other => unreachable!(
                            "unexpected non-irrefutable RustMatchBody in pair-lambda expansion: {other:?}"
                        ),
                    }
                }
                _ => {
                    // NOTE - because this function is intended to specialize pair-lambdas that pair-destructure their head-variable, we fall-bcak to standard `apply` if this expectation is not fulfilled
                    let arg = RustExpr::Tuple(vec![param0, param1]);
                    self.apply(arg, body_info)
                }
            },
            _ => {
                // NOTE - because this function is intended to specialize pair-lambdas that pair-destructure their head-variable, we fall-bcak to standard `apply` if this expectation is not fulfilled
                let arg = RustExpr::Tuple(vec![param0, param1]);
                self.apply(arg, body_info)
            }
        }
    }

    /// Produces a new expression equivalent to the application of a pair-lambda to `(param0, param1)`, using
    /// the specified `body_info` to determine how locally-referenced variables in the lambda body are embedded.
    ///
    /// Produces the expected call `(|..| ..)((param0, param1))` if `self` is determined to be ineligible
    /// for beta-reduction.
    ///
    /// Otherwise, performs beta-reduction to return the raw body of `self` with `(param0, param1)` substituted
    /// in for the (single) head-variable, with specialization for destructuring expressions in the body.
    ///
    /// Infers the correct borrow-or-move strategy for each parameter based on the stored `ClosureKind`.
    ///
    /// # Panics
    ///
    /// Will panic if called on a [`GenLambda`] that is not a pair-lambda.
    pub fn apply_pair(&self, param0: RustExpr, param1: RustExpr, body_info: ExprInfo) -> RustExpr {
        let beta_reducible = self.is_beta_reducible();
        match (self.kind, beta_reducible) {
            (_, false) => {
                let arg = RustExpr::Tuple(vec![param0, param1]);
                self.embed(body_info).call_with([arg])
            }
            (ClosureKind::Transform, true) => self.__apply_pair(param0, param1, body_info),
            (ClosureKind::Predicate, true) => self.__apply_pair(
                RustExpr::borrow_of(param0),
                RustExpr::borrow_of(param1),
                body_info,
            ),
            (ClosureKind::PairBorrowOwned, true) => {
                self.__apply_pair(RustExpr::borrow_of(param0), param1, body_info)
            }
            (ClosureKind::PairOwnedBorrow, true) => {
                self.__apply_pair(param0, RustExpr::borrow_of(param1), body_info)
            }
            (other @ (ClosureKind::ExtractKey | ClosureKind::ExtractKeyRef), true) => {
                unreachable!("unexpected ClosureKind for apply_pair: {other:?}")
            }
        }
    }

    /// Abstraction layer that allows for conditional selection of embed-closure-then-call
    /// and beta-reduction strategies.
    pub fn apply(&self, param: RustExpr, body_info: ExprInfo) -> RustExpr {
        if self.should_beta_reduce(&param) {
            self.beta_reduce(param, body_info)
        } else {
            let raw = self.embed(body_info).call_with([param]);
            // REVIEW - double-check this is the right predicate to apply
            if self.needs_ok() { raw.wrap_try() } else { raw }
        }
    }

    /// Internal heuristic that returns `true` if the application of `self` to `arg` should be handled
    /// via beta-reduction rather than embed-and-call.
    fn should_beta_reduce(&self, _arg: &RustExpr) -> bool {
        // REVIEW - decide on what heuristics, if any, to replace this with
        self.is_beta_reducible()
    }

    pub fn is_beta_reducible(&self) -> bool {
        let __body = self.body.clone();
        *self
            .__beta_reducible
            .get_or_init(move || !embed_expr_nat(__body.as_ref()).has_short_circuit(true))
    }

    /// Indicates whether the body, if it is found to have short-circuiting, needs to be wrapped in `Ok(..)`.
    ///
    /// May return true even when the body does not itself short-circuit, in which case the output should not
    /// mean the caller must wrap the body in `Ok`.
    pub fn needs_ok(&self) -> bool {
        let __body = self.body.clone();
        *self
            .__needs_ok
            .get_or_init(move || embed_expr_nat(__body.as_ref()).needs_ok())
    }

    fn embed(&self, info: ExprInfo) -> RustExpr {
        match self.kind {
            ClosureKind::Predicate | ClosureKind::ExtractKey | ClosureKind::ExtractKeyRef => {
                let expansion = self
                    .kind
                    .shape_body(&self.body, embed_expr(&self.body, info));
                RustExpr::Closure(RustClosure::new_predicate(
                    self.head.clone(),
                    Some(self.head_type.clone().to_rust_type()),
                    if self.needs_ok() {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
            ClosureKind::Transform => {
                let expansion = embed_expr(&self.body, info);
                RustExpr::Closure(RustClosure::new_transform(
                    self.head.clone(),
                    Some(self.head_type.clone().to_rust_type()),
                    if self.needs_ok() {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
            ClosureKind::PairBorrowOwned => {
                let RustType::AnonTuple(args) = self.head_type.clone().to_rust_type() else {
                    panic!("type {:?} does not look like a tuple...", &self.head_type)
                };
                let point_t = {
                    let (fst, snd) = extract_pair(args);
                    RustType::AnonTuple(vec![fst.borrow_immutable_elided(), snd])
                };
                let expansion = embed_expr(&self.body, info);
                RustExpr::Closure(RustClosure::new_transform(
                    self.head.clone(),
                    Some(point_t),
                    if self.needs_ok() {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
            ClosureKind::PairOwnedBorrow => {
                let RustType::AnonTuple(args) = self.head_type.clone().to_rust_type() else {
                    panic!("type {:?} does not look like a tuple...", &self.head_type)
                };
                let point_t = {
                    let (fst, snd) = extract_pair(args);
                    RustType::AnonTuple(vec![fst, snd.borrow_immutable_elided()])
                };
                let expansion = embed_expr(&self.body, info);
                RustExpr::Closure(RustClosure::new_transform(
                    self.head.clone(),
                    Some(point_t),
                    if self.needs_ok() {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
        }
    }
}

#[cfg(test)]
mod genlambda_tests {
    use super::*;

    #[test]
    fn test_lambda_sanity() {
        const TU16: RustType = RustType::Atom(AtomType::Prim(PrimType::U16));
        const TU8: GenType = GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::U8)));
        const GEN_BOOL: GenType = GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::Bool)));
        let lambda = {
            let names = ["totlen", "seq"];
            let body = {
                let x = TypedExpr::Var(GenType::Inline(TU16), "totlen".into());
                let y = TypedExpr::AsU16(Box::new(TypedExpr::Var(
                    TU8,
                    Label::Borrowed("point_count"),
                )));
                TypedExpr::IntRel(GEN_BOOL, IntRel::Gte, Box::new(x), Box::new(y))
            };
            const HEAD_VAR: &str = "tuple_var";
            {
                let types = &[TU16, RustType::vec_of(TU16)];
                let head_type = GenType::from(RustType::AnonTuple(types.to_vec()));
                let body = {
                    let head = TypedExpr::Var(head_type.clone(), Label::Borrowed(HEAD_VAR));
                    let branches = [(
                        TypedPattern::Tuple(
                            head_type.clone(),
                            Iterator::zip(names.into_iter(), types.into_iter())
                                .map(|(pat, typ)| {
                                    TypedPattern::Binding(
                                        GenType::Inline(typ.clone()),
                                        Label::Borrowed(pat),
                                    )
                                })
                                .collect(),
                        ),
                        body,
                    )];
                    TypedExpr::Match(GEN_BOOL, Box::new(head), Vec::from_iter(branches))
                };

                GenLambda::new(
                    Label::Borrowed(HEAD_VAR),
                    head_type,
                    ClosureKind::PairOwnedBorrow,
                    Rc::new(body),
                )
            }
        };

        assert!(lambda.is_beta_reducible());
        assert!(lambda.needs_ok());

        assert_eq!(
            format!(
                "{}",
                lambda
                    .apply_pair(
                        RustExpr::Owned(OwnedRustExpr {
                            expr: Box::new(RustExpr::local("acc")),
                            kind: OwnedKind::Cloned
                        }),
                        RustExpr::local("seq"),
                        ExprInfo::default()
                    )
                    .to_fragment()
            ),
            "{\nlet totlen = acc.clone();\nlet seq = &seq;\ntotlen >= (point_count as u16)\n}"
        );
    }
}

type RustBlock = (Vec<RustStmt>, Option<RustExpr>);

#[derive(Debug, Clone)]
enum GenExpr {
    /// One-to-one lifted `RustExpr` without exposure for further modifications
    Embed(RustExpr),
    /// Construction of a value for an anon-tuple or a locally-defined type
    // TODO - split out RustExpr::Struct from this instead of using RustExpr as a proxy
    TyValCon(RustExpr),
    /// Analogue of `RustExpr::BlockScope`
    BlockScope(Box<GenBlock>),
    /// Value-producing Control expression (e.g. `if`, `match`)
    Control(Box<RustControl<GenBlock>>),
    /// Wrapping a `GenExpr` in an `Ok` value
    ResultOk(Option<Label>, Box<GenExpr>),
    /// Wrapping a `GenExpr` in an `Err` value
    #[expect(dead_code)]
    ResultErr(Box<GenExpr>),
    /// Wrapping a `GenExpr` in a `Some` value
    WrapSome(Box<GenExpr>),
    /// Wrapping a `GenExpr` in `Box::new(..)` - see `RustExpr::wrap_box`.
    WrapBox(Box<GenExpr>),
    /// Applies the `?` operator to a given `GenExpr`
    Try(Box<GenExpr>),
    /// Calls a value-producing thunk directly
    CallThunk(Box<GenThunk>),
}

impl GenExpr {
    fn wrap_ok<Name>(self, qual: Option<Name>) -> GenExpr
    where
        Name: IntoLabel + Clone,
    {
        match self {
            GenExpr::ResultErr(..) => self,
            GenExpr::Try(x) => *x,
            GenExpr::Control(ctrl) => match *ctrl {
                RustControl::Match(head, body) => {
                    let new_body = {
                        match body {
                            RustMatchBody::Irrefutable(cases) => {
                                let mut new_cases = Vec::with_capacity(cases.len());
                                for (lhs, GenBlock { stmts, ret }) in cases {
                                    let new_case = if let Some(expr) = ret {
                                        (
                                            lhs,
                                            GenBlock {
                                                stmts,
                                                ret: Some(expr.wrap_ok(qual.clone())),
                                            },
                                        )
                                    } else {
                                        (lhs, GenBlock { stmts, ret })
                                    };
                                    new_cases.push(new_case)
                                }
                                RustMatchBody::Irrefutable(new_cases)
                            }
                            RustMatchBody::Refutable(cases, catchall) => {
                                let mut new_cases = Vec::with_capacity(cases.len());
                                for (lhs, GenBlock { stmts, ret }) in cases {
                                    let new_case = if let Some(expr) = ret {
                                        (
                                            lhs,
                                            GenBlock {
                                                stmts,
                                                ret: Some(expr.wrap_ok(qual.clone())),
                                            },
                                        )
                                    } else {
                                        (lhs, GenBlock { stmts, ret })
                                    };
                                    new_cases.push(new_case)
                                }
                                RustMatchBody::Refutable(new_cases, catchall)
                            }
                        }
                    };
                    Self::Control(Box::new(RustControl::Match(head, new_body)))
                }
                other => Self::ResultOk(
                    qual.map(Name::into),
                    Box::new(Self::Control(Box::new(other))),
                ),
            },
            other => Self::ResultOk(qual.map(Name::into), Box::new(other)),
        }
    }

    /// Transforms a `GenExpr` that produces a value of type `T` into a `GenExpr` that returns `Option<T>` by enclosing the expression in `Some`.
    ///
    /// For the case of a block-scope expression, this function is applied only to the final value-producing expression, rather than wrapping
    /// the entire block in `Some`.
    ///
    /// Due to the limitations of local analysis, this function is not responsible for ensuring that the return-value in a function/closure body
    /// is always `Option<T>`, as in the case of a block-scope expression containing early-return statements.
    fn wrap_some(mut self) -> GenExpr {
        match self {
            Self::ResultOk(t, inner) => Self::ResultOk(t, Box::new(inner.wrap_some())),
            Self::BlockScope(ref mut block) => {
                // NOTE - we cannot determine whether early-return branches should or should not be `Some`-wrapped, so we do not do anything but wrap the final value.
                block.wrap_some_final_value();
                self
            }
            // TODO - consider whether to distribute `Some` over the branches of a `GenExpr::Control(..)`, for the cases of `RustControl::IfThenElse` and `RustControl::Match`
            this => Self::WrapSome(Box::new(this)),
        }
    }

    /// Mirrors `wrap_some` exactly, but for `Box::new(..)` instead of `Some(..)` - used at a
    /// construction site whose target position is `CompType::RecBox`-wrapped.
    fn wrap_box(self) -> GenExpr {
        match self {
            Self::ResultOk(t, inner) => Self::ResultOk(t, Box::new(inner.wrap_box())),
            Self::BlockScope(mut block) => {
                block.wrap_box_final_value();
                Self::BlockScope(block)
            }
            this => Self::WrapBox(Box::new(this)),
        }
    }

    /// Applies the most natural form of `Try` construction to self.
    ///
    /// If self happens to `ResultOk(.., inner)`, returns `inner`.
    ///
    /// If self is a block-scope expression, this method is recursively applied to the final expression.
    ///
    /// Otherwise, self is directly wrapped in a `Try` expression.
    fn wrap_try(self) -> GenExpr {
        match self {
            Self::ResultOk(_, inner) => *inner,
            Self::BlockScope(block) => {
                let block0 = GenBlock {
                    stmts: block.stmts,
                    ret: block.ret.map(GenExpr::wrap_try),
                };
                Self::BlockScope(Box::new(block0))
            }
            _ => Self::Try(Box::new(self)),
        }
    }

    /// Constructs the most appropriate `GenExpr` for a given nominal match-expression,
    /// namely a block-scope let-pattern destructuring for single-case infallible matches,
    /// or a natural embed of `RustControl::Match` for fallible or branching matches.
    fn embed_match(expr: RustExpr, body: RustMatchBody<GenBlock>) -> Self {
        match body {
            RustMatchBody::Irrefutable(mut cases) if cases.len() == 1 && cases[0].0.is_simple() => {
                // unwrap is safe because we checked cases above
                let Some((MatchCaseLHS::Pattern(pat), mut block)) = cases.pop() else {
                    panic!("bad guard")
                };
                let let_bind = GenStmt::Embed(RustStmt::destructure(pat, expr));
                block.prepend_stmt(let_bind);
                GenExpr::BlockScope(Box::new(block))
            }
            _ => {
                let match_item = RustControl::Match(Box::new(expr), body);
                GenExpr::Control(Box::new(match_item))
            }
        }
    }

    /// Returns `true` if `self` is sufficiently simple to be directly used within the predicate of a control-flow expression like `if <expr> { .. }`.
    ///
    /// Returns `false` if `self` is sufficiently complex that it should be extracted into a local variable assingment instead.
    pub fn is_simple(&self) -> bool {
        match self {
            GenExpr::Embed(r_expr) | GenExpr::TyValCon(r_expr) => !r_expr.is_complex(),

            GenExpr::BlockScope(block) => block.is_simple(),

            GenExpr::WrapSome(g_expr)
            | GenExpr::WrapBox(g_expr)
            | GenExpr::Try(g_expr)
            | GenExpr::ResultOk(_, g_expr)
            | GenExpr::ResultErr(g_expr) => g_expr.is_simple(),

            GenExpr::Control(_) => false,
            GenExpr::CallThunk(_) => false,
        }
    }
}

#[cfg(test)]
mod genexpr_tests {
    use super::rust_ast::ToFragmentExt;
    use super::*;
    use crate::{output::Fragment, precedence::Precedence};

    fn expr_to_fragment(expr: GenExpr) -> Fragment {
        let block = GenBlock::single_expr(expr);
        let (stmts, ret) = block.synthesize();
        assert!(stmts.is_empty());
        let Some(ret) = ret else { unreachable!() };
        ret.to_fragment_precedence(Precedence::TOP)
    }

    #[test]
    /// Behavior regression for [`GenExpr::wrap_some`] that documents the current behavior, specifically the fact that `GenExpr::Control` are non-distrubively wrapped
    /// (i.e. `Some(if <expr> { .. } else { .. })` rather than `(if <expr> { Some(..) } else { Some(..) })`).
    // REVEIW - consider how often this case occurs in practice, and if it is preferable to adjust the logic to make Some-wrapping distributive over certain control-flow expressions
    fn regression_wrap_some_non_distributive_over_control() {
        let if_ctrl: RustControl<GenBlock> = {
            let scrutinee = Box::new(RustExpr::local("x"));
            let then_branch = GenBlock::simple_expr(RustExpr::local("y"));
            let else_branch = GenBlock::simple_expr(RustExpr::local("z"));
            RustControl::If(scrutinee, then_branch, Some(else_branch))
        };

        let match_ctrl: RustControl<GenBlock> = {
            let scrutinee = Box::new(RustExpr::local("x"));
            let true_case = {
                let lhs =
                    MatchCaseLHS::Pattern(RustPattern::PrimLiteral(RustPrimLit::Boolean(true)));
                let rhs = GenBlock::simple_expr(RustExpr::local("y"));
                (lhs, rhs)
            };
            let false_case = {
                let lhs =
                    MatchCaseLHS::Pattern(RustPattern::PrimLiteral(RustPrimLit::Boolean(false)));
                let rhs = GenBlock::simple_expr(RustExpr::local("z"));
                (lhs, rhs)
            };
            RustControl::Match(
                scrutinee,
                RustMatchBody::Irrefutable(vec![true_case, false_case]),
            )
        };
        let if_expr = GenExpr::Control(Box::new(if_ctrl));
        let match_expr = GenExpr::Control(Box::new(match_ctrl));

        let wrapped_if = GenExpr::wrap_some(if_expr.clone());
        let wrapped_match = GenExpr::wrap_some(match_expr.clone());

        let if_oput_manual_wrap = format!("Some({})", expr_to_fragment(if_expr));
        let wrapped_if_oput = format!("{}", expr_to_fragment(wrapped_if));

        assert_eq!(wrapped_if_oput, if_oput_manual_wrap);

        let match_oput_manual_wrap = format!("Some({})", expr_to_fragment(match_expr));
        let wrapped_match_oput = format!("{}", expr_to_fragment(wrapped_match));

        assert_eq!(wrapped_match_oput, match_oput_manual_wrap);
    }
}

/// Abstraction layer between `TypedExpr` (internal AST) and `RustStmt` (external AST)
///
/// `GenStmt` is intended to be a bridge between `TypedExpr` and `RustStmt` that
/// preserves enough type-adjacent information about each expression and binding
/// to perform last-minute mutations of the content that would be much less easy
/// to accomplish on a pure `RustStmt` tree without annotations or introspection
/// rules that are very fragile and difficult to reason about.
#[derive(Clone, Debug)]
enum GenStmt {
    /// Evaluate a `GenExpr` without binding its value locally
    Expr(GenExpr),
    /// One-to-one lifted `RustStmt` without exposure for further modifications
    Embed(RustStmt),
    /// One-time immutable binding of an expression, modeled as `GenBlock`.
    BindOnce(Label, GenBlock),
}

impl GenStmt {
    /// Returns a mutable reference to the `GenBlock` assigned to a sigbind if the name of the binding matches `query`.
    ///
    /// Returns None if the binding-name is anon-match, or if `self` is not a significant binding.
    #[expect(unused)]
    pub fn get_bind_as_mut(&mut self, query: impl AsRef<str>) -> Option<&mut GenBlock> {
        match self {
            GenStmt::BindOnce(lab, rhs) if lab.as_ref() == query.as_ref() => Some(rhs),
            GenStmt::BindOnce(..) | GenStmt::Embed(..) | GenStmt::Expr(..) => None,
        }
    }

    /// Returns the name for a distinguished binding (e.g. [`GenStmt::BindOnce`]), if there is one,
    /// or None if there is not.
    #[expect(unused)]
    pub const fn bind_name(&self) -> Option<&Label> {
        match self {
            GenStmt::BindOnce(lab, ..) => Some(lab),
            GenStmt::Embed(..) => None,
            GenStmt::Expr(..) => None,
        }
    }

    pub fn assign<Name: IntoLabel>(binding: Name, rhs: GenBlock) -> Self {
        GenStmt::BindOnce(binding.into(), rhs)
    }
}

/// Abstraction for thunk constructed directly from a body (`GenBlock`)
#[derive(Debug, Clone)]
struct GenThunk {
    thunk_body: GenBlock,
}

impl GenThunk {
    pub const fn new(thunk_body: GenBlock) -> Self {
        GenThunk { thunk_body }
    }

    pub fn call(self) -> GenExpr {
        GenExpr::CallThunk(Box::new(self))
    }
}

type GenControl = RustControl<GenBlock>;

#[derive(Debug, Clone, Default)]
struct GenBlock {
    stmts: Vec<GenStmt>,
    ret: Option<GenExpr>,
}

impl GenBlock {
    /// Constructs a new, empty `GenBlock`.
    #[expect(dead_code)]
    pub const fn new() -> Self {
        GenBlock {
            stmts: Vec::new(),
            ret: None,
        }
    }

    /// Returns true if the `GenBlock` is empty - i.e. contains no statements and no return value.
    pub const fn is_empty(&self) -> bool {
        self.stmts.is_empty() && self.ret.is_none()
    }

    /// Constructs a `GenBlock` from a possibly-empty list of statements `Vec<GenStmt>` and a possibly-none (implicit) return value `Option<GenExpr>`.
    pub const fn from_parts(stmts: Vec<GenStmt>, ret: Option<GenExpr>) -> Self {
        GenBlock { stmts, ret }
    }

    /// Inserts the single statement `before` at the start of the statements contained in `self`.
    fn prepend_stmt(&mut self, before: GenStmt) {
        // REVIEW - indexing scheme must be resilient to prepend and append...
        let mut stmts = Vec::with_capacity(self.stmts.len() + 1);
        stmts.push(before);
        stmts.append(&mut self.stmts);
        self.stmts = stmts;
    }

    /// Inserts the statements contained in the iterable `preamble`, in order, directly before
    /// the statements contained in `self`.
    fn prepend_stmts(&mut self, preamble: impl IntoIterator<Item = GenStmt>) {
        let stmts =
            Iterator::chain(preamble.into_iter(), self.stmts.drain(..)).collect::<Vec<GenStmt>>();
        self.stmts = stmts;
    }

    /// Performs an in-place transformation of the return value of `self`, wrapping it in `Some`. If there is no explicit return-value,
    /// wraps the implicit return-value of `()` in `Some`.
    pub fn wrap_some_final_value(&mut self) {
        let fallback = || -> Result<_, std::convert::Infallible> {
            Ok(Some(GenExpr::from(RustExpr::UNIT.wrap_some())))
        };
        self.transform_return_value(GenExpr::wrap_some, fallback)
            .unwrap()
    }

    /// Mirrors `wrap_some_final_value` exactly, but for `Box::new(..)` instead of `Some(..)`.
    fn wrap_box_final_value(&mut self) {
        let fallback = || -> Result<_, std::convert::Infallible> {
            Ok(Some(GenExpr::from(RustExpr::UNIT.wrap_box())))
        };
        self.transform_return_value(GenExpr::wrap_box, fallback)
            .unwrap()
    }

    /// Performs an in-place transformation of the return value of `self` using the given function `f`.
    ///
    /// If `self.ret` is `Some(val)`, changes it to `Some(f(val))`.
    ///
    /// If `self.ret` is `None`, calls `fallback`, either storing the `Ok` result in `self.ret` or returning the `Err` it produces.
    fn transform_return_value<E, F, G>(&mut self, f: F, fallback: G) -> Result<(), E>
    where
        F: Fn(GenExpr) -> GenExpr,
        G: FnOnce() -> Result<Option<GenExpr>, E>,
    {
        if let Some(val) = self.ret.take() {
            self.ret.replace(f(val));
        } else {
            self.ret = fallback()?;
        }
        Ok(())
    }

    /// Given a bare `RustStmt`, constructs a `GenBlock` containing that single statement and nothing else.
    pub fn mono_statement(stmt: RustStmt) -> Self {
        GenBlock {
            stmts: vec![GenStmt::Embed(stmt)],
            ret: None,
        }
    }

    /// Constructs a traditional `RustBlock` value from a `GenBlock`, consuming the original in the process.
    pub fn synthesize(self) -> RustBlock {
        let ret = self.ret.map(RustExpr::from);
        if self.stmts.is_empty() {
            (Vec::new(), ret)
        } else {
            let stmts = self.stmts.into_iter().map(RustStmt::from).collect();
            (stmts, ret)
        }
    }

    /// Constructs a `GenBlock` consisting of a single expression, without any preliminary bindings, extra logic, or control statements.
    pub const fn simple_expr(expr: RustExpr) -> Self {
        GenBlock {
            stmts: Vec::new(),
            ret: Some(GenExpr::Embed(expr)),
        }
    }

    /// Constructs a `GenBlock` consisting of a single expression, without any preliminary bindings, extra logic, or control statements.
    pub const fn single_expr(expr: GenExpr) -> Self {
        GenBlock {
            stmts: Vec::new(),
            ret: Some(expr),
        }
    }

    /// Constructs a `GenBlock` of the form `return <expr>`, as a standalone `RustStmt`.
    pub fn explicit_return(expr: RustExpr) -> Self {
        GenBlock {
            stmts: vec![GenStmt::Embed(RustStmt::Return(ReturnKind::Keyword, expr))],
            ret: None,
        }
    }

    pub fn implicit_return(expr: RustExpr) -> Self {
        GenBlock {
            stmts: vec![GenStmt::Embed(RustStmt::Return(ReturnKind::Implicit, expr))],
            ret: None,
        }
    }

    /// Constructs a `GenBlock` without any promotion-eligible bindings, from a sequence of `RustStmt` and a `RustExpr`.
    pub fn lift_block(logic: impl IntoIterator<Item = RustStmt>, ret: RustExpr) -> Self {
        GenBlock {
            stmts: logic.into_iter().map(GenStmt::Embed).collect(),
            ret: Some(GenExpr::Embed(ret)),
        }
    }

    /// Converts a `GenBlock` into a `Vec<RustStmt>` (e.g. for use in `RustControl` constructs)
    /// by mapping the (optional) trailing `RustExpr` into an implicit-return `RustStmt` after
    /// fully manifesting any distinguished bindings.
    ///
    /// Should only be used in contexts where it is known (or strongly assumed) that there are no
    /// modifications that need to be made to the `GenBlock` before manifestation.
    pub fn flatten(self) -> Vec<RustStmt> {
        let (mut stmts, ret) = self.synthesize();
        if stmts.is_empty() {
            match ret {
                None => Vec::new(),
                Some(expr) => vec![RustStmt::Return(ReturnKind::Implicit, expr)],
            }
        } else {
            if let Some(expr) = ret {
                stmts.push(RustStmt::Return(ReturnKind::Implicit, expr));
            }
            stmts
        }
    }

    pub fn is_simple(&self) -> bool {
        self.stmts.is_empty()
            && match &self.ret {
                None => true,
                Some(g_expr) => g_expr.is_simple(),
            }
    }
}

impl GenBlock {
    /// Refactor a GenBlock so that any short-circuiting statements before the implicit-return-value
    /// are caught at the implicit-return site rather than escaping the current function (or closure)
    /// altogether.
    ///
    /// E.g.
    /// ```ignore
    /// fn incorrect() -> Result<bool, E> {
    ///     let x = {
    ///         let y = fallible_operation()?;
    ///         Ok(y)
    ///     };
    ///     match x {
    ///         Ok(_x) => return Ok(true),
    ///         Err(_e) => return Ok(false),
    ///     }
    /// }
    ///
    /// fn correct() -> Result<bool, E> {
    ///     let x = (||
    ///         let y = fallible_operation()?;
    ///         Ok(y)
    ///     )();
    ///     match x {
    ///         Ok(_x) => return Ok(true),
    ///         Err(_e) => return Ok(false),
    ///     }
    /// }
    /// ```
    pub fn local_try(self) -> GenBlock {
        if self.stmts.iter().any(GenStmt::is_short_circuiting) {
            let GenBlock { stmts, ret } = self;
            let thunk_body = GenBlock {
                stmts,
                ret: ret.map(|expr| expr.wrap_ok(Some("PResult"))),
            };
            let ret = GenThunk::new(thunk_body).call().wrap_try();
            GenBlock {
                stmts: Vec::new(),
                ret: Some(ret),
            }
        } else {
            self
        }
    }

    /// Applies a lambda-abstraction to a `GenBlock` so that engine logic isn't affected
    /// by short-circuiting behavior of `?` and `return Err(...)` within the block in question
    ///
    /// Used when the value of `Err` must be inspected (as in `PeekNot` or `Alts`),
    /// rather than externally short-circuited on via `?` (in which case, [`local_try`](Self::local_try) should be used).
    fn abstracted_try(self) -> GenBlock {
        if self.stmts.iter().any(GenStmt::is_short_circuiting) {
            let GenBlock { stmts, ret } = self;
            let thunk_body = GenBlock {
                stmts,
                ret: ret.map(|expr| expr.wrap_ok(Some("PResult"))),
            };
            let ret = GenThunk::new(thunk_body).call();
            GenBlock {
                stmts: Vec::new(),
                ret: Some(ret),
            }
        } else {
            let Some(ret) = self.ret else {
                unreachable!("unexpected: abstracted_try_block called with no return-value to wrap")
            };
            if ret.is_short_circuiting() {
                let thunk_ret = ret.wrap_ok(Some("PResult"));
                let ret = GenThunk::new(GenBlock {
                    stmts: Vec::new(),
                    ret: Some(thunk_ret),
                })
                .call();
                GenBlock {
                    stmts: self.stmts,
                    ret: Some(ret),
                }
            } else {
                // Callers always inspect the result as a `PResult`, even when the block cannot fail
                Self {
                    ret: Some(ret.wrap_ok(Some("PResult"))),
                    ..self
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ProdCtxt<'a> {
    input_varname: &'a Label,
}

impl<'a> ProdCtxt<'a> {
    pub fn parser(self) -> RustExpr {
        RustExpr::local(self.input_varname.clone())
    }
}

/// Trait for converting internally-modelled abstract decoder-logic into the gen-code AST.
pub(crate) trait ToAst {
    /// Correpsonding item in the RustAST grammar model that an item of type `Self` most naturally compiles to.
    type AstElem;

    /// Compiles a decoder-logic directive into raw code-blocks.
    fn to_ast(&self, ctxt: ProdCtxt<'_>) -> Self::AstElem;

    /// Helper heuristic for determining variance/invariance with respect to the input parameter passed in through `ProdCtxt`.
    fn depends_on_input(&self) -> bool;
}

/// Abstraction type use to sub-categorize different Decoders and ensure that the codegen layer
/// is more resilient to changes both upstream (in the Decoder model)
/// and downstream (in the API made available for generated code to use)
#[derive(Clone, Debug)]
enum CaseLogic<ExprT = Expr> {
    Derived(DerivedLogic<ExprT>),
    Engine(EngineLogic<ExprT>),
    Other(OtherLogic<ExprT>),
    Parallel(ParallelLogic<ExprT>),
    Repeat(RepeatLogic<ExprT>),
    Sequential(SequentialLogic<ExprT>),
    Simple(SimpleLogic<ExprT>),
    View(ViewLogic<ExprT>),
}

macro_rules! impl_toast_caselogic {
    ($($t:ident),+) => {
        $(
        impl ToAst for CaseLogic<$t>
        {
            type AstElem = GenBlock;

            /// Produces an RustExpr-valued AST for the given CaseLogic instance.
            ///
            /// The ExprT should have the bare type of the value being parsed (i.e. not Option-wrapped),
            /// but it is implicitly assumed to be contained in a block whose ultimate return value
            /// is `Option<_>`, allowing `return None` and `?` expressions to be used anyway.
            ///
            /// Local bindings and control flow are allowed, as long as an explicit return
            /// or a concrete, consistently-typed return value are used
            fn to_ast(&self, ctxt: ProdCtxt<'_>) -> GenBlock {
                match self {
                    CaseLogic::Derived(d) => d.to_ast(ctxt),
                    CaseLogic::Engine(e) => e.to_ast(ctxt),
                    CaseLogic::Other(o) => o.to_ast(ctxt),
                    CaseLogic::Parallel(p) => p.to_ast(ctxt),
                    CaseLogic::Repeat(r) => r.to_ast(ctxt),
                    CaseLogic::Sequential(sq) => sq.to_ast(ctxt),
                    CaseLogic::Simple(s) => s.to_ast(ctxt),
                    CaseLogic::View(v) => v.to_ast(ctxt),
                }
            }

            fn depends_on_input(&self) -> bool {
                match self {
                    CaseLogic::Derived(d) => d.depends_on_input(),
                    CaseLogic::Engine(e) => e.depends_on_input(),
                    CaseLogic::Other(o) => o.depends_on_input(),
                    CaseLogic::Parallel(p) => p.depends_on_input(),
                    CaseLogic::Repeat(r) => r.depends_on_input(),
                    CaseLogic::Sequential(sq) => sq.depends_on_input(),
                    CaseLogic::Simple(s) => s.depends_on_input(),
                    CaseLogic::View(v) => v.depends_on_input(),
                }
            }
        }
        )+
    };
}

impl_toast_caselogic!(GTExpr);

/// Cases that require no recursion into other case-logic
#[derive(Clone, Debug)]
enum SimpleLogic<ExprT, ViewExprT = TypedViewExpr<GenType>> {
    /// Fails, with the message of its `Format::FailWith`, if any
    Fail(FailMsg),
    ExpectEnd,
    Invoke(usize, Vec<(Label, ExprT)>, Vec<(Label, ViewExprT)>),
    SkipToNextMultiple(usize),
    ByteIn(ByteSet),
    Eval(RustExpr),
    CallDynamic(Label),
    YieldCurrentOffsetAs(NumType),
    SkipRemainder,
    ConstNone,
    PhantomData,
}

impl ToAst for SimpleLogic<GTExpr> {
    type AstElem = GenBlock;

    fn to_ast(&self, ctxt: ProdCtxt<'_>) -> GenBlock {
        match self {
            SimpleLogic::Fail(msg) => {
                GenBlock::explicit_return(model::err_fail(msg, get_trace(&())))
            }
            SimpleLogic::ExpectEnd => GenBlock::simple_expr(model::try_enforce_eos(ctxt.parser())),
            SimpleLogic::PhantomData => GenBlock::simple_expr(model::phantom_data()),
            SimpleLogic::SkipRemainder => {
                GenBlock::simple_expr(model::skip_remainder(ctxt.parser()))
            }
            SimpleLogic::Invoke(ix_dec, args, views) => {
                let fname = format!("Decoder{ix_dec}");
                let call_args = {
                    let base_args = [ctxt.parser()];
                    let dep_args = args
                        .iter()
                        .map(|(_lab, x)| {
                            let Some(t) = x.get_type() else {
                                panic!("unexpected lambda in arg-list of SimpleLogic::Invoke")
                            };
                            if t.to_rust_type().should_borrow_for_arg() {
                                RustExpr::borrow_of(embed_expr_nat(x))
                            } else {
                                embed_expr_owned(x)
                            }
                        })
                        .chain(views.iter().map(|(_lab, x)| embed_view_expr(x)));
                    if args.is_empty() && views.is_empty() {
                        base_args.to_vec()
                    } else {
                        base_args.into_iter().chain(dep_args).collect()
                    }
                };
                let call = RustExpr::local(fname).call_with(call_args);
                GenBlock::simple_expr(call.wrap_try())
            }
            SimpleLogic::CallDynamic(dynf_name) => {
                let call = RustExpr::local(dynf_name.clone()).call_with([ctxt.parser()]);
                GenBlock::simple_expr(call.wrap_try())
            }
            SimpleLogic::SkipToNextMultiple(n) => {
                GenBlock::simple_expr(model::try_skip_align(ctxt.parser(), *n))
            }
            SimpleLogic::YieldCurrentOffsetAs(nt) => match nt {
                NumType::U(MachineUint::U64) => {
                    GenBlock::simple_expr(model::yield_offset_as_u64(ctxt.parser()))
                }
                other => {
                    let call = model::yield_offset_as_u64(ctxt.parser());
                    GenBlock::simple_expr(RustExpr::Operation(RustOp::AsCast(
                        Box::new(call),
                        RustType::from(*other),
                    )))
                }
            },
            SimpleLogic::ByteIn(bs) => {
                let call = ctxt.parser().call_method("read_byte").wrap_try();
                let bc = ByteCriterion::from(bs);
                if bc.is_always_true() {
                    GenBlock::simple_expr(call)
                } else {
                    let b_let = RustStmt::assign("b", call);
                    let cond = bc.as_predicate(RustExpr::local("b"));
                    let b_true = vec![RustStmt::Return(ReturnKind::Implicit, RustExpr::local("b"))];
                    let b_false = vec![RustStmt::Return(
                        ReturnKind::Keyword,
                        RustExpr::err(
                            RustExpr::scoped(["ParseError"], "ExcludedBranch")
                                .call_with([RustExpr::u64lit(get_trace(bs))]),
                        ),
                    )];
                    let logic = RustExpr::Control(Box::new(RustControl::If(
                        Box::new(cond),
                        b_true,
                        Some(b_false),
                    )));
                    GenBlock::lift_block([b_let], logic)
                }
            }
            SimpleLogic::Eval(expr) => GenBlock::simple_expr(expr.clone()),
            SimpleLogic::ConstNone => GenBlock::simple_expr(RustExpr::NONE),
        }
    }

    fn depends_on_input(&self) -> bool {
        match self {
            // true (leaf-nodes)
            SimpleLogic::ExpectEnd => true,
            SimpleLogic::SkipToNextMultiple(..) => true,
            SimpleLogic::ByteIn(..) => true,
            SimpleLogic::YieldCurrentOffsetAs(..) => true,
            SimpleLogic::SkipRemainder => true,
            // true (required for recursive dispatch)
            SimpleLogic::Invoke(..) => true,
            SimpleLogic::CallDynamic(..) => true,
            // false cases
            // NOTE - these cases can be double-checked via the [`ToAst::to_ast`] impl for [`SimpleLogic`]
            SimpleLogic::Fail(_) => false,
            SimpleLogic::Eval(..) => false,
            SimpleLogic::ConstNone => false,
            SimpleLogic::PhantomData => false,
        }
    }
}

#[derive(Clone, Debug)]
enum ViewLogic<ExprT> {
    LetView(Label, Box<CaseLogic<ExprT>>),
    CaptureBytes(RustExpr, RustExpr),
    ReadArray(RustExpr, RustExpr, GTFixedReadKind),
    ReifyView(RustExpr),
}

impl ToAst for ViewLogic<GTExpr> {
    type AstElem = GenBlock;

    fn to_ast(&self, ctxt: ProdCtxt<'_>) -> GenBlock {
        match self {
            ViewLogic::LetView(name, inner_cl) => {
                let bind_view = GenStmt::Embed(RustStmt::assign(
                    name.clone(),
                    model::get_view(ctxt.parser()),
                ));
                let mut inner = inner_cl.to_ast(ctxt);
                inner.prepend_stmt(bind_view);
                inner
            }
            ViewLogic::CaptureBytes(view, len) => GenBlock::simple_expr(model::read_from_view(
                view.clone(),
                len.clone().cast_as_usize(),
            )),
            ViewLogic::ReadArray(view, len, kind) => match kind {
                TypedFixedReadKind::Base(base_kind) => {
                    GenBlock::simple_expr(model::read_array_from_view(
                        view.clone(),
                        len.clone().cast_as_usize(),
                        *base_kind,
                    ))
                }
                // NOTE - the emitted `view.as_read_array::<T>(len)` call (see
                // `model::read_fixed_array_from_view`) only type-checks once `gt`'s RustType
                // actually implements `ReadUnchecked`; that trait-impl is emitted separately
                // (see `codegen/model/traits.rs`).
                TypedFixedReadKind::FixedFormat(gt, _format_ref) => {
                    GenBlock::simple_expr(model::read_fixed_array_from_view(
                        view.clone(),
                        len.clone().cast_as_usize(),
                        gt.to_rust_type(),
                    ))
                }
            },
            ViewLogic::ReifyView(view) => GenBlock::simple_expr(model::reify_view(view.clone())),
        }
    }

    fn depends_on_input(&self) -> bool {
        match self {
            // true - construct view from parser
            ViewLogic::LetView(..) => true,
            // false - only operate on view, not on parser directly
            ViewLogic::CaptureBytes(..) | ViewLogic::ReadArray(..) | ViewLogic::ReifyView(..) => {
                false
            }
        }
    }
}

#[derive(Clone, Debug)]
enum EngineLogic<ExprT> {
    Slice(RustExpr, Box<CaseLogic<ExprT>>),
    Peek(Box<CaseLogic<ExprT>>),
    Bits(Box<CaseLogic<ExprT>>),
    PeekNot(Box<CaseLogic<ExprT>>),
    /// OffsetPeek(BaseAddr, RelOffset, InnerLogic)
    OffsetPeek(RustExpr, RustExpr, Box<CaseLogic<ExprT>>),
}

impl<ExprT> ToAst for EngineLogic<ExprT>
where
    CaseLogic<ExprT>: ToAst<AstElem = GenBlock>,
{
    type AstElem = GenBlock;

    fn to_ast(&self, ctxt: ProdCtxt<'_>) -> GenBlock {
        match self {
            EngineLogic::Slice(sz, cl_inner) => {
                let bind_sz_var = RustStmt::assign(
                    Label::Borrowed(model::SLICE_LEN),
                    sz.clone().cast_as_usize(),
                )
                .into();
                let try_open_slice = RustStmt::Expr(model::try_open_slice(
                    ctxt.parser(),
                    RustExpr::local(model::SLICE_LEN),
                ))
                .into();
                let bind_ret = GenStmt::assign(model::SLICE_RET, cl_inner.to_ast(ctxt).local_try());
                let try_close_slice = RustStmt::Expr(model::try_close_slice(ctxt.parser())).into();
                let stmts = vec![bind_sz_var, try_open_slice, bind_ret, try_close_slice];
                let ret = Some(RustExpr::local(model::SLICE_RET).into());
                GenBlock::from_parts(stmts, ret)
            }
            EngineLogic::Peek(cl_inner) => {
                let start_peek = RustStmt::Expr(model::open_peek(ctxt.parser())).into();
                let bind_ret = GenStmt::assign(model::PEEK_RET, cl_inner.to_ast(ctxt).local_try());
                let try_close_peek = RustStmt::Expr(model::try_close_peek(ctxt.parser())).into();
                let stmts = vec![start_peek, bind_ret, try_close_peek];
                let ret = Some(RustExpr::local(model::PEEK_RET).into());
                GenBlock::from_parts(stmts, ret)
            }
            EngineLogic::OffsetPeek(base_addr, offs, cl_inner) => {
                let bind_tgt_offset_var = RustStmt::assign(
                    model::OFFS_PEEK_TARGET,
                    RustExpr::add(base_addr.clone(), offs.clone()),
                )
                .into();
                let advance_or_seek = RustStmt::assign(
                    model::OFFS_PEEK_DBG_ADV,
                    model::try_seek_to_target(
                        ctxt.parser(),
                        RustExpr::local(model::OFFS_PEEK_TARGET),
                    ),
                )
                .into();
                let bind_ret =
                    GenStmt::assign(model::OFFS_PEEK_RET, cl_inner.to_ast(ctxt).local_try());
                let try_close_peek = RustStmt::Expr(model::try_close_peek(ctxt.parser())).into();
                let stmts = vec![
                    bind_tgt_offset_var,
                    advance_or_seek,
                    bind_ret,
                    try_close_peek,
                ];
                let ret = Some(RustExpr::local(model::OFFS_PEEK_RET).into());
                GenBlock::from_parts(stmts, ret)
            }
            EngineLogic::PeekNot(cl_inner) => {
                let open_peek_not = RustStmt::Expr(model::open_peek_not(ctxt.parser())).into();
                let bind_res =
                    GenStmt::assign(model::PEEK_NOT_RES, cl_inner.to_ast(ctxt).abstracted_try());
                let close_or_fail = GenExpr::Control(Box::new(RustControl::If(
                    Box::new(RustExpr::local(model::PEEK_NOT_RES).call_method("is_err")),
                    GenBlock::simple_expr(model::try_close_peek_not(ctxt.parser())),
                    Some(GenBlock::explicit_return(model::err_bad_peek_not())),
                )));
                let stmts = vec![open_peek_not, bind_res];
                GenBlock::from_parts(stmts, Some(close_or_fail))
            }
            EngineLogic::Bits(cl_inner) => {
                let enter_bits = RustStmt::Expr(model::ent_bits(ctxt.parser())).into();
                let bind_ret = GenStmt::assign(model::BITS_RET, cl_inner.to_ast(ctxt).local_try());
                let escape_bits =
                    RustStmt::assign(model::BITS_NREAD, model::esc_bits(ctxt.parser())).into();
                let stmts = vec![enter_bits, bind_ret, escape_bits];
                let ret = Some(RustExpr::local(model::BITS_RET).into());
                GenBlock::from_parts(stmts, ret)
            }
        }
    }

    fn depends_on_input(&self) -> bool {
        // NOTE - 'Engine' logic inherently itneracts with the parse-engine, so all cases return true, but we don't want silent drift so we match on the current variants explicitly
        match self {
            EngineLogic::Slice(..)
            | EngineLogic::Peek(..)
            | EngineLogic::Bits(..)
            | EngineLogic::PeekNot(..)
            | EngineLogic::OffsetPeek(..) => true,
        }
    }
}

/// Cases where a constant block of logic is repeated (0 or more times)
#[derive(Clone, Debug)]
enum RepeatLogic<ExprT> {
    /// Evaluates a matchtree and continues if it is matched
    Repeat0ContinueOnMatch(MatchTree, Box<CaseLogic<ExprT>>),
    /// evaluates a matchtree and breaks if it is matched
    Repeat1BreakOnMatch(MatchTree, Box<CaseLogic<ExprT>>),
    /// repeats a specific number of times
    ExactCount(Box<RustExpr>, Box<CaseLogic<ExprT>>),
    /// Repeats between N and M times
    BetweenCounts(
        MatchTree, // MatchTree, constructed so that the matching index is how many unprocessed repetitions are still available in the current LL(k) window
        RepeatRange, // N..=M
        Box<CaseLogic<ExprT>>,
    ),
    /// Repetition stops after a predicate for 'terminal element' is satisfied
    ConditionTerminal(Box<GenLambda>, Box<CaseLogic<ExprT>>),
    /// Repetition stops after a predicate for 'complete sequence' is satisfied (post-append)
    ConditionComplete(Box<GenLambda>, Box<CaseLogic<ExprT>>),
    /// Lifts an Expr to a sequence of parameters to apply to a format, once per element
    ForEach(Box<RustExpr>, Label, Box<CaseLogic<ExprT>>),
    /// Fused logic for a left-fold that is updated on each repeat, and contributes to the condition for termination
    AccumUntil(
        Box<GenLambda>, // termination predicate ((Acc, [T]) -> Bool)
        Box<GenLambda>, // update function ((Acc, T) -> Acc)
        Typed<Box<RustExpr>>,
        Typed<Box<CaseLogic<ExprT>>>,
    ),
}

impl<ExprT> ToAst for RepeatLogic<ExprT>
where
    CaseLogic<ExprT>: ToAst<AstElem = GenBlock>,
{
    type AstElem = GenBlock;

    fn to_ast(&self, ctxt: ProdCtxt<'_>) -> GenBlock {
        match self {
            RepeatLogic::Repeat0ContinueOnMatch(continue_tree, elt) => {
                let mut stmts = Vec::new();
                stmts.push(model::let_mut_vec_new(model::R0COM_ACCUM).into());

                let ctrl = {
                    let tree_index_expr = invoke_matchtree(continue_tree, ctxt);
                    let bind_ix = RustStmt::assign(model::MATCH_BRANCH_IX, tree_index_expr).into();
                    let cond = model::eq0(RustExpr::local(model::MATCH_BRANCH_IX));
                    let b_continue = {
                        let bind_elem = GenStmt::assign(model::R0COM_ELEM, elt.to_ast(ctxt));
                        let push_elem = model::vec_push(
                            RustExpr::local(model::R0COM_ACCUM),
                            RustExpr::local(model::R0COM_ELEM),
                        );
                        GenBlock::from_parts(vec![bind_elem], Some(push_elem.into()))
                    };
                    let escape_clause =
                        GenControl::If(Box::new(cond), b_continue, Some(GenControl::Break.into()));
                    GenControl::While(
                        Box::new(model::gt0(model::rem_bytes(ctxt.parser()))),
                        GenBlock::from_parts(vec![bind_ix], Some(escape_clause.into())),
                    )
                };
                stmts.push(ctrl.into());
                GenBlock::from_parts(stmts, Some(RustExpr::local(model::R0COM_ACCUM).into()))
            }
            RepeatLogic::Repeat1BreakOnMatch(break_tree, elt) => {
                let mut stmts = Vec::new();

                stmts.push(model::let_mut_vec_new(model::R1BOM_ACCUM).into());
                let ctrl = {
                    let tree_index_expr = invoke_matchtree(break_tree, ctxt);
                    let bind_ix = RustStmt::assign(model::MATCH_BRANCH_IX, tree_index_expr).into();
                    let cond = model::eq0(RustExpr::local(model::MATCH_BRANCH_IX));
                    let b_continue = {
                        let bind_elem = GenStmt::assign(model::R1BOM_ELEM, elt.to_ast(ctxt));
                        let push_elem = model::vec_push(
                            RustExpr::local(model::R1BOM_ACCUM),
                            RustExpr::local(model::R1BOM_ELEM),
                        );
                        GenBlock::from_parts(vec![bind_elem], Some(push_elem.into()))
                    };
                    let b_stop = GenControl::If(
                        Box::new(RustExpr::local(model::R1BOM_ACCUM).vec_is_empty()),
                        GenBlock::explicit_return(model::err_too_few()),
                        Some(GenControl::Break.into()),
                    )
                    .into();
                    let escape_clause = GenControl::If(Box::new(cond), b_stop, Some(b_continue));
                    GenControl::While(
                        Box::new(model::gt0(model::rem_bytes(ctxt.parser()))),
                        GenBlock::from_parts(vec![bind_ix], Some(escape_clause.into())),
                    )
                };
                stmts.push(ctrl.into());
                GenBlock::from_parts(stmts, Some(RustExpr::local(model::R1BOM_ACCUM).into()))
            }
            RepeatLogic::BetweenCounts(reps_left_tree, range, elt) => {
                let mut stmts = Vec::new();

                stmts.push(model::let_mut_vec_new(model::BETWEEN_ACCUM).into());
                let ctrl = {
                    let bind_reps_left = {
                        let reps_left = invoke_matchtree(reps_left_tree, ctxt);
                        RustStmt::assign(model::BETWEEN_REPS_LEFT, reps_left).into()
                    };
                    let cond = {
                        let out_of_reps = model::eq0(RustExpr::local(model::BETWEEN_REPS_LEFT));
                        let len_expr = RustExpr::local(model::BETWEEN_ACCUM).vec_len();
                        let min_expr = RustExpr::num_lit(range.min());
                        let max_expr = RustExpr::num_lit(range.max());
                        model::repeat_between_finished(out_of_reps, len_expr, min_expr, max_expr)
                    };
                    let b_continue = {
                        let bind_elem = GenStmt::assign(model::BETWEEN_ELEM, elt.to_ast(ctxt));
                        let push_elem = model::vec_push(
                            RustExpr::local(model::BETWEEN_ACCUM),
                            RustExpr::local(model::BETWEEN_ELEM),
                        );
                        GenBlock::from_parts(vec![bind_elem], Some(push_elem.into()))
                    };
                    let b_stop = GenControl::Break.into();
                    let escape_clause = GenControl::If(Box::new(cond), b_stop, Some(b_continue));
                    GenControl::While(
                        Box::new(model::gt0(model::rem_bytes(ctxt.parser()))),
                        GenBlock::from_parts(vec![bind_reps_left], Some(escape_clause.into())),
                    )
                };
                stmts.push(ctrl.into());
                GenBlock::from_parts(stmts, Some(RustExpr::local(model::BETWEEN_ACCUM).into()))
            }
            RepeatLogic::ForEach(seq, lbl, inner) => {
                let mut stmts = Vec::new();

                stmts.push(model::let_mut_vec_new(model::FOREACH_ACCUM).into());

                let ctrl = {
                    let body = GenBlock::from_parts(
                        vec![GenStmt::assign(model::FOREACH_ELEM, inner.to_ast(ctxt))],
                        Some(
                            model::vec_push(
                                RustExpr::local(model::FOREACH_ACCUM),
                                RustExpr::local(model::FOREACH_ELEM),
                            )
                            .into(),
                        ),
                    );
                    GenControl::ForIter(lbl.clone(), seq.clone(), body)
                };
                stmts.push(ctrl.into());

                GenBlock::from_parts(stmts, Some(RustExpr::local(model::FOREACH_ACCUM).into()))
            }
            RepeatLogic::ExactCount(expr_n, elt) => {
                let mut stmts = Vec::new();

                stmts.push(model::let_mut_vec_new(model::EXACT_ACCUM).into());

                let ctrl = {
                    let body = GenBlock::from_parts(
                        vec![GenStmt::assign(model::EXACT_ELEM, elt.to_ast(ctxt))],
                        Some(
                            model::vec_push(
                                RustExpr::local(model::EXACT_ACCUM),
                                RustExpr::local(model::EXACT_ELEM),
                            )
                            .into(),
                        ),
                    );
                    GenControl::ForRange0(Label::from("_"), expr_n.clone(), body)
                };
                stmts.push(ctrl.into());
                GenBlock::from_parts(stmts, Some(RustExpr::local(model::EXACT_ACCUM).into()))
            }
            RepeatLogic::ConditionTerminal(pred_last, elt) => {
                let mut stmts = Vec::new();
                stmts.push(model::let_mut_vec_new(model::UNTIL_LAST_ACCUM).into());
                let ctrl = {
                    let elt_bind = GenStmt::assign(model::UNTIL_LAST_ELEM, elt.to_ast(ctxt));
                    let stop_if_done = {
                        let done_cond = pred_last.beta_reduce(
                            RustExpr::borrow_of(RustExpr::local(model::UNTIL_LAST_ELEM)),
                            ExprInfo::default(),
                        );
                        let b_terminal = GenBlock::from_parts(
                            vec![
                                model::vec_push(
                                    RustExpr::local(model::UNTIL_LAST_ACCUM),
                                    RustExpr::local(model::UNTIL_LAST_ELEM),
                                )
                                .into(),
                            ],
                            Some(GenControl::Break.into()),
                        );
                        let b_else = GenBlock::simple_expr(model::vec_push(
                            RustExpr::local(model::UNTIL_LAST_ACCUM),
                            RustExpr::local(model::UNTIL_LAST_ELEM),
                        ));
                        model::simplifying_if(done_cond, b_terminal, Some(b_else))
                    };

                    GenControl::Loop(GenBlock::from_parts(vec![elt_bind], Some(stop_if_done)))
                };
                stmts.push(ctrl.into());
                GenBlock::from_parts(stmts, Some(RustExpr::local(model::UNTIL_LAST_ACCUM).into()))
            }
            RepeatLogic::ConditionComplete(pred_full, elt) => {
                let mut stmts = Vec::new();
                stmts.push(model::let_mut_vec_new(model::UNTIL_SEQ_ACCUM).into());
                let ctrl = {
                    let elt_bind = GenStmt::assign(model::UNTIL_SEQ_ELEM, elt.to_ast(ctxt));
                    let elt_push = model::vec_push(
                        RustExpr::local(model::UNTIL_SEQ_ACCUM),
                        RustExpr::local(model::UNTIL_SEQ_ELEM),
                    )
                    .into();
                    let stop_if_done = {
                        let predicate = pred_full.apply(
                            RustExpr::borrow_of(RustExpr::local(model::UNTIL_SEQ_ACCUM)),
                            ExprInfo::default(),
                        );
                        model::simplifying_if(predicate, GenControl::Break.into(), None)
                    };
                    GenControl::Loop(GenBlock::from_parts(
                        vec![elt_bind, elt_push],
                        Some(stop_if_done),
                    ))
                };
                stmts.push(ctrl.into());
                GenBlock::from_parts(stmts, Some(RustExpr::local(model::UNTIL_SEQ_ACCUM).into()))
            }
            RepeatLogic::AccumUntil(f_stop, f_update, (init, acc_type), (elt, elt_type)) => {
                let mut stmts = Vec::new();

                let seq_type = match f_stop.head_type.to_rust_type() {
                    RustType::AnonTuple(ts) => ts[1].clone(),
                    other => unreachable!(
                        "bad type for AccumUntil termination-predicate head-var: {other:?}"
                    ),
                };
                stmts.push(model::let_mut_sig_vec_new(model::UNFOLD_SEQ, seq_type).into());
                // REVIEW - is there ever a case where we need to add a signature with acc_type?
                stmts.push(RustStmt::assign_mut(model::UNFOLD_ACC, (**init).clone()).into());

                let ctrl = {
                    let break_if_done = {
                        let predicate_done = f_stop.apply_pair(
                            RustExpr::owned(
                                RustExpr::local(model::UNFOLD_ACC),
                                acc_type.to_rust_type(),
                            ),
                            RustExpr::local(model::UNFOLD_SEQ),
                            ExprInfo::default(),
                        );
                        model::simplifying_if(predicate_done, GenControl::Break.into(), None).into()
                    };
                    let bind_elt = GenStmt::assign(model::UNFOLD_ELEM, elt.to_ast(ctxt));

                    let update_acc = {
                        let new_acc = f_update.apply_pair(
                            RustExpr::local(model::UNFOLD_ACC),
                            RustExpr::local(model::UNFOLD_ELEM).owned(elt_type.to_rust_type()),
                            ExprInfo::default(),
                        );
                        RustStmt::Reassign(Label::Borrowed(model::UNFOLD_ACC), new_acc).into()
                    };
                    let push_elt = model::vec_push(
                        RustExpr::local(model::UNFOLD_SEQ),
                        RustExpr::local(model::UNFOLD_ELEM),
                    );
                    GenControl::Loop(GenBlock::from_parts(
                        vec![break_if_done, bind_elt, update_acc],
                        Some(push_elt.into()),
                    ))
                };
                stmts.push(ctrl.into());
                GenBlock::from_parts(
                    stmts,
                    Some(
                        RustExpr::Tuple(vec![
                            RustExpr::local(model::UNFOLD_ACC),
                            RustExpr::local(model::UNFOLD_SEQ),
                        ])
                        .into(),
                    ),
                )
            }
        }
    }

    fn depends_on_input(&self) -> bool {
        match self {
            // tree-based repeats can only terminate based on input-conditions, so they are always dependent on input
            RepeatLogic::Repeat0ContinueOnMatch(..) | RepeatLogic::Repeat1BreakOnMatch(..) => true,
            RepeatLogic::BetweenCounts(..) => true,
            // speculatively true but actually depend on the inner argument
            RepeatLogic::ExactCount(.., inner)
            | RepeatLogic::ForEach(.., inner)
            | RepeatLogic::ConditionTerminal(.., inner)
            | RepeatLogic::ConditionComplete(.., inner)
            | RepeatLogic::AccumUntil(.., (inner, _)) => inner.depends_on_input(),
        }
    }
}

/// Cases that apply other case-logic in sequence to an incrementally updated input
#[derive(Clone, Debug)]
enum SequentialLogic<ExprT> {
    AccumTuple {
        constructor: Option<Constructor>,
        elements: Vec<CaseLogic<ExprT>>,
    },
    AccumSeq {
        /// When `true`, use a fixed-sized array-literal instead of a `Vec`
        as_array: bool,
        elements: Vec<CaseLogic<ExprT>>,
    },
}

impl<ExprT> ToAst for SequentialLogic<ExprT>
where
    CaseLogic<ExprT>: ToAst<AstElem = GenBlock>,
{
    type AstElem = GenBlock;

    fn to_ast(&self, ctxt: ProdCtxt<'_>) -> GenBlock {
        match self {
            SequentialLogic::AccumSeq { as_array, elements } => {
                if elements.is_empty() {
                    return if *as_array {
                        GenBlock::simple_expr(RustExpr::ARR_NIL)
                    } else {
                        GenBlock::simple_expr(RustExpr::VEC_NIL)
                    };
                }

                let mk_name = {
                    use model::ACCUM_SEQ_PREFIX;
                    move |ix| Label::Owned(format!("{ACCUM_SEQ_PREFIX}{ix}"))
                };
                // REVIEW - consider whether there might be cases in which we would have to to add `.local_try()` to `cl.to_ast(ctxt)`
                let blocks = elements.iter().map(|cl| cl.to_ast(ctxt)).collect();
                let (stmts, terms) = model::accum_seq_terms(blocks, mk_name);

                let ret = Some(GenExpr::Embed(if *as_array {
                    RustExpr::ArrayLit(terms)
                } else {
                    RustExpr::Macro(RustMacro::Vec(VecExpr::List(terms)))
                }));

                GenBlock { stmts, ret }
            }
            SequentialLogic::AccumTuple {
                constructor,
                elements,
            } => {
                if elements.is_empty() {
                    return if let Some(con) = constructor {
                        GenExpr::TyValCon(RustExpr::Struct(
                            con.clone(),
                            StructExpr::Tuple(Vec::new()),
                        ))
                        .into()
                    } else {
                        GenBlock::simple_expr(RustExpr::UNIT)
                    };
                }

                let mk_name = {
                    use model::ACCUM_TUP_PREFIX;
                    move |ix| Label::Owned(format!("{ACCUM_TUP_PREFIX}{ix}"))
                };

                // REVIEW - do we need `.local_try()` here?
                let blocks = elements.iter().map(|elt_cl| elt_cl.to_ast(ctxt)).collect();
                let (stmts, terms) = model::accum_seq_terms(blocks, mk_name);

                if let Some(con) = constructor {
                    // FIXME - In addition to local rule-interpretation for each tuple positional, we also want to selectively box the elements, either at site-of-binding or in the struct expr
                    GenBlock::from_parts(
                        stmts,
                        Some(GenExpr::TyValCon(RustExpr::Struct(
                            con.clone(),
                            StructExpr::Tuple(terms),
                        ))),
                    )
                } else {
                    // FIXME - In addition to local rule-interpretation for each tuple positional, we also want to selectively box the elements, either at site-of-binding or in the struct expr
                    GenBlock::from_parts(stmts, Some(GenExpr::TyValCon(RustExpr::Tuple(terms))))
                }
            }
        }
    }

    fn depends_on_input(&self) -> bool {
        match self {
            Self::AccumTuple { elements, .. } | Self::AccumSeq { elements, .. } => {
                elements.iter().any(ToAst::depends_on_input)
            }
        }
    }
}

/// Catch-all for hard-to-classify cases
#[derive(Clone, Debug)]
enum OtherLogic<ExprT> {
    Descend(MatchTree, Vec<CaseLogic<ExprT>>),
    ExprMatch(
        RustExpr,
        Vec<(MatchCaseLHS, CaseLogic<ExprT>)>,
        Refutability,
    ),
    LetFormat(Box<CaseLogic<ExprT>>, Label, Box<CaseLogic<ExprT>>),
    MonadSeq(Box<CaseLogic<ExprT>>, Box<CaseLogic<ExprT>>),
    Hint(StyleHint, Box<CaseLogic<ExprT>>),
}

impl<ExprT> ToAst for OtherLogic<ExprT>
where
    CaseLogic<ExprT>: ToAst<AstElem = GenBlock>,
{
    type AstElem = GenBlock;

    fn to_ast(&self, ctxt: ProdCtxt<'_>) -> GenBlock {
        match self {
            OtherLogic::Descend(tree, cases) => {
                let branches = cases
                    .iter()
                    .enumerate()
                    .map(|(ix, case)| (model::match_case_usize(ix), case.to_ast(ctxt)))
                    .collect();
                let bind = GenStmt::Embed(RustStmt::assign(
                    model::DESCEND_IX,
                    invoke_matchtree(tree, ctxt),
                ));
                let ctrl = {
                    GenControl::Match(
                        Box::new(RustExpr::local(model::DESCEND_IX)),
                        RustMatchBody::Refutable(
                            branches,
                            RustCatchAll::ReturnErrorValue {
                                value: Box::new(model::err_fallthrough(get_trace(&(
                                    tree,
                                    "fallthrough",
                                )))),
                            },
                        ),
                    )
                };
                GenBlock::from_parts(vec![bind], Some(GenExpr::Control(Box::new(ctrl))))
            }
            OtherLogic::ExprMatch(expr, cases, ck) => {
                let branches = cases
                    .iter()
                    .map(|(lhs, logic)| (lhs.clone(), logic.to_ast(ctxt)))
                    .collect();

                let match_body = match ck {
                    Refutability::Refutable | Refutability::Indeterminate => {
                        RustMatchBody::Refutable(
                            branches,
                            RustCatchAll::PanicUnreachable {
                                message: Label::from("ExprMatch refuted: "),
                            },
                        )
                    }
                    Refutability::Irrefutable => RustMatchBody::Irrefutable(branches),
                };
                let match_expr = GenExpr::embed_match(expr.clone(), match_body);
                GenBlock::single_expr(match_expr)
            }
            OtherLogic::LetFormat(prior, name, inner) => {
                let prior_block = prior.to_ast(ctxt);
                if prior_block.is_empty() {
                    unreachable!(
                        "let binding `{name}` has empty rhs; there may be an exposed phantom in definition"
                    );
                }
                let mut inner_block = inner.to_ast(ctxt);
                inner_block.prepend_stmt(GenStmt::assign(name.clone(), prior_block));
                inner_block
            }
            OtherLogic::MonadSeq(prior, inner) => {
                let prior_block = prior.to_ast(ctxt);
                let mut inner_block = inner.to_ast(ctxt);

                // REVIEW - handle empty-blocks from SimpleLogic::PhantomData (phantom)
                if !prior_block.is_empty() {
                    // REVIEW - is there a better construction we can use instead of this?
                    let prior_stmt = GenStmt::Expr(GenExpr::BlockScope(Box::new(prior_block)));
                    inner_block.prepend_stmt(prior_stmt);
                }
                inner_block
            }
            OtherLogic::Hint(_hint, inner) => {
                let inner_block = inner.to_ast(ctxt);
                match _hint {
                    // REVIEW - do we want to perform any local modifications?
                    StyleHint::Record { .. } => inner_block,
                    StyleHint::AsciiStr | StyleHint::AsciiChar | StyleHint::UTF8Str => inner_block,
                    StyleHint::Common(CommonOp::EndianParse(_kind_endian)) => {
                        // REVIEW - do we want to swap-in particular endian parses instead?
                        inner_block
                    }
                }
            }
        }
    }

    fn depends_on_input(&self) -> bool {
        match self {
            OtherLogic::Descend(..) => true,
            OtherLogic::ExprMatch(_, items, _) => items.iter().any(|(_, cl)| cl.depends_on_input()),
            OtherLogic::LetFormat(lhs, _, rhs) | OtherLogic::MonadSeq(lhs, rhs) => {
                lhs.depends_on_input() || rhs.depends_on_input()
            }
            OtherLogic::Hint(.., inner) => inner.depends_on_input(),
        }
    }
}

/// Cases that require processing of multiple cases in parallel (on the same input-state)
#[derive(Clone, Debug)]
enum ParallelLogic<ExprT> {
    Alts(Vec<CaseLogic<ExprT>>),
}

impl<ExprT> ToAst for ParallelLogic<ExprT>
where
    CaseLogic<ExprT>: ToAst<AstElem = GenBlock>,
{
    type AstElem = GenBlock;

    fn to_ast(&self, ctxt: ProdCtxt<'_>) -> GenBlock {
        match self {
            ParallelLogic::Alts(alts) => {
                let l = alts.len();
                assert_ne!(
                    l, 0,
                    "ParallelLogic::Alts found with empty list of parse-alternations"
                );

                let mut stmts = Vec::with_capacity(2 * l - 1);
                let mut last_ctrl = None;

                {
                    let start_alternation = model::start_alt(ctxt.parser()).into();
                    stmts.push(start_alternation);
                }

                for (ix, branch_cl) in alts.iter().enumerate() {
                    let n_left = (l - 1) - ix;
                    let on_match = |ret_expr: RustExpr| match n_left {
                        0 => GenBlock::implicit_return(ret_expr),
                        1.. => GenBlock::explicit_return(ret_expr),
                    };
                    let on_err = match n_left {
                        0 => GenBlock::implicit_return(RustExpr::ResultErr(Box::new(
                            RustExpr::local(model::ALT_ERR_BIND),
                        ))),
                        1 => GenBlock::mono_statement(RustStmt::Expr(model::try_next_alt(
                            ctxt.parser(),
                            true,
                        ))),
                        2.. => GenBlock::mono_statement(RustStmt::Expr(model::try_next_alt(
                            ctxt.parser(),
                            false,
                        ))),
                    };
                    let branch_result = branch_cl.to_ast(ctxt).abstracted_try();
                    let bind_res = GenStmt::assign(model::ALT_RES, branch_result);
                    let ctrl = RustControl::Match(
                        Box::new(RustExpr::local(model::ALT_RES)),
                        RustMatchBody::Irrefutable(vec![
                            (
                                model::match_case_ok_bind(model::ALT_OK_BIND),
                                on_match(RustExpr::local("inner").wrap_ok(Some("PResult"))),
                            ),
                            (model::match_case_err_bind(model::ALT_ERR_BIND), on_err),
                        ]),
                    );
                    if let Some(expr) = last_ctrl.replace(GenExpr::Control(Box::new(ctrl))) {
                        stmts.push(GenStmt::Expr(expr));
                    }
                    stmts.push(bind_res);
                }
                GenBlock::from_parts(stmts, last_ctrl).local_try()
            }
        }
    }

    fn depends_on_input(&self) -> bool {
        // NOTE - vacuously true but we don't want to unwittingly break things by hard-coding in `true` verbatim
        matches!(self, ParallelLogic::Alts(..))
    }
}

/// Cases that recurse into other case-logic only once
#[derive(Clone, Debug)]
enum DerivedLogic<ExprT> {
    WrapSome(Box<CaseLogic<ExprT>>),
    /// Wraps the constructed value of `inner` in `Box::new(..)` - used at a construction site
    /// whose target position is `CompType::RecBox`-wrapped (a self/mutually-recursive reference
    /// closing a cycle). Mirrors `WrapSome` exactly.
    WrapBox(Box<CaseLogic<ExprT>>),
    VariantOf(Constructor, Box<CaseLogic<ExprT>>),
    UnitVariantOf(Constructor, Box<CaseLogic<ExprT>>),
    MapOf(Box<GenLambda>, Box<CaseLogic<ExprT>>),
    Let(Label, Box<RustExpr>, Box<CaseLogic<ExprT>>),
    Dynamic(DynamicLogic<ExprT>, Box<CaseLogic<ExprT>>),
    // FIXME[epic=with-err] - handle severity appropriately
    Where(Box<GenLambda>, Severity, Box<CaseLogic<ExprT>>),
    Maybe(Box<RustExpr>, Box<CaseLogic<ExprT>>),
    DecodeBytes(Box<RustExpr>, Box<CaseLogic<ExprT>>),
    ParseView(Box<RustExpr>, Box<CaseLogic<ExprT>>),
    Permit(Box<CaseLogic<ExprT>>, Box<RustExpr>),
    #[cfg(feature = "format_enforce")]
    Enforce(Box<CaseLogic<ExprT>>),
    CountedSkipTo(NumType, Box<CaseLogic<ExprT>>),
}

impl ToAst for DerivedLogic<GTExpr> {
    type AstElem = GenBlock;

    fn to_ast(&self, ctxt: ProdCtxt<'_>) -> GenBlock {
        match self {
            DerivedLogic::Dynamic(dyn_logic, inner_cl) => {
                let mut block = inner_cl.to_ast(ctxt);
                block.prepend_stmt(GenStmt::Embed(dyn_logic.to_ast(ctxt)));
                block
            }
            DerivedLogic::DecodeBytes(bytes_expr, inner_cl) => {
                // boilerplate for creating a parser from the value-level buffer
                let bind_parser_obj = GenStmt::Embed(model::let_mut_parser_new(
                    model::DECODE_BUF_PARSER_OBJ,
                    bytes_expr.clone().vec_as_slice(),
                ));
                let bind_ref_mut_parser = GenStmt::Embed(RustStmt::assign(
                    model::DECODE_BUF_PARSER_REF,
                    RustExpr::BorrowMut(Box::new(RustExpr::local(model::DECODE_BUF_PARSER_OBJ))),
                ));

                /*
                 * Instantiate the appropriately modified ProdCtxt for parsing from the value-level buffer,
                 * and perform the actual parsing within that context
                 */
                let bytes_ctxt = ProdCtxt {
                    input_varname: &Cow::Borrowed(model::DECODE_BUF_PARSER_REF),
                };

                let mut inner_block = inner_cl.to_ast(bytes_ctxt);
                inner_block.prepend_stmts([bind_parser_obj, bind_ref_mut_parser]);
                inner_block
            }
            DerivedLogic::ParseView(view, inner_cl) => {
                // boilerplate for creating a parser from the view
                let bind_parser_obj = GenStmt::Embed(model::let_mut_parser_from(
                    model::PARSE_VIEW_PARSER_OBJ,
                    (**view).clone(),
                ));
                let bind_ref_mut_parser = GenStmt::Embed(RustStmt::assign(
                    model::PARSE_VIEW_PARSER_REF,
                    RustExpr::BorrowMut(Box::new(RustExpr::local(model::PARSE_VIEW_PARSER_OBJ))),
                ));

                /*
                 * Instantiate the appropriately modified ProdCtxt for parsing from the View,
                 * and perform the actual parsing within that context
                 */
                let bytes_ctxt = ProdCtxt {
                    input_varname: &Cow::Borrowed(model::PARSE_VIEW_PARSER_REF),
                };
                let mut inner_block = inner_cl.to_ast(bytes_ctxt);

                inner_block.prepend_stmts([bind_parser_obj, bind_ref_mut_parser]);
                inner_block
            }
            DerivedLogic::Maybe(is_present, inner_cl) => {
                let mut if_true = inner_cl.to_ast(ctxt);
                match if_true.ret {
                    None => unreachable!(
                        "UNEXPECTED: inner logic of Format::Maybe context does not have return-value"
                    ),
                    Some(expr) => if_true.ret = Some(expr.wrap_some()),
                }
                let if_false = GenBlock::simple_expr(RustExpr::local("None"));
                let ctrl = model::simplifying_if((**is_present).clone(), if_true, Some(if_false));
                GenBlock::single_expr(ctrl)
            }
            DerivedLogic::CountedSkipTo(count_type, inner_cl) => {
                let inner_block = inner_cl.to_ast(ctxt);
                let attempt = GenStmt::assign(model::SKIP_RES, inner_block.abstracted_try());

                let dispatch = {
                    let on_ok = {
                        let teardown = GenStmt::Embed(model::let_close_scan(
                            model::SKIP_COUNT,
                            *count_type,
                            ctxt.parser(),
                            get_trace(&model::SKIP_COUNT),
                        ));
                        let yield_result = GenStmt::Embed(RustStmt::Return(
                            ReturnKind::Keyword,
                            RustExpr::local_tuple([model::SKIP_COUNT, model::SKIP_OK_BIND])
                                .wrap_ok(Some("PResult")),
                        ));
                        GenBlock::from_parts(vec![teardown, yield_result], None)
                    };
                    let on_err = {
                        let reset =
                            GenStmt::Embed(RustStmt::Expr(model::try_retry_scan(ctxt.parser())));
                        GenBlock::from_parts(vec![reset], None)
                    };
                    RustControl::Match(
                        Box::new(RustExpr::local(model::SKIP_RES)),
                        RustMatchBody::Irrefutable(
                            [
                                (model::match_case_ok_bind(model::SKIP_OK_BIND), on_ok),
                                (model::match_case_err_bind(model::SKIP_ERR_BIND), on_err),
                            ]
                            .to_vec(),
                        ),
                    )
                };
                let loop_body = GenBlock::from_parts(
                    vec![attempt, GenStmt::Expr(GenExpr::Control(Box::new(dispatch)))],
                    None,
                );
                let setup = GenStmt::Embed(RustStmt::Expr(model::open_scan(ctxt.parser())));
                let ctrl = GenStmt::Expr(GenExpr::Control(Box::new(RustControl::Loop(loop_body))));
                GenBlock::from_parts(vec![setup, ctrl], None).local_try()
            }
            DerivedLogic::Permit(inner, expr) => {
                let rhs = inner.to_ast(ctxt).abstracted_try();
                let bind_res = GenStmt::assign(model::PERMIT_BIND, rhs);
                let if_ok = GenBlock::simple_expr(RustExpr::local(model::PERMIT_BIND));
                let if_err = {
                    let handle_err = model::permit_err_fallback_value(
                        (&**expr).clone(),
                        RustExpr::local(model::PERMIT_ERR),
                    );
                    GenBlock::simple_expr(handle_err)
                };
                let ctrl = GenExpr::Control(Box::new(RustControl::Match(
                    Box::new(RustExpr::local(model::PERMIT_BIND)),
                    RustMatchBody::Irrefutable(
                        [
                            (model::match_case_ok_bind(model::PERMIT_BIND), if_ok),
                            (model::match_case_err_bind(model::PERMIT_ERR), if_err),
                        ]
                        .to_vec(),
                    ),
                )));
                let block = GenBlock::from_parts(vec![bind_res], Some(ctrl));
                block
            }
            #[cfg(feature = "format_enforce")]
            DerivedLogic::Enforce(inner) => {
                // FIXME[epic=permit-enforce] - because soft-errors are logged transiently without any value-level record that they were encountered, we do not yet have any way of handling Enforce in generated code
                let ret = inner.to_ast(ctxt);
                ret
            }
            DerivedLogic::VariantOf(constr, inner) => {
                let bind_inner = GenStmt::assign(model::VARIANT_INNER, inner.to_ast(ctxt));
                let ret = GenExpr::TyValCon(RustExpr::Struct(
                    constr.clone(),
                    StructExpr::Tuple(vec![RustExpr::local(model::VARIANT_INNER)]),
                ));
                GenBlock::from_parts(vec![bind_inner], Some(ret))
            }
            DerivedLogic::WrapSome(inner) => {
                let mut inner_block = inner.to_ast(ctxt);
                if let Some(ret) = inner_block.ret.take() {
                    inner_block.ret.replace(ret.wrap_some());
                } else {
                    unreachable!(
                        "WrapSome called on non-value-producing GenBlock: {inner_block:?}"
                    );
                };
                inner_block
            }
            DerivedLogic::WrapBox(inner) => {
                let mut inner_block = inner.to_ast(ctxt);
                if let Some(ret) = inner_block.ret.take() {
                    inner_block.ret.replace(ret.wrap_box());
                } else {
                    unreachable!("WrapBox called on non-value-producing GenBlock: {inner_block:?}");
                };
                inner_block
            }
            DerivedLogic::UnitVariantOf(constr, inner) => {
                let inner_block = inner.to_ast(ctxt);
                if inner_block.stmts.last().is_some_and(|s| {
                    matches!(s, GenStmt::Embed(RustStmt::Return(ReturnKind::Keyword, _)))
                }) {
                    debug_assert!(
                        inner_block.ret.is_none(),
                        "explicit return precedes implicitly returned value in block-scope expression"
                    );
                    // NOTE - if the last statement is an explicit return, pass-through as-is because there is no variant to construct
                    // REVIEW - are all such cases (if any exist) properly considered here?
                    inner_block
                } else {
                    match RustStmt::assign_and_forget(RustExpr::from(inner_block)) {
                        Some(inner) => GenBlock::lift_block(
                            [inner],
                            RustExpr::Struct(constr.clone(), StructExpr::Empty),
                        ),
                        None => GenBlock::simple_expr(RustExpr::Struct(
                            constr.clone(),
                            StructExpr::Empty,
                        )),
                    }
                }
            }
            DerivedLogic::MapOf(f, inner) => {
                // REVIEW - consider whether there are any issues with shadowing that could occur here
                let varname = f.get_head_var();
                let assign_inner = GenStmt::assign(varname.clone(), inner.to_ast(ctxt));
                // REVIEW - consider repackaging this GenBlock as GenExpr::BlockScope and returning that as a single-expression block
                GenBlock::from_parts(
                    vec![assign_inner],
                    Some(GenExpr::Embed(f.apply(
                        RustExpr::local(varname.clone()),
                        ExprInfo::default(),
                    ))),
                )
            }
            DerivedLogic::Where(f, severity, inner) => {
                let assign_inner = GenStmt::assign(model::WHERE_INNER, inner.to_ast(ctxt));
                let is_valid = f.apply(RustExpr::local(model::WHERE_INNER), ExprInfo::default());
                let bind_cond = GenStmt::Embed(RustStmt::assign(model::WHERE_CHECK, is_valid));
                let ctrl = {
                    let b_valid = GenBlock::simple_expr(RustExpr::local(model::WHERE_INNER));
                    let trace = get_trace(&());
                    let b_invalid = match severity {
                        Severity::Require => {
                            GenBlock::explicit_return(model::err_where_unsatisfied(trace))
                        }
                        Severity::Expect => {
                            let handle_err = model::permit_err_fallback_value(
                                RustExpr::local(model::WHERE_INNER),
                                model::err_where_unsatisfied(trace),
                            );
                            GenBlock::simple_expr(handle_err)
                        }
                    };
                    GenControl::If(
                        Box::new(RustExpr::local(model::WHERE_CHECK)),
                        b_valid,
                        Some(b_invalid),
                    )
                };
                let stmts = vec![assign_inner, bind_cond];
                GenBlock::from_parts(stmts, Some(GenExpr::Control(Box::new(ctrl))))
            }
            DerivedLogic::Let(name, expr, inner) => {
                let mut inner_block = inner.to_ast(ctxt);
                inner_block.prepend_stmt(GenStmt::Embed(RustStmt::assign(
                    name.clone(),
                    (**expr).clone(),
                )));
                inner_block
            }
        }
    }

    fn depends_on_input(&self) -> bool {
        match self {
            // false cases - ignore ctxt and read from value-level data-stream
            DerivedLogic::DecodeBytes(..) | DerivedLogic::ParseView(..) => false,
            // advances the parser between attempts even when `inner` reads no input
            DerivedLogic::CountedSkipTo(..) => true,
            // inductive cases
            DerivedLogic::Maybe(_, inner)
            | DerivedLogic::Where(.., inner)
            | DerivedLogic::Let(.., inner)
            | DerivedLogic::MapOf(_, inner)
            | DerivedLogic::WrapSome(inner)
            | DerivedLogic::WrapBox(inner)
            | DerivedLogic::VariantOf(_, inner)
            | DerivedLogic::UnitVariantOf(_, inner) => inner.depends_on_input(),
            DerivedLogic::Dynamic(dynamic, inner) => {
                dynamic.depends_on_input() || inner.depends_on_input()
            }
            #[cfg(feature = "format_enforce")]
            DerivedLogic::Enforce(inner) => inner.depends_on_input(),
            DerivedLogic::Permit(inner, _) => inner.depends_on_input(),
        }
    }
}

#[derive(Clone, Debug)]
enum DynamicLogic<ExprT> {
    Huffman(Label, ExprT, Option<ExprT>),
}

impl ToAst for DynamicLogic<GTExpr> {
    type AstElem = RustStmt;

    fn to_ast(&self, _: ProdCtxt<'_>) -> Self::AstElem {
        match self {
            DynamicLogic::Huffman(lbl, code_lengths, opt_values_expr) => {
                let rhs = {
                    let lengths = embed_expr_owned(code_lengths);
                    let opt_values = opt_values_expr.as_ref().map(embed_expr_owned);
                    model::parse_huffman(lengths, opt_values)
                };
                RustStmt::Let(Mut::Immutable, lbl.clone(), None, rhs)
            }
        }
    }

    fn depends_on_input(&self) -> bool {
        // NOTE - this is fine because to_ast doesn't capture ctxt and so there can never be any silent divergence
        false
    }
}

// ANCHOR[epic=main-fn] - `generate_code` function
/// Generates Rust code for a given `top_format` that is treated as the entry-point into a
/// format-module `module`. Any formats within `module` that are inaccessible via exploration
/// of `top_format` may be omitted from the resulting code-output.
pub fn generate_code(module: &FormatModule, top_format: &Format) -> impl ToFragment + use<> {
    let mut items = Vec::new();

    let Generator {
        sourcemap,
        mut elaborator,
    } = Generator::compile(module, top_format);
    let mut table = elaborator.codegen.name_gen.manifest_renaming_table();
    // Set of identifiers we have picked as bespoke names for decoder functions based on the type they are parsing (rather than sequentially enumerated)
    let mut fn_renames = BTreeSet::<Label>::new();
    let type_context = &elaborator.codegen.defined_types[..];
    let src_context = rust_ast::analysis::SourceContext::from(type_context);
    let mut type_decls = Vec::from_iter(elaborator.codegen.defined_types.iter().map(|type_decl| {
        elaborator
            .codegen
            .name_gen
            .rev_map
            .get_key_value(type_decl)
            .unwrap()
    }));
    type_decls.sort_by_key(|(_, (ix, _))| ix);
    // a committed reservation aliased to an identical decl (see `NameGen::commit_reservation`)
    // leaves a duplicate slot in `defined_types` that resolves to the same `rev_map` entry
    type_decls.dedup_by_key(|(_, (ix, _))| *ix);
    const HEAP_STRATEGY: HeapStrategy =
        HeapStrategy::new().variant_cutoff(128)
        // .absolute_cutoff(128)
        ;
    let catalog = catalog::make_index(&type_decls, &sourcemap.decoder_skels);

    let type_parse_info = model::traits::object_api::TypeParseInfo {
        catalog: &catalog,
        decoders: &sourcemap.decoder_skels,
    };

    let fixed_format_info = model::traits::smallsorts::FixedFormatInfo {
        module,
        targets: &elaborator.codegen.fixed_format_defs,
        t_formats: &elaborator.t_formats,
        defined_types: type_context,
    };
    // Tracks which `defined_types` indices already have a `ReadUnchecked` impl emitted, so that a
    // `SpineElem::Indirect` target reachable from more than one array (directly, or recursively
    // through a `Record` field -- see `ReadUnchecked::generate_impls_for`) only gets one impl in
    // the final output.
    let mut read_unchecked_emitted = BTreeSet::<usize>::new();

    // SECTION - type-declaration generation loop
    for (type_decl, (ix, path)) in type_decls.into_iter() {
        let name = elaborator
            .codegen
            .name_gen
            .ctxt
            .find_name_for(path)
            .expect("no name found");
        let traits = if type_decl.def.copy_hint(&src_context) {
            // Derive `Copy` if we can statically infer the definition to be compatible with `Copy`
            // TODO - it might be possible to track which LocalDef items have already been marked Copy, but even that isn't perfect if the def follows its first reference
            TraitSet::DebugCopy
        } else {
            TraitSet::DebugClone
        };
        let it = RustItem::pub_decl_with_traits(
            RustDecl::TypeDef(name.clone(), type_decl.clone()),
            traits,
        );
        let comments = {
            let mut tmp = Vec::new();
            let sz_comment = format!(
                "expected size: {}",
                rust_ast::analysis::MemSize::size_hint(type_decl, &src_context)
            );
            tmp.push(sz_comment);
            let outcome = HeapOptimize::heap_hint(type_decl, HEAP_STRATEGY, &src_context);
            if !outcome.0.is_noop() {
                let heap_comment = format!("heap outcome ({HEAP_STRATEGY:?}): {outcome:?}");
                tmp.push(heap_comment);
            }
            let trait_comment = match catalog.get(*ix) {
                None => unreachable!("missing key in catalog: {ix}"),
                Some(dec_ixs) => match dec_ixs.len() {
                    0 => format!("trait-orphaned: no decoder functions provided"),
                    1 => {
                        // TODO - decide on a better scheme but this should work for testing purposes
                        items.extend(RustItem::from_decls(RustDecl::trait_blocks(
                            model::traits::object_api::CommonObject::generate_impls(
                                Box::new(RustType::Atom(AtomType::TypeRef(LocalType::LocalDef(
                                    *ix,
                                    name.clone(),
                                    type_decl.lt_param().map(|lt| {
                                        Box::new(UseParams::from_lt(RustLt::Named(lt.clone())))
                                    }),
                                )))),
                                type_parse_info,
                            ),
                        )));
                        format!(
                            "trait-ready: unique decoder function (d#{})",
                            dec_ixs.as_ref()[0]
                        )
                    }
                    n => format!(
                        "trait-unready: multiple ({n}) decoders exist (d#{:?})",
                        dec_ixs
                    ),
                },
            };
            tmp.push(trait_comment);
            if let Some(format_ref) = elaborator.codegen.fixed_format_defs.get(*ix) {
                let decls = model::traits::impl_standalone_read_unchecked(
                    Box::new(RustType::Atom(AtomType::TypeRef(LocalType::LocalDef(
                        *ix,
                        name.clone(),
                        type_decl
                            .lt_param()
                            .map(|lt| Box::new(UseParams::from_lt(RustLt::Named(lt.clone())))),
                    )))),
                    fixed_format_info,
                );
                // `decls` may include impls for other types reached via a nested
                // `SpineElem::Indirect` (see `ReadUnchecked::generate_impls_for`); dedupe by the
                // `defined_types` index each impl is `on_type`'d for, since the same dependency
                // may be reached from more than one array (directly, or through more than one
                // `Record` field) across separate iterations of this loop.
                let mut n_emitted = 0usize;
                for decl in decls {
                    let target_ix = match &decl {
                        RustDecl::TraitImpl(imp) => imp.on_type.as_decl_index(),
                        _ => None,
                    };
                    if target_ix.is_none_or(|t_ix| read_unchecked_emitted.insert(t_ix)) {
                        items.push(RustItem::from_decl(decl));
                        n_emitted += 1;
                    }
                }
                tmp.push(format!(
                    "fixed-format: emits {n_emitted} `ReadUnchecked` impl(s) (format level {})",
                    format_ref.get_level()
                ));
            }
            tmp
        };
        items.push(it.with_comment(comments));
    }
    // !SECTION

    // SECTION - decoder-function generation loop
    for (ix, ref mut decoder_fn) in sourcemap.decoder_skels.into_iter().enumerate() {
        decoder_fn.rebind(&table);
        if let Some(name) = &decoder_fn.adhoc_name {
            let replacement_name = Label::from(format!(
                "Decoder_{}",
                rust_ast::ident::sanitize_label(name, false)
            ));
            // If the ideal name already exists, prevent it from being reused
            if fn_renames.contains(&replacement_name) {
                let _ = decoder_fn.adhoc_name.take();
            } else {
                fn_renames.insert(replacement_name.clone());
                table.insert(decoder_fname(decoder_fn.ixlabel), replacement_name);
            }
        };
        let func = decoder_fn.to_ast(ProdCtxt::default());
        items.push(RustItem::from_decl(RustDecl::Function(func)).with_comment([format!("d#{ix}")]));
    }
    // !SECTION

    let mut content = RustProgram::from_iter(items);
    content.add_import(RustImport {
        path: vec!["doodle".into(), "prelude".into()],
        uses: RustImportItems::Wildcard,
    });
    // content.add_import(RustImport {
    //     path: vec!["doodle".into(), "alt".into(), "prelude".into()],
    //     uses: RustImportItems::Wildcard,
    // });
    content.add_import(RustImport {
        path: vec!["doodle".into()],
        uses: RustImportItems::Singleton(Label::Borrowed("try_sub")),
    });
    for attr_string in [
        "unused_imports",
        "non_camel_case_types",
        "non_snake_case",
        "dead_code",
        // `ReadUnchecked::read_unchecked` impls (see `model::traits::smallsorts`) call other
        // `unsafe fn`s (e.g. `U16Be::read_unchecked`) without wrapping each call in its own
        // `unsafe {}` block, relying on pre-2024-edition semantics where an `unsafe fn` body is
        // itself an implicit unsafe block -- same as `smallsorts` (edition 2021) itself does.
        "unsafe_op_in_unsafe_fn",
    ]
    .into_iter()
    {
        content.add_module_attr(ModuleAttr::Allow(AllowAttr::from(Label::from(attr_string))));
    }
    content.add_module_attr(ModuleAttr::RustFmtSkip);
    content.add_submodule(RustSubmodule::new("codegen_tests"));
    content.add_submodule(RustSubmodule::new_pub("api_helper"));
    content.rebind(&table);
    content.resolve(&src_context);
    content
}

/// Template-name production function for the default, pre-replacement-pass string to use for a Decoder-Function based on a unique IxLabel.
fn decoder_fname(ixlabel: IxLabel) -> Label {
    Label::from(format!("Decoder{}", ixlabel.to_usize()))
}

#[derive(Clone, Debug)]
pub struct DecoderFn<ExprT> {
    /// If the return-type for the decoder happens to be a locally-defiend ad-hoc type, stores the raw identifier for said ad-hoc type.
    adhoc_name: Option<Label>,
    /// Unique index-based identifier fragment as the canonical identifier before ad-hoc name cribbing or rebinding passes.
    ixlabel: IxLabel,
    /// Semi-abstract parse-logic translated from the corresponding `TypedDecoder`.
    logic: CaseLogic<ExprT>,
    /// Possibly-none list of arguments, beyond the parse-object (`&mut Parser<'_>`), that the decoder depends on (for value-dependent or view-dependent formats).
    extra_args: Option<Vec<(Label, GenType)>>,
    /// RustType of the return-object (what `PResult` ends up being parametrized with).
    ret_type: RustType,
}

impl<ExprT> ToAst for DecoderFn<ExprT>
where
    CaseLogic<ExprT>: ToAst<AstElem = GenBlock>,
    ExprT: std::fmt::Debug,
{
    type AstElem = RustFn;

    fn to_ast(&self, _ctxt: ProdCtxt<'_>) -> RustFn {
        let name = decoder_fname(self.ixlabel);

        // properly capture associated lifetimes of extra arguments
        let mut arg_lt = None;
        for (_, t) in self.extra_args.iter().flatten() {
            // specialize over views only, to avoid deep recursion - we mostly will not see explicit lt-params in any dependency-argument RustType other than `RustType::ViewObject`
            match t {
                // if any of the dep-args are a view-object with an associated lifetime, capture that lifetime and store it in `arg_lt`
                GenType::Inline(RustType::ViewObject(lt)) => {
                    // NOTE - only named lifetimes are declarable; `'static` and `'_` need no parameter
                    if let Some(ident) = lt.as_named() {
                        let _ = arg_lt.insert(ident);
                        break;
                    }
                }
                _ => continue,
            }
        }

        let this_lt = self.ret_type.lt_param().or(arg_lt);
        let params = this_lt.map(|lt| DefParams::from_lt(lt.clone()));
        let input_varname = if self.depends_on_input() {
            "input"
        } else {
            "_input"
        };
        let sig = {
            let args = {
                let arg0 = {
                    let ty = model::parser_param_type(this_lt);
                    (input_varname.into(), ty)
                };
                if let Some(ref args) = self.extra_args {
                    Iterator::chain(
                        std::iter::once(arg0),
                        args.iter().map(|(lab, gt)| {
                            (
                                lab.clone(),
                                RustType::selective_borrow(None, Mut::Immutable, gt.to_rust_type()),
                            )
                        }),
                    )
                    .collect()
                } else {
                    [arg0].to_vec()
                }
            };
            FnSig::new(
                args,
                Some(Box::new(RustType::result_of(
                    self.ret_type.clone(),
                    RustType::imported("ParseError"),
                ))),
            )
        };
        let ctxt = ProdCtxt {
            input_varname: &Label::from(input_varname),
        };
        // NOTE - this is the last place we can modify the GenBlock before it is manifested as pure RustAST constructs
        let self_block = self.logic.to_ast(ctxt);

        let (stmts, ret) = self_block.synthesize();
        let body = if let Some(ret) = ret {
            Iterator::chain(
                stmts.into_iter(),
                std::iter::once(RustStmt::Return(
                    ReturnKind::Implicit,
                    ret.wrap_ok(Some("PResult")),
                )),
            )
            .collect()
        } else {
            stmts
        };

        RustFn::new(name, params, sig, body)
    }

    fn depends_on_input(&self) -> bool {
        self.logic.depends_on_input()
    }
}

#[derive(Clone, Debug)]
pub struct SourceMap<ExprT> {
    pub(crate) decoder_skels: Vec<DecoderFn<ExprT>>,
}

impl<TypeRep> SourceMap<TypeRep> {
    pub const fn new() -> SourceMap<TypeRep> {
        SourceMap {
            decoder_skels: Vec::new(),
        }
    }
}

pub struct Generator<'a> {
    pub(crate) elaborator: Elaborator<'a>,
    pub(crate) sourcemap: SourceMap<GTExpr>,
}

impl<'a> Generator<'a> {
    pub fn compile(module: &'a FormatModule, top_format: &Format) -> Self {
        let tc = TypeChecker::infer_module(module, top_format)
            .unwrap_or_else(|err| panic!("Failed to infer module-wide type annotations: {err}"));
        let mut cgen = Self {
            elaborator: Elaborator::new(module, tc, CodeGen::new()),
            sourcemap: SourceMap::new(),
        };
        let elab = &mut cgen.elaborator;

        let (top, extra) = elab.elaborate_module(module, top_format);
        let prog =
            GTCompiler::compile_program(module, &top, &extra).expect("failed to compile program");
        for (ix, (dec_ext, t)) in prog.decoders.iter().enumerate() {
            let dec_fn = {
                let dec = dec_ext.get_dec();
                let args = dec_ext.get_args();
                let dec_gt = dec.get_type();
                let adhoc_name =
                    dec_gt.and_then(|t| t.try_as_adhoc().map(|(_, name, _)| name.clone()));
                let cl = elab.codegen.translate(dec);
                DecoderFn {
                    adhoc_name,
                    ixlabel: IxLabel::from(ix),
                    logic: cl,
                    extra_args: args.clone(),
                    ret_type: t.to_rust_type(),
                }
            };
            cgen.sourcemap.decoder_skels.push(dec_fn);
        }

        cgen
    }
}

pub struct Elaborator<'a> {
    module: &'a FormatModule,
    next_index: usize,
    t_formats: StableMap<usize, LevelCell<GenType>, BTree>,
    tc: TypeChecker,
    codegen: CodeGen,
}

impl<'a> Elaborator<'a> {
    /// Increment the current `next_index` by 1 and return its un-incremented value.
    pub fn get_and_increment_index(&mut self) -> usize {
        let ret = self.next_index;
        self.next_index += 1;
        ret
    }

    /// Increment the current `next_index` by 1.
    pub fn increment_index(&mut self) {
        self.next_index += 1;
    }

    /// Return the current `tree_index` without mutation.
    pub fn get_index(&self) -> usize {
        self.next_index
    }

    fn elaborate_dynamic_format(&mut self, dynf: &DynFormat) -> TypedDynFormat<GenType> {
        match dynf {
            DynFormat::Huffman(code_lengths, opt_values_expr) => {
                // for dynf itself
                self.increment_index();
                let t_codes = self.elaborate_expr(code_lengths);
                // for the element-type of code_lengths
                self.increment_index();

                let boxed_t_values_expr = opt_values_expr.as_ref().map(|values_expr| {
                    let t_values = self.elaborate_expr(values_expr);
                    // for the element-type of opt_values_expr
                    self.increment_index();
                    Box::new(t_values)
                });
                GTDynFormat::Huffman(Box::new(t_codes), boxed_t_values_expr)
            }
        }
    }

    fn elaborate_view_format(&mut self, view_format: &ViewFormat) -> TypedViewFormat<GenType> {
        match view_format {
            ViewFormat::CaptureBytes(len) => {
                // for view_format itself
                self.increment_index();
                let t_len = self.elaborate_expr(len);
                TypedViewFormat::CaptureBytes(Box::new(t_len))
            }
            ViewFormat::ReadArray(len, kind) => {
                self.increment_index();
                let t_len = self.elaborate_expr(len);
                let t_kind = self.elaborate_kind(kind);
                TypedViewFormat::ReadArray(Box::new(t_len), t_kind)
            }
            ViewFormat::ReifyView => {
                self.increment_index();
                TypedViewFormat::ReifyView
            }
        }
    }

    fn elaborate_kind(&mut self, kind: &FixedReadKind) -> GTFixedReadKind {
        match kind {
            FixedReadKind::Base(base_kind) => TypedFixedReadKind::Base(*base_kind),
            FixedReadKind::FixedFormat(format_ref) => {
                let level = format_ref.get_level();
                // Mirrors `Format::ItemVar`'s handling of `t_inner` (below, in
                // `elaborate_format`): the referenced format is only ever a zero-arg,
                // zero-view top-level definition -- `record_fmt::analyze_fixed_shape` forbids
                // anything but a flat record of primitive fields, which rules out formats that
                // take parameters -- so unlike `ItemVar` there is no argument/view scope to
                // elaborate here, only the level's own (memoized) body.
                //
                // NOTE - this reserves no `next_index`/uvar slot of its own (unlike
                // `ItemVar`'s `newvar`), matching `typecheck::infer_var_view_format`'s
                // `FixedFormat` arm, which likewise consumes none beyond what
                // `infer_var_format_level` lazily assigns to `level`'s own body on first
                // reference. Consistency between the two lazy, level-keyed caches
                // (`TypeChecker::level_vars` there, `Elaborator::t_formats` here) is what keeps
                // this index-alignment-free.
                self.codegen
                    .name_gen
                    .ctxt
                    .push_atom(NameAtom::Explicit(Label::from(
                        self.module.get_name(level).to_string(),
                    )));
                let t_inner = if let Some(cell) = self.t_formats.get(&level) {
                    Rc::clone(cell.get().expect(
                        "FixedFormat-referenced format referenced while its body is still being elaborated",
                    ))
                } else {
                    let fmt = self.module.get_format(level);
                    let tmp = self.elaborate_format(fmt, &TypedDynScope::Empty);
                    let ret = Rc::new(tmp);
                    self.t_formats
                        .insert(level, LevelCell::resolved(ret.clone()));
                    ret
                };
                self.codegen.name_gen.ctxt.escape();
                let gt = t_inner.get_type().unwrap_or_else(|| {
                    unreachable!(
                        "FixedFormat-referenced format `{}` has no type",
                        self.module.get_name(level),
                    )
                });
                // Record the (defined_types-index -> FormatRef) association so that later,
                // trait-impl generation (`model::traits::smallsorts::ReadUnchecked`) can recover
                // the exact per-field primitive-read sequence via `record_fmt::analyze_fixed_shape`,
                // rather than trying (and failing) to reconstruct it from the RustType alone.
                if let Some((ix, ..)) = gt.try_as_adhoc() {
                    self.codegen.register_fixed_format_target(ix, *format_ref);
                }
                TypedFixedReadKind::FixedFormat(gt.into_owned(), *format_ref)
            }
        }
    }

    fn elaborate_pattern(&mut self, pat: &Pattern) -> TypedPattern<GenType> {
        let index = self.get_and_increment_index();

        match pat {
            Pattern::Binding(name) => {
                let gt = self.get_gt_from_index(index);
                GTPattern::Binding(gt, name.clone())
            }
            Pattern::Wildcard => GTPattern::Wildcard(self.get_gt_from_index(index)),
            Pattern::Bool(b) => GTPattern::Bool(*b),
            Pattern::U8(n) => GTPattern::U8(*n),
            Pattern::U16(n) => GTPattern::U16(*n),
            Pattern::U32(n) => GTPattern::U32(*n),
            Pattern::U64(n) => GTPattern::U64(*n),
            Pattern::Int(bounds) => {
                let gt = self.get_gt_from_index(index);
                GTPattern::Int(gt, *bounds)
            }
            Pattern::ZConst(z) => {
                let gt = self.get_gt_from_index(index);
                GTPattern::ZConst(gt, z.clone())
            }
            Pattern::ZRange(zb) => {
                let gt = self.get_gt_from_index(index);
                GTPattern::ZRange(gt, zb.clone())
            }
            Pattern::Char(c) => GTPattern::Char(*c),
            Pattern::Tuple(elts) => {
                let mut t_elts = Vec::with_capacity(elts.len());
                for elt in elts {
                    let t_elt = self.elaborate_pattern(elt);
                    t_elts.push(t_elt);
                }
                let gt = self.get_gt_from_index(index);
                GTPattern::Tuple(gt, t_elts)
            }
            Pattern::Variant(name, inner) => {
                let t_inner = self.elaborate_pattern(inner);
                let gt = self.get_gt_from_index(index);
                GTPattern::Variant(gt, name.clone(), Box::new(t_inner))
            }
            Pattern::Seq(elts) => {
                // for type of element
                self.increment_index();
                let mut t_elts = Vec::with_capacity(elts.len());
                for elt in elts {
                    let t_elt = self.elaborate_pattern(elt);
                    t_elts.push(t_elt);
                }
                let gt = self.get_gt_from_index(index);
                GTPattern::Seq(gt, t_elts)
            }
            Pattern::Option(opt) => {
                let t_pat = if let Some(pat) = opt.as_ref() {
                    Some(Box::new(self.elaborate_pattern(pat)))
                } else {
                    self.increment_index();
                    None
                };
                let gt = self.get_gt_from_index(index);
                GTPattern::Option(gt, t_pat)
            }
        }
    }

    pub fn new(module: &'a FormatModule, tc: TypeChecker, codegen: CodeGen) -> Self {
        Self {
            module,
            next_index: 0,
            t_formats: Default::default(),
            tc,
            codegen,
        }
    }

    fn elaborate_format_union(
        &mut self,
        branches: &[Format],
        dyn_scope: &TypedDynScope<'_>,
        is_det: bool,
    ) -> GTFormat {
        let index = self.get_and_increment_index();
        let gt = self.get_gt_from_index(index);

        let mut t_branches = Vec::with_capacity(branches.len());
        for branch in branches.iter() {
            match branch {
                Format::Variant(name, inner) => {
                    self.codegen
                        .name_gen
                        .ctxt
                        .push_atom(NameAtom::Variant(name.clone()));
                    let t_inner = self.elaborate_format(inner, dyn_scope);
                    self.codegen.name_gen.ctxt.escape();
                    if t_inner.get_type().is_none() {
                        continue;
                    }
                    let t_branch =
                        TypedFormat::Variant(gt.clone(), name.clone(), Box::new(t_inner));
                    t_branches.push(t_branch);
                }
                _ => {
                    let t_branch = self.elaborate_format(branch, dyn_scope);
                    t_branches.push(t_branch);
                }
            }
        }

        if is_det {
            TypedFormat::Union(gt, t_branches)
        } else {
            TypedFormat::UnionNondet(gt, t_branches)
        }
    }

    fn elaborate_format(&mut self, format: &Format, dyn_scope: &TypedDynScope<'_>) -> GTFormat {
        match format {
            Format::ItemVar(level, args, views) => {
                self.codegen
                    .name_gen
                    .ctxt
                    .push_atom(NameAtom::Explicit(Label::from(
                        self.module.get_name(*level).to_string(),
                    )));
                let index = self.get_and_increment_index();
                let fm_args = &self.module.args[*level];

                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let mut t_args = Vec::with_capacity(args.len());
                for ((lbl, ty), arg) in Iterator::zip(fm_args.iter(), args.iter()) {
                    let t_arg = self.elaborate_expr(arg);
                    t_args.push((lbl.clone(), t_arg));
                    self.force_unify_against_valuetype(ty);
                }
                self.codegen.name_gen.ctxt.escape();

                // TODO[epic=view-dependent-formats] - figure out what needs to be done here, beyond a simple clone
                let fm_views = &self.module.views[*level];
                let mut t_views = Vec::with_capacity(views.len());
                for (lbl, view) in Iterator::zip(fm_views.iter(), views.iter()) {
                    let t_view = self.elaborate_view_expr(view);
                    t_views.push((lbl.clone(), t_view));
                }

                let t_inner = if let Some(cell) = self.t_formats.get(level) {
                    cell.clone()
                } else {
                    // Reserve the level's (still open) cell *before* recursing into its own body,
                    // so that a reference to this level reached during that recursion resolves to
                    // the same cell instead of re-entering this call and recursing without bound.
                    // Such a reference occurs inside a `Format::Phantom` (the one place `ItemVar`
                    // may name its own not-yet-elaborated level), or inside another recursive
                    // definition's body reached from this level's own still-open elaboration (e.g.
                    // two definitions in the same `define_batch_recvar` that both call back
                    // into a shared hub).
                    //
                    // Every occurrence of this level holds a clone of this one `LevelCell`, so
                    // setting it below makes the body visible to all of them, including those
                    // created while it was open. `TypedFormat::match_bounds`/`lookahead_bounds`
                    // walk into that body, and read a still-open cell as unresolved rather than
                    // as matching zero bytes.
                    let cell: LevelCell<GenType> = LevelCell::open();
                    self.t_formats.insert(*level, cell.clone());
                    let fmt = self.module.get_format(*level);
                    let tmp = self.elaborate_format(fmt, &TypedDynScope::Empty);
                    cell.set(Rc::new(tmp));
                    cell
                };
                let gt = self.get_gt_from_index(index);
                self.codegen.name_gen.ctxt.escape();
                TypedFormat::FormatCall(gt, *level, t_args, t_views, t_inner)
            }
            Format::RecVar(_) => unreachable!(
                "Format::RecVar is rewritten to ItemVar at batch registration; never appears in a stored Format"
            ),
            Format::ForEach(expr, lbl, inner) => {
                let index = self.get_and_increment_index();
                let t_expr = self.elaborate_expr(expr);
                self.increment_index();
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::ForEach(gt, Box::new(t_expr), lbl.clone(), Box::new(t_inner))
            }
            Format::DecodeBytes(expr, inner) => {
                let index = self.get_and_increment_index();

                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_expr = self.elaborate_expr(expr);
                self.codegen.name_gen.ctxt.escape();

                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::DecodeBytes(gt, Box::new(t_expr), Box::new(t_inner))
            }
            Format::ParseFromView(view, inner) => {
                let index = self.get_and_increment_index();

                let t_view = self.elaborate_view_expr(view);

                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::ParseFromView(gt, t_view, Box::new(t_inner))
            }
            Format::FailWith(msg) => {
                self.increment_index();
                TypedFormat::Fail(msg.clone())
            }
            Format::EndOfInput => {
                self.increment_index();
                TypedFormat::EndOfInput
            }
            Format::SkipRemainder => {
                self.increment_index();
                TypedFormat::SkipRemainder
            }
            Format::Align(n) => {
                self.increment_index();
                TypedFormat::Align(*n)
            }
            Format::Pos => {
                let index = self.get_and_increment_index();
                let gt = self.get_gt_from_index(index);
                TypedFormat::Pos(gt)
            }
            Format::Byte(bs) => {
                self.increment_index();
                TypedFormat::Byte(*bs)
            }
            Format::Variant(label, inner) => {
                let index = self.get_and_increment_index();
                self.codegen
                    .name_gen
                    .ctxt
                    .push_atom(NameAtom::Variant(label.clone()));
                let t_inner = self.elaborate_format(inner, dyn_scope);
                self.codegen.name_gen.ctxt.escape();
                let gt = self.get_gt_from_index(index);
                match gt.try_as_adhoc() {
                    Some(_) => (),
                    None => {
                        let before = self.get_gt_from_index(index - 1);
                        let after = self.get_gt_from_index(index + 1);
                        log::debug!("Possible frame-shift error around {index} (looking for Enum)");
                        log::debug!("[{}]: {before:?}", index - 1);
                        log::debug!("[{index}]: {gt:?}");
                        log::debug!("[{}]: {after:?}", index + 1);
                        // unreachable!("found non-adhoc type for variant format elaboration: {gt:?} @ {index} ({label}({inner:?})");
                    }
                }
                TypedFormat::Variant(gt, label.clone(), Box::new(t_inner))
            }
            Format::Union(branches) => self.elaborate_format_union(branches, dyn_scope, true),
            Format::UnionNondet(branches) => {
                self.elaborate_format_union(branches, dyn_scope, false)
            }
            Format::Tuple(elts) => {
                let index = self.get_and_increment_index();
                let t_elts = match &elts[..] {
                    [] => Vec::new(),
                    [v] => vec![self.elaborate_format(v, dyn_scope)],
                    elts => {
                        let mut t_elts = Vec::with_capacity(elts.len());
                        self.codegen
                            .name_gen
                            .ctxt
                            .push_atom(NameAtom::Positional(0));
                        for t in elts {
                            let t_elt = self.elaborate_format(t, dyn_scope);
                            t_elts.push(t_elt);
                            self.codegen.name_gen.ctxt.increment_index();
                        }
                        self.codegen.name_gen.ctxt.escape();
                        t_elts
                    }
                };
                let gt = self.get_gt_from_index(index);
                TypedFormat::Tuple(gt, t_elts)
            }
            Format::Sequence(formats) => {
                let index = self.get_and_increment_index();
                self.increment_index();
                let t_formats = match &formats[..] {
                    [] => unreachable!("empty list has no unambiguous type"),
                    [v] => vec![self.elaborate_format(v, dyn_scope)],
                    formats => {
                        let mut t_formats = Vec::with_capacity(formats.len());
                        for t in formats {
                            let t_format = self.elaborate_format(t, dyn_scope);
                            t_formats.push(t_format);
                        }
                        t_formats
                    }
                };
                let gt = self.get_gt_from_index(index);
                TypedFormat::Sequence(gt, t_formats)
            }
            Format::Repeat(inner) => {
                let index = self.get_and_increment_index();
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::Repeat(gt, Box::new(t_inner))
            }
            Format::Repeat1(inner) => {
                let index = self.get_and_increment_index();
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::Repeat1(gt, Box::new(t_inner))
            }
            Format::RepeatCount(expr, inner) => {
                let index = self.get_and_increment_index();
                let t_expr = self.elaborate_expr(expr);
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::RepeatCount(gt, Box::new(t_expr), Box::new(t_inner))
            }
            Format::RepeatBetween(range, inner) => {
                let index = self.get_and_increment_index();
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::RepeatBetween(gt, *range, Box::new(t_inner))
            }
            Format::RepeatUntilLast(lambda, inner) => {
                let index = self.get_and_increment_index();
                let t_lambda = self.elaborate_expr_lambda(lambda);
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::RepeatUntilLast(gt, Box::new(t_lambda), Box::new(t_inner))
            }
            Format::RepeatUntilSeq(lambda, inner) => {
                let index = self.get_and_increment_index();
                let t_lambda = self.elaborate_expr_lambda(lambda);
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::RepeatUntilSeq(gt, Box::new(t_lambda), Box::new(t_inner))
            }
            Format::AccumUntil(cond, update, init, _vt, inner) => {
                let index = self.get_and_increment_index();
                let t_cond = self.elaborate_expr_lambda(cond);
                let t_update = self.elaborate_expr_lambda(update);
                let t_init = self.elaborate_expr(init);
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::AccumUntil(
                    gt,
                    Box::new(t_cond),
                    Box::new(t_update),
                    Box::new(t_init),
                    _vt.clone(),
                    Box::new(t_inner),
                )
            }
            Format::Maybe(cond, inner) => {
                let index = self.get_and_increment_index();
                let t_cond = self.elaborate_expr(cond);
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::Maybe(gt, Box::new(t_cond), Box::new(t_inner))
            }
            Format::Peek(inner) => {
                let index = self.get_and_increment_index();
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::Peek(gt, Box::new(t_inner))
            }
            Format::PeekNot(inner) => {
                let index = self.get_and_increment_index();
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::PeekNot(gt, Box::new(t_inner))
            }
            Format::Slice(expr, inner) => {
                let index = self.get_and_increment_index();
                let t_expr = self.elaborate_expr(expr);
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::Slice(gt, Box::new(t_expr), Box::new(t_inner))
            }
            Format::Bits(inner) => {
                let index = self.get_and_increment_index();
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::Bits(gt, Box::new(t_inner))
            }
            Format::WithRelativeOffset(base_addr, expr, inner) => {
                let index = self.get_and_increment_index();
                let t_base_addr = self.elaborate_expr(base_addr);
                let t_expr = self.elaborate_expr(expr);
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::WithRelativeOffset(
                    gt,
                    Box::new(t_base_addr),
                    Box::new(t_expr),
                    Box::new(t_inner),
                )
            }
            Format::Map(inner, lambda) => {
                // REVIEW - double-check whether adhoc types introduced by Map are properly path-named
                let index = self.get_and_increment_index();
                self.codegen
                    .name_gen
                    .ctxt
                    .push_atom(NameAtom::Derived(Derivation::Lhs));
                let t_inner = self.elaborate_format(inner, dyn_scope);
                self.codegen.name_gen.ctxt.escape();
                let t_lambda = self.elaborate_expr_lambda(lambda);
                let gt = self.get_gt_from_index(index);
                TypedFormat::Map(gt, Box::new(t_inner), Box::new(t_lambda))
            }
            #[cfg(feature = "format_enforce")]
            Format::Enforce(inner) => {
                let index = self.get_and_increment_index();
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::Enforce(gt, Box::new(t_inner))
            }
            Format::Permit(inner, dft) => {
                let index = self.get_and_increment_index();
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let t_dft = self.elaborate_expr(dft);
                let gt = self.get_gt_from_index(index);
                TypedFormat::Permit(gt, Box::new(t_inner), Box::new(t_dft))
            }
            Format::Where(inner, cond) => {
                let index = self.get_and_increment_index();
                let t_inner = self.elaborate_format(inner, dyn_scope);
                // FIXME[epic=with-err] - implement with-err support appropriately.
                let lambda = &cond.expr;
                let t_lambda = self.elaborate_expr_lambda(lambda);
                let gt = self.get_gt_from_index(index);
                TypedFormat::Where(
                    gt,
                    Box::new(t_inner),
                    TypedCondition::new(t_lambda, cond.severity),
                )
            }
            Format::Compute(expr) => {
                // REVIEW - double-check whether adhoc types introduced by Compute are properly path-named
                let index = self.get_and_increment_index();
                let t_expr = self.elaborate_expr(expr);
                let gt = self.get_gt_from_index(index);
                TypedFormat::Compute(gt, Box::new(t_expr))
            }
            Format::Let(lbl, expr, inner) => {
                let index = self.get_and_increment_index();
                let t_expr = self.elaborate_expr(expr);
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::Let(gt, lbl.clone(), Box::new(t_expr), Box::new(t_inner))
            }
            Format::LetView(ident, inner) => {
                let index = self.get_and_increment_index();
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::LetView(gt, ident.clone(), Box::new(t_inner))
            }
            Format::Match(x, branches) => {
                let index = self.get_and_increment_index();

                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_x = self.elaborate_expr(x);
                self.codegen.name_gen.ctxt.escape();

                let mut t_branches = Vec::with_capacity(branches.len());
                for (pat, rhs) in branches {
                    self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                    let t_pat = self.elaborate_pattern(pat);
                    self.codegen.name_gen.ctxt.escape();

                    let t_rhs = self.elaborate_format(rhs, dyn_scope);
                    t_branches.push((t_pat, t_rhs));
                }
                let gt = self.get_gt_from_index(index);
                TypedFormat::Match(gt, Box::new(t_x), t_branches)
            }
            Format::Dynamic(lbl, dynf, inner) => {
                let index = self.get_and_increment_index();
                let t_dynf = self.elaborate_dynamic_format(dynf);
                let new_dyn_scope = TypedDynScope::Binding(TypedDynBinding::new(
                    dyn_scope,
                    lbl,
                    Rc::new(t_dynf.clone()),
                ));
                let t_inner = self.elaborate_format(inner, &new_dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::Dynamic(gt, lbl.clone(), t_dynf, Box::new(t_inner))
            }
            Format::Apply(lbl) => {
                let index = self.get_and_increment_index();
                let t_dynf = dyn_scope
                    .get_typed_dynf_by_name(lbl)
                    .unwrap_or_else(|| panic!("missing dynformat {lbl}"));
                let gt = self.get_gt_from_index(index);
                TypedFormat::Apply(gt, lbl.clone(), t_dynf)
            }
            Format::LetFormat(f0, name, f) => {
                // REVIEW - double-check whether adhoc types introduced in LetFormat are properly path-named
                let index = self.get_and_increment_index();
                self.codegen
                    .name_gen
                    .ctxt
                    .push_atom(NameAtom::Bind(name.clone()));
                let t_f0 = self.elaborate_format(f0, dyn_scope);
                self.codegen.name_gen.ctxt.escape();
                let t_f = self.elaborate_format(f, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::LetFormat(gt, Box::new(t_f0), name.clone(), Box::new(t_f))
            }
            Format::MonadSeq(f0, f) => {
                // REVIEW - double-check whether adhoc types introduced in MonadSeq are properly path-named
                let index = self.get_and_increment_index();
                self.codegen
                    .name_gen
                    .ctxt
                    .push_atom(NameAtom::Derived(Derivation::Lhs));
                let t_f0 = self.elaborate_format(f0, dyn_scope);
                self.codegen.name_gen.ctxt.escape();
                let t_f = self.elaborate_format(f, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::MonadSeq(gt, Box::new(t_f0), Box::new(t_f))
            }
            Format::Hint(style_hint, inner) => {
                let index = self.get_and_increment_index();
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                match style_hint {
                    StyleHint::Record { .. } => {
                        match gt.try_as_adhoc() {
                            Some(_) => (),
                            None => {
                                let before = self.get_gt_from_index(index - 1);
                                let after = self.get_gt_from_index(index + 1);
                                log::debug!(
                                    "StyleHint::Record found non-adhoc type for record format elaboration; possible frame-shift error around {index})"
                                );
                                log::info!("error encountered on elaboration of: {format:?}");
                                log::debug!("[{}]: {before:?}", index - 1);
                                log::debug!("[index]: {gt:?}");
                                log::debug!("[{}]: {after:?}", index + 1);
                                // unreachable!("found non-adhoc type for record format elaboration: {gt:?} @ {index} ({flds:#?})");
                            }
                        }
                    }
                    StyleHint::AsciiStr => {
                        // REVIEW - should we check for Seq(u8)-like types?
                    }
                    StyleHint::AsciiChar => {
                        // REVIEW - should we check for u8-like types?
                    }
                    StyleHint::UTF8Str => {
                        // REVIEW - should we check for Seq(char)-like types?
                    }
                    StyleHint::Common(common_op) => match common_op {
                        CommonOp::EndianParse(base_kind) => {
                            // double-check the base kind against the type
                            // FIXME - extract into proper method that can then support future common-ops more adequately
                            let ty = gt.to_rust_type();
                            let num1 = NumType::from(BaseNumType::from(*base_kind));
                            let Some(num0) = ty.try_as_num() else {
                                unreachable!(
                                    "found non-numeric type for common format elaboration: {ty:?} @ {index} (expected {num1:?})"
                                );
                            };
                            assert_eq!(
                                num0, num1,
                                "CommonOp: actual inner-parse type ({num0:?}) does not match claimed type ({num1:?})"
                            );
                        }
                    },
                }
                TypedFormat::Hint(gt, style_hint.clone(), Box::new(t_inner))
            }
            Format::LiftedOption(opt_f) => {
                let index = self.get_and_increment_index();
                let inner = match opt_f {
                    None => {
                        // increment to account for the 'ghost' index of the free type parameter
                        self.increment_index();
                        None
                    }
                    Some(inner_f) => Some(Box::new(self.elaborate_format(inner_f, dyn_scope))),
                };
                let gt = self.get_gt_from_index(index);
                TypedFormat::LiftedOption(gt, inner)
            }
            Format::WithView(view, view_format) => {
                let index = self.get_and_increment_index();
                let t_view = self.elaborate_view_expr(view);
                let t_view_format = self.elaborate_view_format(view_format);
                let gt = self.get_gt_from_index(index);
                TypedFormat::WithView(gt, t_view, t_view_format)
            }
            Format::Phantom(inner) => {
                let index = self.get_and_increment_index();

                // Avoid reaching garden-path type-names by pruning anonymous descendants
                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_inner = self.elaborate_format(inner, dyn_scope);
                self.codegen.name_gen.ctxt.escape();

                let gt = self.get_gt_from_index(index);
                TypedFormat::Phantom(gt, Box::new(t_inner))
            }
            Format::SkipTo(inner) => {
                let index = self.get_and_increment_index();
                // increment to account for count-slot in return value
                self.increment_index();
                let t_inner = self.elaborate_format(inner, dyn_scope);
                let gt = self.get_gt_from_index(index);
                TypedFormat::SkipTo(gt, Box::new(t_inner))
            }
        }
    }

    fn get_gt_from_index(&mut self, index: usize) -> GenType {
        let var = UVar::new(index);
        self.codegen
            .lift_uvar(&self.tc, var, &rust_ast::lt(model::DEFAULT_LT))
    }

    fn elaborate_num_tree(&mut self, n_expr: &NumExpr) -> TypedNumExpr<GenType> {
        let index = self.get_and_increment_index();
        match n_expr {
            NumExpr::Const(typed_const) => {
                let t = self.get_gt_from_index(index);
                TypedNumExpr::ElabConst(t, typed_const.clone())
            }
            NumExpr::BinOp(bin_op, x, y) => {
                let t_x = self.elaborate_num_tree(x);
                let t_y = self.elaborate_num_tree(y);
                let gt = self.get_gt_from_index(index);
                TypedNumExpr::ElabBinOp(
                    gt.clone(),
                    TypedBinOp {
                        sig: ((t_x.get_type().clone(), t_y.get_type().clone()), gt),
                        inner: *bin_op,
                    },
                    Box::new(t_x),
                    Box::new(t_y),
                )
            }
            NumExpr::UnaryOp(unary_op, inner) => {
                let t_inner = self.elaborate_num_tree(inner);
                let gt = self.get_gt_from_index(index);
                TypedNumExpr::ElabUnaryOp(
                    gt.clone(),
                    TypedUnaryOp {
                        sig: (t_inner.get_type().clone(), gt),
                        inner: *unary_op,
                    },
                    Box::new(t_inner),
                )
            }
            &NumExpr::Cast(op, ref inner) => {
                let t_inner = self.elaborate_num_tree(inner);
                let gt = self.get_gt_from_index(index);
                TypedNumExpr::ElabCast(
                    gt.clone(),
                    TypedCast {
                        sig: (t_inner.get_type().clone(), gt),
                        op,
                    },
                    Box::new(t_inner),
                )
            }
            NumExpr::NumVar(name) => {
                let gt = self.get_gt_from_index(index);
                TypedNumExpr::ElabNumVar(gt, name.clone())
            }
        }
    }

    fn elaborate_expr(&mut self, expr: &Expr) -> GTExpr {
        let index = self.get_and_increment_index();
        match expr {
            Expr::Var(lbl) => {
                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let gt = self.get_gt_from_index(index);
                self.codegen.name_gen.ctxt.escape();

                TypedExpr::Var(gt, lbl.clone())
            }
            Expr::Bool(b) => TypedExpr::Bool(*b),
            Expr::U8(n) => TypedExpr::U8(*n),
            Expr::U16(n) => TypedExpr::U16(*n),
            Expr::U32(n) => TypedExpr::U32(*n),
            Expr::U64(n) => TypedExpr::U64(*n),
            Expr::Numeric(n) => {
                let elab_n = self.elaborate_num_tree(n);
                let gt = self.get_gt_from_index(index);
                TypedExpr::Numeric(gt, Box::new(elab_n))
            }
            Expr::Tuple(elts) => {
                let mut t_elts = Vec::with_capacity(elts.len());
                self.codegen
                    .name_gen
                    .ctxt
                    .push_atom(NameAtom::Positional(0));
                for elt in elts {
                    let t_elt = self.elaborate_expr(elt);
                    t_elts.push(t_elt);
                    self.codegen.name_gen.ctxt.increment_index();
                }
                let gt = self.get_gt_from_index(index);
                self.codegen.name_gen.ctxt.escape();
                TypedExpr::Tuple(gt, t_elts)
            }
            Expr::TupleProj(e, ix) => {
                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_e = self.elaborate_expr(e);
                self.codegen.name_gen.ctxt.escape();

                // NOTE - by definition, the projected element has a known type, and we need to avoid two types with the same path
                let gt = self.get_gt_from_index(index);
                TypedExpr::TupleProj(gt, Box::new(t_e), *ix)
            }
            Expr::SeqIx(e, ix) => {
                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_e = self.elaborate_expr(e);
                self.codegen.name_gen.ctxt.escape();

                let t_ix = self.elaborate_expr(ix);
                let gt = self.get_gt_from_index(index);

                TypedExpr::SeqIx(gt, Box::new(t_e), Box::new(t_ix))
            }
            Expr::Record(flds) => {
                let mut t_flds = Vec::with_capacity(flds.len());
                for (lbl, fld) in flds {
                    self.codegen
                        .name_gen
                        .ctxt
                        .push_atom(NameAtom::RecordField(lbl.clone()));
                    let t_fld = self.elaborate_expr(fld);
                    self.codegen.name_gen.ctxt.escape();
                    t_flds.push((lbl.clone(), t_fld));
                }
                let gt = self.get_gt_from_index(index);
                match gt.try_as_adhoc() {
                    Some(_) => (),
                    None => {
                        let before = self.get_gt_from_index(index - 1);
                        let after = self.get_gt_from_index(index + 1);
                        log::debug!(
                            "Possible frame-shift error around {index} (looking for Struct)"
                        );
                        log::debug!("[{}]: {before:?}", index - 1);
                        log::debug!("[index]: {gt:?}");
                        log::debug!("[{}]: {after:?}", index + 1);
                        // unreachable!("found non-adhoc type for expr record elaboration: {gt:?} @ {index} ({flds:#?})");
                    }
                }
                TypedExpr::Record(gt, t_flds)
            }
            Expr::Seq(elts) => {
                let mut t_elts = Vec::with_capacity(elts.len());
                self.increment_index();
                for elt in elts {
                    let t_elt = self.elaborate_expr(elt);
                    t_elts.push(t_elt);
                }
                let gt = self.get_gt_from_index(index);
                TypedExpr::Seq(gt, t_elts)
            }
            Expr::Append(lhs, rhs) => {
                let t_lhs = self.elaborate_expr(lhs);
                let t_rhs = self.elaborate_expr(rhs);
                self.increment_index();

                let gt = self.get_gt_from_index(index);
                TypedExpr::Append(gt, Box::new(t_lhs), Box::new(t_rhs))
            }
            Expr::RecordProj(e, fld) => {
                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_e = self.elaborate_expr(e);
                self.codegen.name_gen.ctxt.escape();

                // NOTE - by definition, the field has its own type-name, so don't allow it to capture the local path
                let gt = self.get_gt_from_index(index);
                TypedExpr::RecordProj(gt, Box::new(t_e), fld.clone())
            }
            Expr::Match(head, branches) => {
                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_head = self.elaborate_expr(head);
                self.codegen.name_gen.ctxt.escape();

                let mut t_branches = Vec::with_capacity(branches.len());
                for (pat, rhs) in branches {
                    let t_pat = self.elaborate_pattern(pat);
                    let t_rhs = self.elaborate_expr(rhs);
                    t_branches.push((t_pat, t_rhs));
                }
                let gt = self.get_gt_from_index(index);
                TypedExpr::Match(gt, Box::new(t_head), t_branches)
            }
            Expr::Destructure(head, pattern, expr) => {
                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_head = self.elaborate_expr(head);
                self.codegen.name_gen.ctxt.escape();

                let t_pat = self.elaborate_pattern(pattern);
                let t_expr = self.elaborate_expr(expr);
                let gt = self.get_gt_from_index(index);
                TypedExpr::Destructure(gt, Box::new(t_head), t_pat, Box::new(t_expr))
            }
            Expr::Lambda(..) => unreachable!(
                "Cannot elaborate Expr::Lambda in neutral (i.e. not lambda-aware) context"
            ),
            Expr::Variant(lbl, inner) => {
                self.codegen
                    .name_gen
                    .ctxt
                    .push_atom(NameAtom::Variant(lbl.clone()));
                let t_inner = self.elaborate_expr(inner);
                self.codegen.name_gen.ctxt.escape();

                let gt = self.get_gt_from_index(index);
                match gt.try_as_adhoc() {
                    Some(_) => (),
                    None => {
                        let before = self.get_gt_from_index(index - 1);
                        let after = self.get_gt_from_index(index + 1);
                        log::debug!("Possible frame-shift error around {index} (looking for Enum)");
                        log::debug!("[{}]: {before:?}", index - 1);
                        log::debug!("[index]: {gt:?}");
                        log::debug!("[{}]: {after:?}", index + 1);
                        // unreachable!("found non-adhoc type for expr variant elaboration: {gt:?} @ {index} ({lbl}({inner?}))");
                    }
                }
                TypedExpr::Variant(gt, lbl.clone(), Box::new(t_inner))
            }
            Expr::IntRel(rel, x, y) => {
                let t_x = self.elaborate_expr(x);
                let t_y = self.elaborate_expr(y);
                let gt = self.get_gt_from_index(index);
                TypedExpr::IntRel(gt, *rel, Box::new(t_x), Box::new(t_y))
            }
            Expr::Arith(op, x, y) => {
                let t_x = self.elaborate_expr(x);
                let t_y = self.elaborate_expr(y);
                let gt = self.get_gt_from_index(index);
                TypedExpr::Arith(gt, *op, Box::new(t_x), Box::new(t_y))
            }
            Expr::Unary(op, inner) => {
                let t_inner = self.elaborate_expr(inner);
                let gt = self.get_gt_from_index(index);
                TypedExpr::Unary(gt, *op, Box::new(t_inner))
            }
            Expr::AsU8(inner) => {
                let t_inner = self.elaborate_expr(inner);
                TypedExpr::AsU8(Box::new(t_inner))
            }
            Expr::AsU16(inner) => {
                let t_inner = self.elaborate_expr(inner);
                TypedExpr::AsU16(Box::new(t_inner))
            }
            Expr::AsU32(inner) => {
                let t_inner = self.elaborate_expr(inner);
                TypedExpr::AsU32(Box::new(t_inner))
            }
            Expr::AsU64(inner) => {
                let t_inner = self.elaborate_expr(inner);
                TypedExpr::AsU64(Box::new(t_inner))
            }
            Expr::AsChar(inner) => {
                let t_inner = self.elaborate_expr(inner);
                TypedExpr::AsChar(Box::new(t_inner))
            }
            Expr::U16Be(bytes) => {
                let t_bytes = self.elaborate_expr(bytes);
                TypedExpr::U16Be(Box::new(t_bytes))
            }
            Expr::U16Le(bytes) => {
                let t_bytes = self.elaborate_expr(bytes);
                TypedExpr::U16Le(Box::new(t_bytes))
            }
            Expr::U32Be(bytes) => {
                let t_bytes = self.elaborate_expr(bytes);
                TypedExpr::U32Be(Box::new(t_bytes))
            }
            Expr::U32Le(bytes) => {
                let t_bytes = self.elaborate_expr(bytes);
                TypedExpr::U32Le(Box::new(t_bytes))
            }
            Expr::U64Be(bytes) => {
                let t_bytes = self.elaborate_expr(bytes);
                TypedExpr::U64Be(Box::new(t_bytes))
            }
            Expr::U64Le(bytes) => {
                let t_bytes = self.elaborate_expr(bytes);
                TypedExpr::U64Le(Box::new(t_bytes))
            }
            Expr::SeqLength(seq) => {
                let t_seq = self.elaborate_expr(seq);
                // NOTE - for element type of sequence
                self.increment_index();
                let gt = self.get_gt_from_index(index);
                TypedExpr::SeqLength(gt, Box::new(t_seq))
            }
            Expr::SubSeq(seq, start, length) => {
                let t_seq = self.elaborate_expr(seq);
                let t_start = self.elaborate_expr(start);
                let t_length = self.elaborate_expr(length);
                // NOTE - for element type of sequence
                self.increment_index();
                let gt = self.get_gt_from_index(index);
                TypedExpr::SubSeq(gt, Box::new(t_seq), Box::new(t_start), Box::new(t_length))
            }
            Expr::SubSeqInflate(seq, start, length) => {
                let t_seq = self.elaborate_expr(seq);
                let t_start = self.elaborate_expr(start);
                let t_length = self.elaborate_expr(length);
                // NOTE - for element type of sequence
                self.increment_index();
                let gt = self.get_gt_from_index(index);
                TypedExpr::SubSeqInflate(gt, Box::new(t_seq), Box::new(t_start), Box::new(t_length))
            }
            Expr::FlatMap(lambda, seq) => {
                let t_lambda = self.elaborate_expr_lambda(lambda);

                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_seq = self.elaborate_expr(seq);
                self.codegen.name_gen.ctxt.escape();

                self.increment_index();

                let gt = self.get_gt_from_index(index);
                TypedExpr::FlatMap(gt, Box::new(t_lambda), Box::new(t_seq))
            }
            Expr::FlatMapAccum(lambda, acc, _acc_vt, seq) => {
                let t_lambda = self.elaborate_expr_lambda(lambda);

                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_acc = self.elaborate_expr(acc);
                self.codegen.name_gen.ctxt.escape();

                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_seq = self.elaborate_expr(seq);
                self.codegen.name_gen.ctxt.escape();

                {
                    // account for two extra variables we generate in current TC implementation
                    self.increment_index();
                    self.increment_index();
                }

                let gt = self.get_gt_from_index(index);
                TypedExpr::FlatMapAccum(
                    gt,
                    Box::new(t_lambda),
                    Box::new(t_acc),
                    _acc_vt.clone(),
                    Box::new(t_seq),
                )
            }
            Expr::LeftFold(lambda, acc, _acc_vt, seq) => {
                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_lambda = self.elaborate_expr_lambda(lambda);
                self.codegen.name_gen.ctxt.escape();

                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_acc = self.elaborate_expr(acc);
                self.codegen.name_gen.ctxt.escape();

                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_seq = self.elaborate_expr(seq);
                self.codegen.name_gen.ctxt.escape();

                self.increment_index();
                let gt = self.get_gt_from_index(index);

                TypedExpr::LeftFold(
                    gt,
                    Box::new(t_lambda),
                    Box::new(t_acc),
                    _acc_vt.clone(),
                    Box::new(t_seq),
                )
            }
            Expr::FindByKey(mode, f_get_key, query_key, seq) => {
                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_f_get_key = self.elaborate_expr_lambda(f_get_key);
                self.codegen.name_gen.ctxt.escape();

                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_query_key = self.elaborate_expr(query_key);
                self.codegen.name_gen.ctxt.escape();

                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_seq = self.elaborate_expr(seq);
                self.codegen.name_gen.ctxt.escape();

                self.increment_index();

                let gt = self.get_gt_from_index(index);

                TypedExpr::FindByKey(
                    gt,
                    *mode,
                    Box::new(t_f_get_key),
                    Box::new(t_query_key),
                    Box::new(t_seq),
                )
            }
            Expr::FlatMapList(lambda, _ret_type, seq) => {
                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_lambda = self.elaborate_expr_lambda(lambda);
                self.codegen.name_gen.ctxt.escape();

                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let t_seq = self.elaborate_expr(seq);
                self.codegen.name_gen.ctxt.escape();

                {
                    // account for two extra variables we generate in current TC implementation
                    self.increment_index();
                    self.increment_index();
                }

                let gt = self.get_gt_from_index(index);

                TypedExpr::FlatMapList(gt, Box::new(t_lambda), _ret_type.clone(), Box::new(t_seq))
            }
            Expr::Dup(count, x) => {
                let t_count = self.elaborate_expr(count);
                let t_x = self.elaborate_expr(x);
                let gt = self.get_gt_from_index(index);
                TypedExpr::Dup(gt, Box::new(t_count), Box::new(t_x))
            }
            Expr::EnumFromTo(from, to) => {
                let t_from = self.elaborate_expr(from);
                let t_to = self.elaborate_expr(to);
                let gt = self.get_gt_from_index(index);
                TypedExpr::EnumFromTo(gt, Box::new(t_from), Box::new(t_to))
            }
            Expr::LiftOption(opt) => {
                let t_expr = if let Some(expr) = opt {
                    Some(Box::new(self.elaborate_expr(expr)))
                } else {
                    self.increment_index();
                    None
                };
                let gt = self.get_gt_from_index(index);
                TypedExpr::LiftOption(gt, t_expr)
            }
        }
    }

    fn elaborate_expr_lambda(&mut self, expr: &Expr) -> TypedExpr<GenType> {
        match expr {
            Expr::Lambda(head, body) => {
                let head_index = self.get_and_increment_index();
                // we don't increment here because it will be incremented by the rhs assignment on t_body
                let body_index = self.get_index();
                let t_body = self.elaborate_expr(body);

                // NOTE - alternate path must already exist independently for lambda head-binding
                self.codegen.name_gen.ctxt.push_atom(NameAtom::DeadEnd);
                let gt_head = self.get_gt_from_index(head_index);
                self.codegen.name_gen.ctxt.escape();

                let gt_body = self.get_gt_from_index(body_index);
                TypedExpr::Lambda((gt_head, gt_body), head.clone(), Box::new(t_body))
            }
            _ => unreachable!("elaborate_expr_lambda: unexpected non-lambda {expr:?}"),
        }
    }

    fn elaborate_view_expr(&mut self, view: &ViewExpr) -> TypedViewExpr<GenType> {
        match view {
            ViewExpr::Var(lbl) => TypedViewExpr::Var(lbl.clone()),
            ViewExpr::Offset(base, offs) => {
                let t_base = self.elaborate_view_expr(base);
                let t_offs = self.elaborate_expr(offs);
                TypedViewExpr::Offset(Box::new(t_base), Box::new(t_offs))
            }
        }
    }

    /// NOTE - this *MUST* be kept in lockstep with [`TypeChecker::infer_module`]
    fn elaborate_module(&mut self, module: &'a FormatModule, top_format: &Format) -> ElabForest {
        let dyn_s = TypedDynScope::Empty;

        let mut unexplored = BTreeSet::from_iter(0..module.formats.len());
        let top = self.elaborate_format(top_format, &dyn_s);

        let mut seen_levels = self.t_formats.keys().copied().collect::<BTreeSet<usize>>();
        for already_seen in seen_levels.iter() {
            unexplored.remove(already_seen);
        }

        let mut extra = Vec::new();

        loop {
            let Some(next_level) = unexplored.pop_first() else {
                break;
            };

            // instantiate proper name-scope for extra levels
            self.codegen
                .name_gen
                .ctxt
                .push_atom(NameAtom::Explicit(Label::from(
                    self.module.get_name(next_level).to_string(),
                )));
            let local_root = self.elaborate_format(module.get_format(next_level), &dyn_s);
            // clean-up
            self.codegen.name_gen.ctxt.escape();

            // Mirrors `TypeChecker::infer_module`'s recording of `level_vars` for levels unreachable from
            // `top_format`, so that later `ItemVar` references to `next_level` hit the cache in both layers alike.
            if self.t_formats.get(&next_level).is_none() {
                self.t_formats
                    .insert(next_level, LevelCell::resolved(Rc::new(local_root.clone())));
            }
            extra.push(local_root);
            let all_seen_levels = self.t_formats.keys().copied().collect::<BTreeSet<usize>>();
            for just_seen in all_seen_levels.difference(&seen_levels) {
                unexplored.remove(just_seen);
            }
            seen_levels = all_seen_levels;
        }
        (top, extra)
    }

    fn force_unify_against_valuetype(&mut self, vt: &ValueType) {
        match UType::from_valuetype(vt) {
            Some(_) => (),
            _ => match vt {
                ValueType::Union(branches) => self.force_unify_against_valuetype_union(branches),
                ValueType::Record(fs) => {
                    for (_, fvt) in fs.iter() {
                        self.increment_index();
                        self.force_unify_against_valuetype(fvt);
                    }
                }
                ValueType::Tuple(ts) => {
                    for t in ts.iter() {
                        self.increment_index();
                        self.force_unify_against_valuetype(t);
                    }
                }
                ValueType::Seq(inner) | ValueType::Option(inner) => {
                    self.increment_index();
                    self.force_unify_against_valuetype(inner);
                }
                other => unreachable!(
                    "force_unify_against_valuetype hit non-nested ValueType: {other:?}"
                ),
            },
        }
    }

    fn force_unify_against_valuetype_union<'b>(
        &mut self,
        branches: impl IntoIterator<Item = (&'b Label, &'b ValueType)> + 'b,
    ) {
        for (_, branch_vt) in branches.into_iter() {
            if let None = UType::from_valuetype(branch_vt) {
                self.increment_index();
                self.force_unify_against_valuetype(branch_vt);
            }
        }
    }
}

type ElabForest = (GTFormat, Vec<GTFormat>);

type GTFormat = TypedFormat<GenType>;
type GTExpr = TypedExpr<GenType>;
type GTPattern = TypedPattern<GenType>;

type GTDynFormat = TypedDynFormat<GenType>;
type GTFixedReadKind = TypedFixedReadKind<GenType>;

#[derive(Clone, Debug, PartialEq)]
enum TypedDynScope<'a> {
    Empty,
    Binding(TypedDynBinding<'a>),
}

#[derive(Clone, Debug, PartialEq)]
struct TypedDynBinding<'a> {
    parent: &'a TypedDynScope<'a>,
    label: &'a str,
    t_dynf: Rc<GTDynFormat>,
}

impl<'a> TypedDynBinding<'a> {
    fn get_typed_dynf_by_name(&self, name: &str) -> Option<Rc<GTDynFormat>> {
        if self.label == name {
            Some(self.t_dynf.clone())
        } else {
            self.parent.get_typed_dynf_by_name(name)
        }
    }

    fn new(
        parent: &'a TypedDynScope<'a>,
        label: &'a str,
        t_dynf: Rc<TypedDynFormat<GenType>>,
    ) -> Self {
        Self {
            parent,
            label,
            t_dynf,
        }
    }
}

impl<'a> TypedDynScope<'a> {
    fn get_typed_dynf_by_name(&self, name: &'a str) -> Option<Rc<GTDynFormat>> {
        match self {
            TypedDynScope::Binding(binding) => binding.get_typed_dynf_by_name(name),
            TypedDynScope::Empty => None,
        }
    }
}

mod __impls {
    use super::*;

    impl<'a> Default for ProdCtxt<'a> {
        fn default() -> Self {
            Self {
                input_varname: &Cow::Borrowed(""),
            }
        }
    }

    // SECTION - upcasts and conversions to Gen{Stmt,Expr,Block}
    impl From<RustExpr> for GenBlock {
        fn from(value: RustExpr) -> Self {
            GenBlock {
                stmts: Vec::new(),
                ret: Some(GenExpr::Embed(value)),
            }
        }
    }

    impl From<GenExpr> for GenBlock {
        fn from(value: GenExpr) -> Self {
            GenBlock {
                stmts: Vec::new(),
                ret: Some(value),
            }
        }
    }

    impl From<GenControl> for GenBlock {
        fn from(value: GenControl) -> Self {
            GenBlock {
                stmts: Vec::new(),
                ret: Some(GenExpr::Control(Box::new(value))),
            }
        }
    }

    impl From<GenControl> for GenExpr {
        fn from(value: GenControl) -> Self {
            GenExpr::Control(Box::new(value))
        }
    }

    impl From<Vec<GenStmt>> for GenBlock {
        fn from(stmts: Vec<GenStmt>) -> Self {
            GenBlock { stmts, ret: None }
        }
    }

    impl From<RustStmt> for GenStmt {
        fn from(value: RustStmt) -> Self {
            GenStmt::Embed(value)
        }
    }

    impl From<RustExpr> for GenStmt {
        fn from(value: RustExpr) -> Self {
            GenStmt::Expr(GenExpr::Embed(value))
        }
    }

    impl From<GenExpr> for GenStmt {
        fn from(value: GenExpr) -> Self {
            GenStmt::Expr(value)
        }
    }

    impl From<RustControl<GenBlock>> for GenStmt {
        fn from(value: RustControl<GenBlock>) -> Self {
            GenStmt::Expr(GenExpr::Control(Box::new(value)))
        }
    }

    impl From<RustExpr> for GenExpr {
        fn from(value: RustExpr) -> Self {
            GenExpr::Embed(value)
        }
    }
    // !SECTION

    // SECTION - downcasts and conversions to Rust{Stmt,Expr}
    impl From<GenBlock> for RustExpr {
        fn from(value: GenBlock) -> Self {
            let (stmts, ret) = value.synthesize();

            // REVIEW - do we always want an explicit Unit here?
            let val = ret.unwrap_or(RustExpr::Void);

            if stmts.is_empty() {
                val
            } else {
                RustExpr::BlockScope(stmts, Box::new(val))
            }
        }
    }

    impl From<GenBlock> for Vec<RustStmt> {
        fn from(value: GenBlock) -> Vec<RustStmt> {
            value.flatten()
        }
    }

    impl From<GenStmt> for RustStmt {
        fn from(value: GenStmt) -> Self {
            match value {
                GenStmt::Expr(gen_expr) => RustStmt::Expr(RustExpr::from(gen_expr)),
                GenStmt::Embed(stmt) => stmt,
                GenStmt::BindOnce(bind_name, block) => RustStmt::assign(bind_name, block.into()),
            }
        }
    }

    impl From<GenExpr> for RustExpr {
        fn from(value: GenExpr) -> Self {
            match value {
                GenExpr::BlockScope(block) => RustExpr::from(*block),
                GenExpr::Embed(expr) | GenExpr::TyValCon(.., expr) => expr,
                GenExpr::Control(ctrl) => {
                    RustExpr::Control(Box::new(RustControl::translate(*ctrl)))
                }
                GenExpr::WrapSome(expr) => RustExpr::from(*expr).wrap_some(),
                GenExpr::WrapBox(expr) => RustExpr::from(*expr).wrap_box(),
                GenExpr::ResultOk(qual, expr) => RustExpr::from(*expr).wrap_ok(qual),
                GenExpr::ResultErr(expr) => RustExpr::from(*expr).err(),
                GenExpr::Try(expr) => RustExpr::from(*expr).wrap_try(),
                GenExpr::CallThunk(thunk) => {
                    let closure = if thunk.thunk_body.ret.is_none() {
                        RustClosure::thunk_body(thunk.thunk_body.flatten())
                    } else {
                        RustClosure::thunk_expr(RustExpr::from(thunk.thunk_body))
                    };
                    RustExpr::Closure(closure).call()
                }
            }
        }
    }
    // !SECTION

    impl From<&ByteSet> for ByteCriterion {
        fn from(value: &ByteSet) -> Self {
            if value.is_full() {
                ByteCriterion::Any
            } else {
                match value.len() {
                    1 => {
                        let elt = value.min_elem().expect("len == 1 but no min_elem");
                        ByteCriterion::MustBe(elt)
                    }
                    255 => {
                        let elt = (!value)
                            .min_elem()
                            .expect("len == 255 but no min_elem (on negation)");
                        ByteCriterion::OtherThan(elt)
                    }
                    2..=254 => ByteCriterion::WithinSet(*value),
                    other => unreachable!("unexpected byteset len in catch-all: {other}"),
                }
            }
        }
    }

    impl ShortCircuit for GenBlock {
        fn is_short_circuiting(&self) -> bool {
            self.stmts.is_short_circuiting()
                || self.ret.as_ref().is_some_and(GenExpr::is_short_circuiting)
        }
    }

    impl ShortCircuit for GenStmt {
        fn is_short_circuiting(&self) -> bool {
            match self {
                GenStmt::Expr(gen_expr) => gen_expr.is_short_circuiting(),
                GenStmt::Embed(stmt) => stmt.is_short_circuiting(),
                GenStmt::BindOnce(_, block) => block.is_short_circuiting(),
            }
        }
    }

    impl ShortCircuit for GenExpr {
        fn is_short_circuiting(&self) -> bool {
            match self {
                GenExpr::Embed(expr) => expr.is_short_circuiting(),
                GenExpr::TyValCon(expr) => expr.is_short_circuiting(),
                GenExpr::Control(ctrl) => ctrl.is_short_circuiting(),
                GenExpr::ResultOk(.., expr)
                | GenExpr::ResultErr(expr)
                | GenExpr::WrapSome(expr)
                | GenExpr::WrapBox(expr) => expr.is_short_circuiting(),
                GenExpr::BlockScope(block) => block.is_short_circuiting(),
                GenExpr::Try(..) => true,
                GenExpr::CallThunk(..) => false,
            }
        }
    }

    impl<ExprT> Rebindable for DecoderFn<ExprT> {
        fn rebind(&mut self, table: &impl MapLike<Label, Label>) {
            if let Some(ref mut name) = self.adhoc_name {
                if table.contains_key(&*name) {
                    *name = table.index(&*name).clone();
                }
            }
        }
    }
}
