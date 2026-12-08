use super::*;

// SECTION - checks and maintenance of invariants of the meta-context
impl TypeChecker {
    /// Performs a runtime assertion that the number of known UVars is agreed upon by all fields that track
    /// their expected properties.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn check_uvar_sanity(&self) {
        assert_eq!(self.constraints.len(), self.aliases.len());
    }

    #[cfg(any())]
    /// Given a `TVar` `tree_v` representing a numeric tree, and the set of `UVar`s that the associated
    /// numeric-tree depends on, determines whether the dependency-graph is non-cyclic, and therefore soluble.
    ///
    /// A cycle is formed whenever a num-tree transitively depends on its own root-type.
    pub fn is_non_cyclic(&self, tree_v: TVar, deps: &BTreeSet<UVar>) -> bool {
        if deps.is_empty() {
            true
        } else {
            let mut graph = DepGraph::new(tree_v);
            let path = DepPath::new();
            self.tree_occurs(tree_v, deps, &mut graph, path).is_ok()
        }
    }

    #[cfg(any())]
    /// Helper for [`TypeChecker::is_non_cyclic`].
    ///
    /// Searches the constraints over a set of `UVar`s to find any implied dependencies on `tree_v`,
    /// or on any secondary trees within `trees`.
    fn tree_occurs(
        &self,
        tree_var: TVar,
        deps: &BTreeSet<UVar>,
        graph: &mut DepGraph,
        path: DepPath,
    ) -> TCResult<()> {
        for v in deps.iter() {
            let v = self.get_canonical_uvar(*v);
            let mut local = path.clone();
            local.push_link((tree_var, v));
            self.check_cycle_in_constraints(v, graph, local, &self.constraints[v.0])?;
        }
        Ok(())
    }

    #[cfg(any())]
    fn check_cycle_in_constraints(
        &self,
        v: UVar,
        graph: &mut DepGraph,
        path: DepPath,
        constraints: &Constraints,
    ) -> TCResult<()> {
        match constraints {
            Constraints::Indefinite => Ok(()),
            Constraints::Variant(_v) => unreachable!(
                "tree-var {} should not depend on variant constraints ({_v})",
                path.deepest_tree(graph.origin)
            ),
            Constraints::Invariant(c) => match c {
                Constraint::Equiv(utype) => self.check_cycle_in(v, graph, path, utype),
                Constraint::Elem(..) => Ok(()),
                Constraint::Proj(_proj) => unreachable!(
                    "tree-var {} should not depend on projective constraint ({_proj:?})",
                    path.deepest_tree(graph.origin)
                ),
            },
        }
    }

    #[cfg(any())]
    fn check_cycle_in(
        &self,
        v: UVar,
        graph: &mut DepGraph,
        path: DepPath,
        t: impl AsRef<UType>,
    ) -> TCResult<()> {
        match t.as_ref() {
            UType::Hole | UType::Empty | UType::Base(_) => Ok(()),
            UType::TreeRoot(tree) => {
                let is_new = graph.add_path(*tree, path.clone())?;
                if is_new {
                    let deps = self.sub_extension.get_dependencies(*tree);
                    self.tree_occurs(*tree, deps, graph, path)
                } else {
                    Ok(())
                }
            }
            &UType::Var(v1) => {
                unreachable!("alias-equivalence {v}={v1} found while checking for cycles");
            }
            UType::ViewObj
            | UType::Tuple(..)
            | UType::Record(..)
            | UType::Seq(..)
            | UType::Option(..)
            | UType::PhantomData(..) => {
                unreachable!(
                    "tree-var {} should not depend on non-numeric type ({:?})",
                    path.deepest_tree(graph.origin),
                    t.as_ref()
                );
            }
        }
    }

    /// Returns `true` if `t` describes an infinite type, considering
    /// tautologies only in recursive calls
    ///
    /// Does not bother to check any variables other than v while traversing
    /// `t`, as those should be ruled out by a theoretical inductive hypothesis
    pub fn is_infinite_type(&self, t: Rc<UType>) -> bool {
        match t.as_ref() {
            UType::Empty | UType::Base(..) => false,
            UType::Var(v) => self.occurs(*v).is_err(),
            _ => t.iter_embeds().any(|sub_t| self.is_infinite_type(sub_t)),
        }
    }

    /// Performs an occurs-check for early detection of infinite types.
    ///
    /// A self-reference is representable in generated Rust code only if the cycle passes through
    /// a nominal type - a `Record` (generated struct) or a union arm (generated enum) - at which
    /// codegen can close it with a `Box`. A cycle through only `Tuple`/`Seq`/`Option` positions
    /// would need a recursive type alias (e.g. `type X = (u8, Option<Box<X>>)`, or even
    /// `type X = Vec<X>`), which Rust does not allow, so it is reported as an infinite type. With
    /// `nominal_cycles_only` unset, `Tuple`/`Seq`/`Option` positions count as indirection too, and
    /// only a cycle with no intervening type constructor at all is rejected. See
    /// [`Self::occurs_in`]/[`Self::occurs_in_constraints`] for where indirection is tracked.
    pub fn occurs(&self, v: UVar) -> TCResult<()> {
        self.occurs_in_constraints(v, &self.constraints[v.0], false, &mut HashSet::new())
    }

    /// The `indirected` flag for the contents of a `Tuple`/`Seq`/`Option` position reached with
    /// `indirected` (see [`Self::occurs`]).
    fn anon_indirected(&self, indirected: bool) -> bool {
        indirected || !self.nominal_cycles_only
    }

    /// Low-level helper for [`TypeChecker::occurs`] for recursive, possibly iterative occurs-checks within a
    /// [`Constraints`] object that was encountered during the expansion of the original UVar association.
    ///
    /// `indirected` is `true` once the walk (since the check for `v` began) has crossed a
    /// nominal boundary - a `Record` position (tracked in [`Self::occurs_in`] and via
    /// `ProjShape::RecordWith`) or a `Constraints::Variant`'s labeled union-arm (tracked here). It
    /// is threaded through unchanged across `Tuple`/`Seq`/`Option` positions (anonymous types,
    /// which give a cycle nothing to be named through; see [`Self::anon_indirected`]) and across a
    /// plain `Constraint::Equiv` (direct type equivalence, not an embedding, same as
    /// `Var`-forwarding). `visited` is keyed by `(canonical constraint index, indirected)` and
    /// threaded through the whole walk without resetting at indirection
    /// boundaries, so a legitimate, already-indirected cycle reached while searching for `v` can't
    /// loop forever (this only becomes reachable at all once this generalization allows an
    /// indirected cycle to be constructed in the first place - previously `occurs_in`'s blanket
    /// rejection of every self-alias meant no such cycle, other than the separately-exempted
    /// `PhantomData` case below, could ever exist).
    fn occurs_in_constraints(
        &self,
        v: UVar,
        cs: &Constraints,
        indirected: bool,
        visited: &mut HashSet<(UVar, bool)>,
    ) -> TCResult<()> {
        match cs {
            Constraints::Indefinite => Ok(()),
            Constraints::Variant(vmid) => {
                let vm = self.varmaps.get_varmap(*vmid);
                for (_label, inner) in vm.iter() {
                    // A labeled union-arm is itself an indirection boundary - real doodle has no
                    // `UType::Union` variant; sum-type-ness lives here, in `Constraints`, not in
                    // `UType`'s own shape - so this is the "enum variant behind a tag" analog of
                    // `UType::Record` below, not a plain forwarding step.
                    self.occurs_in(v, inner.clone(), true, visited)?;
                }
                Ok(())
            }
            Constraints::Invariant(c) => match c {
                Constraint::Elem(_) | Constraint::NumTree(_) | Constraint::OrdKey => Ok(()),
                // Direct type-equivalence, not an embedding - carries `indirected` through
                // unchanged, same as plain `Var`-forwarding in `occurs_in` below.
                Constraint::Equiv(t) => self.occurs_in(v, t, indirected, visited),
                Constraint::Proj(p) => match p {
                    ProjShape::TupleWith(ix_vars) => {
                        let indirected = self.anon_indirected(indirected);
                        for (_ix, var) in ix_vars.iter() {
                            self.occurs_in(v, Rc::<UType>::from(*var), indirected, visited)?;
                        }
                        Ok(())
                    }
                    ProjShape::RecordWith(fld_vars) => {
                        for (_lbl, var) in fld_vars.iter() {
                            self.occurs_in(v, Rc::<UType>::from(*var), true, visited)?;
                        }
                        Ok(())
                    }
                    ProjShape::SeqOf(elem_v) => {
                        let indirected = self.anon_indirected(indirected);
                        self.occurs_in(v, Rc::<UType>::from(*elem_v), indirected, visited)
                    }
                    ProjShape::OptOf(param_v) => {
                        let indirected = self.anon_indirected(indirected);
                        self.occurs_in(v, Rc::<UType>::from(*param_v), indirected, visited)
                    }
                },
            },
        }
    }

    /// Performs an 'occurs-check' that determines if a variable `v` occurs in a [`UType`] `t`, used
    /// for detecting infinite types. See [`Self::occurs_in_constraints`]'s docs for `indirected`
    /// and `visited`'s roles.
    fn occurs_in(
        &self,
        v: UVar,
        t: impl AsRef<UType>,
        indirected: bool,
        visited: &mut HashSet<(UVar, bool)>,
    ) -> TCResult<()> {
        match t.as_ref() {
            UType::Hole | UType::Empty | UType::ViewObj | UType::Int(..) | UType::Base(_) => Ok(()),
            &UType::Var(v1) => {
                if self.is_aliased(v, v1) {
                    if indirected {
                        Ok(())
                    } else {
                        Err(TCErrorKind::InfiniteType(v, self.constraints[v.0].clone()).into())
                    }
                } else {
                    let c_ix = self.aliases[v1.0].as_backref().unwrap_or(v1.0);
                    if !visited.insert((UVar(c_ix), indirected)) {
                        return Ok(());
                    }
                    self.occurs_in_constraints(v, &self.constraints[c_ix], indirected, visited)
                }
            }
            UType::Tuple(ts) => {
                let indirected = self.anon_indirected(indirected);
                for t in ts.iter() {
                    self.occurs_in(v, t.clone(), indirected, visited)?;
                }
                Ok(())
            }
            UType::Record(fs) => {
                for (_lbl, t) in fs.iter() {
                    self.occurs_in(v, t.clone(), true, visited)?;
                }
                Ok(())
            }
            UType::Seq(inner, _) | UType::Option(inner) => {
                let indirected = self.anon_indirected(indirected);
                self.occurs_in(v, inner.clone(), indirected, visited)
            }
            // As in `UType::iter_embeds`: PhantomData is reference-only, so a self-reference
            // reached only through it (as with `Format::Phantom`/`define_format_phantom_rec`)
            // does not constitute an infinite type, and must not be walked into here - doing so
            // would recurse without bound around the same self-referential cycle that
            // `iter_embeds`/`is_infinite_type` already know to treat as opaque. Unlike the
            // `Record` case above, this is a blanket exemption rather than an indirection
            // boundary: `Format::Phantom` content is never actually decoded,
            // so its representability as a finite Rust type is moot, not merely satisfied.
            UType::PhantomData(..) => Ok(()),
        }
    }

    /// Attempts to add a new variant to the implied partial union-type of an existing metavariable.
    ///
    /// Returns `Ok(())` if successful.
    /// Returns `Err(e)` if unification with an identically named, pre-existing variant returned the unification error `e`.
    ///
    /// # Panics
    ///
    /// Will panic if called on a uix value (index stored within a UVar) corresponding to [`Constraints::Invariant`]
    /// constraints-object.
    pub(super) fn add_uvar_variant(
        &mut self,
        v: UVar,
        cname: Label,
        inner: Rc<UType>,
    ) -> TCResult<()> {
        // find the canonical uvar
        let cv = self.get_canonical_uvar(v);

        // update the canonical uvar constraints
        let constraints = &self.constraints[cv.0];
        match constraints {
            Constraints::Indefinite => {
                let id = self.init_varmap();
                let vm = self.varmaps.as_inner_mut().entry(id.0).or_default();
                vm.insert(cname, inner);
                self.set_uvar_vmid(cv, id)?;
                // update all forward-references to point to the same varmap
                let fwd_refs = self.aliases[cv.0].iter_fwd_refs().collect::<Vec<usize>>();
                for ix in fwd_refs.into_iter() {
                    self.set_uvar_vmid(UVar(ix), id)?;
                }
                Ok(())
            }
            Constraints::Variant(vmid) => {
                let id = *vmid;
                let vm = self.varmaps.get_varmap(id);
                if let Some(prior) = vm.get(&cname) {
                    let updated = try_with!( self.unify_utype(prior.clone(), inner) => ("add_uvar_variant", v, cname) );
                    if updated.as_ref() != self.varmaps.get_varmap(id).get(&cname).unwrap().as_ref()
                    {
                        self.varmaps.get_varmap_mut(id).insert(cname, updated);
                    }
                } else {
                    self.varmaps.get_varmap_mut(*vmid).insert(cname, inner);
                }
                Ok(())
            }
            Constraints::Invariant(_) => {
                panic!("Cannot add constraint to invariant constraints object (index: {v})")
            }
        }
    }

    /// Attempt to establish a unification between an existing metavariable and a VarMap Identifier (VMId).
    ///
    /// Only meant to be called by [`TypeChecker::add_uvar_variant`] under the contition that `uvar` or its canonical alias is ascribed `Constraints::Indefinite`.
    fn set_uvar_vmid(&mut self, uvar: UVar, vmid: VMId) -> TCResult<()> {
        assert!(
            self.varmaps.as_inner().contains_key(&vmid.0),
            "set_uvar_vmid called on missing VMId {vmid}"
        );
        let constraints = &mut self.constraints[uvar.0];
        match constraints {
            Constraints::Variant(other) => {
                if other.0 == vmid.0 {
                    log::error!(
                        "uvar {uvar} already points to VMId {vmid}; soft error, may be upgrade to panic in future"
                    );
                    Ok(())
                } else {
                    unreachable!(
                        "uvar {uvar} already points to VMId {other}; cannot point to VMId {vmid}"
                    )
                }
            }
            Constraints::Invariant(orig) => Err(TCErrorKind::VarianceMismatch(
                uvar,
                vmid,
                self.varmaps.get_varmap(vmid).clone(),
                orig.clone(),
                Polarity::PriorVariant,
            )
            .into()),
            Constraints::Indefinite => {
                *constraints = Constraints::Variant(vmid);
                Ok(())
            }
        }
    }
}
// !SECTION
