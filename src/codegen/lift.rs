use super::*;

pub struct CodeGen {
    pub(super) name_gen: NameGen,
    pub(super) defined_types: Vec<RustTypeDecl>,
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
    pub(super) fixed_format_defs: IntMap<usize, FormatRef>,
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
        use crate::typecheck::Expansion;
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
    pub(super) fn register_fixed_format_target(&mut self, ix: usize, format_ref: FormatRef) {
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
    pub(super) fn lift_uvar(&mut self, tc: &TypeChecker, var: UVar, lt: &RustLt) -> GenType {
        use crate::typecheck::Expansion;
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

    pub(super) fn translate(&self, decoder: &GTDecoder) -> CaseLogic<GTExpr> {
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
