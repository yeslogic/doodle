use super::*;

/// Atomic solution-type for unsolved terms in a [`UType`] that is being expanded step-by-step.
///
/// Used to fill in gaps in an [`Expansion`], recording either a concrete
/// ground-type (base or int), or a meta-variable that must be further expanded.
#[derive(Debug, Clone, Copy)]
pub(crate) enum WHNFSolution {
    Var(UVar),
    Base(BaseType),
    Int(IntType),
}

impl WHNFSolution {
    pub fn coerce(ty: &UType) -> Self {
        match ty {
            UType::Var(v) => Self::Var(*v),
            UType::Base(b) => Self::Base(*b),
            UType::Int(i) => Self::Int(*i),
            _ => panic!("non-whnf utype encountered during coercion: {ty:?}"),
        }
    }

    /// Co-recursive dual to [`Expansion::instantiates_void`], which bypasses laziness and performs (memoized) DFS
    /// to determine whether `self` contains an unconditional `Expansion::Empty` upon expansion.
    pub(crate) fn instantiates_void(&self, tc: &TypeChecker) -> bool {
        match self {
            Self::Var(var) => tc.var_instantiates_void(*var),
            Self::Base(..) | Self::Int(..) => false,
        }
    }
}

/// Per-`UVar` entry in the memo-table backing [`TypeChecker::is_empty_var`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum VoidState {
    #[default]
    Unvisited,
    /// Judgement currently in progress further up the call-stack.
    InProgress,
    Void,
    NonVoid,
}

/// Output type for step-by-step expansion.
///
/// Hybrid between UType and VType specialized for stepwise reification (expansion).
#[derive(Debug, Clone)]
pub(crate) enum Expansion {
    Empty,
    Base(BaseType),
    Int(PrimInt),
    Record(Vec<(Label, WHNFSolution)>),
    Union(BTreeMap<Label, WHNFSolution>),
    Seq(WHNFSolution, SeqBorrowHint),
    Option(WHNFSolution),
    Tuple(Vec<WHNFSolution>),
    ViewObj,
    PhantomData(WHNFSolution),
}

impl Expansion {
    /// Given a fully-resolved [`TypeChecker`] returns `true` if and only if
    /// a value whose type-expansion is `self` would have to contain a value
    /// whose type-expansion is `Expansion::Empty`.
    ///
    /// A more rigorous heuristic than the one used by `TypeChecker::is_empty_var`.
    pub(crate) fn instantiates_void(&self, tc: &TypeChecker) -> bool {
        match self {
            Self::Empty => true,
            Self::Record(fields) => fields.iter().any(|(_, w)| w.instantiates_void(tc)),
            Self::Tuple(elems) => elems.iter().any(|w| w.instantiates_void(tc)),
            Self::Seq(w, _) => w.instantiates_void(tc),
            Self::Union(map) => map.iter().all(|(_, w)| w.instantiates_void(tc)),
            Self::Base(..)
            | Self::Int(..)
            | Self::ViewObj
            | Self::PhantomData(..)
            | Self::Option(..) => false,
        }
    }
}

// SECTION - specialized methods for elaboration and codegen purposes
impl TypeChecker {
    pub(crate) fn expand_var(&self, var: UVar) -> Expansion {
        let v = self.get_canonical_uvar(var);
        match &self.constraints[v.0] {
            Constraints::Indefinite => panic!("expand_var: indefinite constraint on {v}"),
            Constraints::Variant(vmid) => self.expand_union(*vmid),
            Constraints::Invariant(constraint) => match constraint {
                Constraint::Equiv(utype) => self.expand_type(utype.clone()),
                Constraint::Elem(bs) => match bs.get_unique_solution(v) {
                    Ok(b) => Expansion::Base(b),
                    Err(e) => unreachable!("{e} (should be caught by check_unique_solutions)"),
                },
                Constraint::OrdKey => match BaseSet::UAny.get_unique_solution(v) {
                    Ok(b) => Expansion::Base(b),
                    Err(e) => unreachable!("{e} (should be caught by check_unique_solutions)"),
                },
                Constraint::NumTree(is) => match is.get_unique_solution(v) {
                    Ok(i) => Expansion::Int(i),
                    Err(e) => unreachable!("{e} (should be caught by check_unique_solutions)"),
                },
                Constraint::Proj(proj_shape) => match proj_shape {
                    ProjShape::TupleWith(ix_vars) => {
                        let mut flat = Vec::new();
                        for (ix, var) in ix_vars.iter() {
                            if *ix > flat.len() {
                                panic!("missing index {ix} in {v}")
                            }
                            flat.push(WHNFSolution::Var(*var));
                        }
                        Expansion::Tuple(flat)
                    }
                    ProjShape::RecordWith(fld_vars) => {
                        let mut flat = Vec::new();
                        for (lbl, var) in fld_vars.iter() {
                            flat.push((lbl.clone(), WHNFSolution::Var(*var)));
                        }
                        Expansion::Record(flat)
                    }
                    ProjShape::SeqOf(v) => {
                        Expansion::Seq(WHNFSolution::Var(*v), SeqBorrowHint::Constructed)
                    }
                    ProjShape::OptOf(v) => Expansion::Option(WHNFSolution::Var(*v)),
                },
            },
        }
    }

    /// Given a `UType`, produces its corresponding [`Expansion`] after one step of unravelling.
    ///
    /// # Notes
    ///
    /// This method may lead to unexpected panics based on the hidden requirements of [`WHNFSolution::coerce`], which
    /// does not accept any shapeful UTypes within the body of a shapeful UType (only `Base`, `Int`, and unexpanded `Var`s).
    ///
    /// As such, the implem
    fn expand_type(&self, ty: Rc<UType>) -> Expansion {
        match ty.as_ref() {
            UType::Hole => {
                // REVIEW - should this simply return None instead? or maybe ValueType::Any?
                unreachable!(
                    "expand_type: UType::Hole should be erased by any non-Hole unification!"
                );
            }
            UType::ViewObj => Expansion::ViewObj,
            UType::Var(uv) => self.expand_var(*uv),
            UType::Int(int_t) => Expansion::Int(int_t.to_prim()),
            UType::Base(base_t) => Expansion::Base(*base_t),
            UType::Empty => Expansion::Empty,
            UType::Tuple(ts) => {
                let mut vts = Vec::with_capacity(ts.len());
                for elt in ts.iter() {
                    let sol = WHNFSolution::coerce(&elt);
                    vts.push(sol);
                }
                Expansion::Tuple(vts)
            }
            UType::Record(fs) => {
                let mut vfs = Vec::with_capacity(fs.len());
                for (lab, ft) in fs.iter() {
                    let sol = WHNFSolution::coerce(&ft);
                    vfs.push((lab.clone(), sol));
                }
                Expansion::Record(vfs)
            }
            UType::Seq(t0, h) => {
                let v0 = WHNFSolution::coerce(&t0);
                Expansion::Seq(v0, *h)
            }
            UType::Option(t0) => {
                let v0 = WHNFSolution::coerce(&t0);
                Expansion::Option(v0)
            }
            UType::PhantomData(t0) => {
                let v0 = WHNFSolution::coerce(&t0);
                Expansion::PhantomData(v0)
            }
        }
    }

    /// Internal check to selectively prune dead-ended named-variants from an algebraic type-expansion.
    ///
    /// Given the [`WHNFSolution`] tied to the 'inner type' of a constructor-keyed entry in a VarMap,
    /// returns `true` when `var := WHNFSolution(var0)` and `?var0 ~ UType::Empty`.
    ///
    /// This is the case for any linear-type whose instantiation would unconditionally require `Format::Fail` to return
    /// a value.
    ///
    /// Judgements are memoized per canonical `UVar` (see [`TypeChecker::var_instantiates_void`]), so each
    /// meta-variable is expanded at most once across all queries.
    pub(super) fn is_empty_var(&self, whnf: WHNFSolution) -> bool {
        whnf.instantiates_void(self)
    }

    /// Memoized void-judgement for a single meta-variable, backing [`WHNFSolution::instantiates_void`].
    ///
    /// The memo-table is initialized on first call; this is sound only because void-queries are made exclusively
    /// after full-module inference, so the meta-context is frozen by then (see `void_table`).
    ///
    /// # Cycles
    ///
    /// A meta-variable reached again while its own judgement is in progress is optimistically judged non-void.
    /// Because a variable can only become void by way of `UType::Empty` (i.e. `Format::Fail`), every assumption
    /// of this kind can only under-report voidness, so this method never prunes a constructible variant, even
    /// if results computed under such an assumption are memoized.
    ///
    /// On this branch, cycles only arise through `PhantomData` (which is never void anyway), so the judgement
    /// is exact. Under true recursion, it is still sound but incomplete: a productive recursion whose only base
    /// case is `Fail` (e.g. `V := Stop(Fail) | More(u8, V)`) is judged non-void.
    /// [`TypeChecker::compute_void_table`] is exact in that case, and should be preferred if that matters.
    fn var_instantiates_void(&self, var: UVar) -> bool {
        let v = self.get_canonical_uvar(var);
        let table = self
            .void_table
            .get_or_init(|| vec![Cell::new(VoidState::Unvisited); self.constraints.len()]);
        debug_assert_eq!(
            table.len(),
            self.constraints.len(),
            "void_table is stale: meta-context was modified after the first void-query"
        );
        let cell = &table[v.0];
        match cell.get() {
            VoidState::Void => return true,
            VoidState::NonVoid | VoidState::InProgress => return false,
            VoidState::Unvisited => cell.set(VoidState::InProgress),
        }
        let is_void = self.expand_var(v).instantiates_void(self);
        cell.set(if is_void {
            VoidState::Void
        } else {
            VoidState::NonVoid
        });
        is_void
    }

    /// Computes the exact void-judgement for every meta-variable in the (fully-inferred) meta-context at once,
    /// as a greatest fixpoint over the whole constraint-graph, indexed by `UVar` (non-canonical entries mirror
    /// their canonical representative).
    ///
    /// Agrees with [`TypeChecker::is_empty_var`] on acyclic constraint-graphs, but unlike it, is exact under
    /// true (non-`PhantomData`) recursion, regardless of traversal order (see `var_instantiates_void`).
    /// It is computed as the complement of the least fixpoint of inhabitation: every variable starts out
    /// uninhabited, and is marked inhabited once its constraint can be satisfied by the current marking,
    /// until no further variables change. Each pass is linear in the size of the meta-context, and the number
    /// of passes is bounded by the length of the longest dependency-chain; if that proves too slow, a worklist
    /// driven by reverse-dependency edges brings it down to linear overall.
    ///
    /// Unlike `is_empty_var`, never panics on `Indefinite` or ambiguous meta-variables: those are judged
    /// inhabited (non-void), which is the conservative choice for pruning.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn compute_void_table(&self) -> Vec<bool> {
        let n = self.constraints.len();
        let mut inhabited = vec![false; n];
        loop {
            let mut changed = false;
            for ix in 0..n {
                let v = UVar(ix);
                if self.get_canonical_uvar(v) != v || inhabited[ix] {
                    continue;
                }
                if self.var_inhabited_step(v, &inhabited) {
                    inhabited[ix] = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        (0..n)
            .map(|ix| !inhabited[self.get_canonical_uvar(UVar(ix)).0])
            .collect()
    }

    /// One step of [`TypeChecker::compute_void_table`]: whether canonical `v` is inhabited, given the current marking.
    fn var_inhabited_step(&self, v: UVar, inhabited: &[bool]) -> bool {
        let var_inhabited = |w: &UVar| inhabited[self.get_canonical_uvar(*w).0];
        match &self.constraints[v.0] {
            Constraints::Indefinite => true,
            Constraints::Variant(vmid) => self
                .varmaps
                .get_varmap(*vmid)
                .iter()
                .any(|(_, ut)| self.utype_inhabited_step(ut, inhabited)),
            Constraints::Invariant(constraint) => match constraint {
                Constraint::Equiv(ut) => self.utype_inhabited_step(ut, inhabited),
                Constraint::Elem(..) | Constraint::NumTree(..) | Constraint::OrdKey => true,
                Constraint::Proj(proj_shape) => match proj_shape {
                    ProjShape::TupleWith(ix_vars) => ix_vars.values().all(var_inhabited),
                    ProjShape::RecordWith(fld_vars) => fld_vars.values().all(var_inhabited),
                    ProjShape::SeqOf(elem) => var_inhabited(elem),
                    ProjShape::OptOf(..) => true,
                },
            },
        }
    }

    /// Helper for [`TypeChecker::var_inhabited_step`] over an arbitrarily-nested `UType`.
    ///
    /// Mirrors [`Expansion::instantiates_void`] (negated), including its treatment of `Seq(Empty)` as void.
    fn utype_inhabited_step(&self, ut: &UType, inhabited: &[bool]) -> bool {
        match ut {
            UType::Empty => false,
            UType::Var(w) => inhabited[self.get_canonical_uvar(*w).0],
            UType::Tuple(ts) => ts.iter().all(|t| self.utype_inhabited_step(t, inhabited)),
            UType::Record(fs) => fs
                .iter()
                .all(|(_, t)| self.utype_inhabited_step(t, inhabited)),
            UType::Seq(t, _) => self.utype_inhabited_step(t, inhabited),
            UType::Hole
            | UType::ViewObj
            | UType::Int(..)
            | UType::Base(..)
            | UType::Option(..)
            | UType::PhantomData(..) => true,
        }
    }

    fn expand_union(&self, vmid: VMId) -> Expansion {
        let vm = self.varmaps.get_varmap(vmid);
        let mut branches = BTreeMap::new();
        for (label, branch_t) in vm.iter() {
            let var = WHNFSolution::coerce(&branch_t);
            // NOTE - only add a variant to the union-type if its inner type is inhabitable
            if !self.is_empty_var(var) {
                branches.insert(label.clone(), var);
            }
        }
        Expansion::Union(branches)
    }
}
