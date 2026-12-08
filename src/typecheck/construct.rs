use super::*;

// SECTION - Construction and instantiation in the meta-context
impl TypeChecker {
    /// Constructs a typechecker with initially 0 meta-variables.
    pub fn new() -> Self {
        Self {
            constraints: Vec::new(),
            aliases: Vec::new(),
            varmaps: VarMapMap::new(),
            level_vars: HashMap::new(),
            void_table: OnceCell::new(),
            nominal_cycles_only: true,
            pending_recs: Vec::new(),
            pending_cast_defaults: Vec::new(),
            // sub_extension: EmbeddedResolver::new(),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    /// Returns the number of individual `UVar`s in the meta-context of `self`.
    ///
    /// May panic in debug builds if, for any reason, the internal state has diverged
    /// (i.e. different numbers of aliases and constraints).
    pub fn size(&self) -> usize {
        if cfg!(debug_assertions) {
            self.check_uvar_sanity();
        }
        self.constraints.len()
    }

    /// Instantiates a new [`VarMap`] object in the typechecker meta-context and returns an identifier pointing to it.
    pub(super) fn init_varmap(&mut self) -> VMId {
        self.varmaps.get_new_id()
    }

    /// Instantiates a new UVar and immediately equates it with a specified UType
    ///
    /// Useful primarily for preserving traversal-order requirements for down-the-line association with
    /// otherwise untyped Format-tree nodes
    ///
    /// This should never return `Err(_)` unless something catastrophic has happened, or it was called
    /// with an improper `UType` (e.g. one that references an out-of-range UVar at the time it was constructed)
    pub(super) fn init_var_simple(&mut self, typ: UType) -> TCResult<(UVar, Rc<UType>)> {
        let newvar = self.get_new_uvar();
        let rc = Rc::new(typ);
        let constr = Constraint::Equiv(rc.clone());
        self.unify_var_constraint(newvar, constr)?;
        Ok((newvar, rc))
    }

    /// Instantiates a new UVar with no known constraints or aliases, returning it by-value
    pub(super) fn get_new_uvar(&mut self) -> UVar {
        let ret = UVar(self.constraints.len());
        self.constraints.push(Constraints::new());
        self.aliases.push(Alias::new());
        ret
    }

    /// Same as [`get_new_uvar`](Self::get_new_uvar), but additionally informs the initial constraints to indicate that the type
    /// must be numeric
    pub(super) fn get_new_uvar_numtree(&mut self) -> UVar {
        let var = self.get_new_uvar();
        let constr = Constraint::NumTree(IntSet::ZAny);
        self.unify_var_constraint(var, constr).unwrap();
        var
    }

    fn infer_var_scope_pattern(
        &mut self,
        pat: &Pattern,
        scope: &mut UMultiScope<'_>,
    ) -> TCResult<UVar> {
        match pat {
            Pattern::Binding(name) => {
                let var = self.get_new_uvar();
                scope.push(name.clone(), var);
                Ok(var)
            }
            Pattern::Wildcard => {
                let var = self.get_new_uvar();
                Ok(var)
            }
            Pattern::Bool(_) => {
                let var = self.init_var_simple(UType::Base(BaseType::Bool))?.0;
                Ok(var)
            }
            Pattern::U8(_) => {
                let var = self.init_var_simple(UType::Base(BaseType::U8))?.0;
                Ok(var)
            }
            Pattern::U16(_) => {
                let var = self.init_var_simple(UType::Base(BaseType::U16))?.0;
                Ok(var)
            }
            Pattern::U32(_) => {
                let var = self.init_var_simple(UType::Base(BaseType::U32))?.0;
                Ok(var)
            }
            Pattern::U64(_) => {
                let var = self.init_var_simple(UType::Base(BaseType::U64))?.0;
                Ok(var)
            }
            Pattern::Int(bounds) => {
                let var = self.get_new_uvar();
                let width = bounds.min_required_width();
                self.unify_var_baseset(var, BaseSet::U(UintSet::at_least(width)))?;
                Ok(var)
            }
            Pattern::ZConst(n) => {
                let var = self.get_new_uvar();
                let c = inference::Constraint::Encompasses(ZBounds::singleton(n.clone()));
                let mut iset = PrimIntSet::ANY;
                for p in crate::numeric::elaborator::PRIM_INTS {
                    if c.is_satisfied_by(IntType::Prim(p)) == Some(false) {
                        iset.remove(p);
                    }
                }
                self.unify_var_intset(var, IntSet::Z(iset))?;
                Ok(var)
            }
            Pattern::ZRange(bounds) => {
                let var = self.get_new_uvar();
                let c = inference::Constraint::Encompasses(bounds.clone());
                let mut iset = PrimIntSet::ANY;
                for p in crate::numeric::elaborator::PRIM_INTS {
                    if c.is_satisfied_by(IntType::Prim(p)) == Some(false) {
                        iset.remove(p);
                    }
                }
                self.unify_var_intset(var, IntSet::Z(iset))?;
                Ok(var)
            }
            Pattern::Char(_) => {
                let var = self.init_var_simple(UType::Base(BaseType::Char))?.0;
                Ok(var)
            }
            Pattern::Tuple(pats) => {
                let tuple_var = self.get_new_uvar();
                let mut elem_vars = Vec::with_capacity(pats.len());
                for p in pats.iter() {
                    let pvar = self.infer_var_scope_pattern(p, scope)?;
                    elem_vars.push(Rc::new(UType::Var(pvar)));
                }
                self.unify_var_utype(tuple_var, Rc::new(UType::Tuple(elem_vars)))?;
                Ok(tuple_var)
            }
            Pattern::Variant(vname, inner) => {
                let newvar = self.get_new_uvar();
                let inner_var = self.infer_var_scope_pattern(inner.as_ref(), scope)?;
                self.add_uvar_variant(newvar, vname.clone(), Rc::new(UType::Var(inner_var)))?;
                Ok(newvar)
            }
            Pattern::Seq(elts) => {
                let seq_uvar = self.get_new_uvar();
                let elem_uvar = self.get_new_uvar();
                for elt in elts.iter() {
                    let elt_uvar = self.infer_var_scope_pattern(elt, scope)?;
                    self.unify_var_pair(elem_uvar, elt_uvar)?;
                }
                self.unify_var_utype(
                    seq_uvar,
                    Rc::new(UType::seq(Rc::new(UType::Var(elem_uvar)))),
                )?;
                Ok(seq_uvar)
            }
            Pattern::Option(opt) => {
                let outer_var = self.get_new_uvar();
                let inner_var = if let Some(inner) = opt.as_ref() {
                    self.infer_var_scope_pattern(inner, scope)?
                } else {
                    self.get_new_uvar()
                };
                self.unify_var_utype(
                    outer_var,
                    Rc::new(UType::Option(Rc::new(UType::Var(inner_var)))),
                )?;
                Ok(outer_var)
            }
        }
    }

    pub(super) fn unify_utype_format_match_case(
        &mut self,
        head_t: Rc<UType>,
        pat: &Pattern,
        rhs_var: UVar,
        rhs_format: &Format,
        ctxt: Ctxt<'_>,
    ) -> TCResult<()> {
        let mut child = UMultiScope::new(ctxt.scope);
        let pvar = self.infer_var_scope_pattern(pat, &mut child)?;
        let tmp = child.clone();
        let new_scope = UScope::Multi(&tmp);
        let new_ctxt = ctxt.with_scope(&new_scope);
        let local_rhs_var = self.infer_var_format(rhs_format, new_ctxt)?;
        let _tmp = (
            "unify_utype_format_match_case",
            pvar,
            format!("{:?}", head_t),
        );
        try_with!( self.unify_var_utype(pvar, head_t) => _tmp );
        self.unify_var_pair(rhs_var, local_rhs_var)?;
        Ok(())
    }

    pub(super) fn unify_utype_expr_match_case<'a>(
        &mut self,
        head_t: Rc<UType>,
        pat: &Pattern,
        rhs_var: UVar,
        rhs_expr: &Expr,
        scope: &'a UScope<'a>,
    ) -> TCResult<()> {
        let mut child = UMultiScope::new(scope);
        let pvar = self.infer_var_scope_pattern(pat, &mut child)?;
        let tmp = child.clone();
        let new_scope = UScope::Multi(&tmp);
        let local_rhs_var = self.infer_var_expr(rhs_expr, &new_scope)?;
        let _tmp = ("unify_utype_expr_match_case", pvar, format!("{:?}", head_t));
        try_with!(self.unify_var_utype(pvar, head_t) => _tmp);
        self.unify_var_pair(rhs_var, local_rhs_var)?;
        Ok(())
    }

    /// Converts a `UType` to Weak Head-Normal Form `VType` by unchaining as many meta-variables as required, after performing
    /// a sanity check to eliminate potential infinite types from consideration.
    ///
    /// Will avoid panicking at all costs, even if it requires returning a non-WHNF variable.
    ///
    /// # Panics
    ///
    /// Will only ever panic if `t` is an infinite type.
    pub(super) fn to_whnf_vtype(&self, t: Rc<UType>) -> VType {
        assert!(!self.is_infinite_type(t.clone()));
        match t.as_ref() {
            UType::Var(v) => {
                let v0 = self.get_canonical_uvar(*v);
                match &self.constraints[v0.0] {
                    Constraints::Invariant(Constraint::Equiv(ut)) => self.to_whnf_vtype(ut.clone()),
                    Constraints::Invariant(Constraint::Elem(bs)) => VType::Base(*bs),
                    Constraints::Invariant(Constraint::OrdKey) => VType::Base(BaseSet::UAny),
                    Constraints::Invariant(Constraint::Proj(ps)) => self.proj_shape_to_vtype(ps),
                    Constraints::Invariant(Constraint::NumTree(is)) => VType::Int(*is),
                    Constraints::Variant(vmid) => VType::IndefiniteUnion(*vmid),
                    Constraints::Indefinite => VType::Abstract(v0.into()),
                }
            }
            _ => VType::Abstract(t),
        }
    }

    pub(super) fn unify_var_valuetype_union<'a>(
        &mut self,
        var: UVar,
        branches: impl IntoIterator<Item = (&'a Label, &'a ValueType)> + 'a,
    ) -> TCResult<()> {
        for (lbl, branch_vt) in branches.into_iter() {
            let ut = if let Some(ut) = UType::from_valuetype(branch_vt) {
                Rc::new(ut)
            } else {
                let branch_var = self.get_new_uvar();
                self.unify_var_valuetype(branch_var, branch_vt)?;
                branch_var.into()
            };
            self.add_uvar_variant(var, lbl.clone(), ut)?;
        }
        Ok(())
    }

    /// `placeholder`, if supplied, is reused as the level's cache entry while its body is being
    /// recursively inferred, rather than allocating a fresh `UVar` for that purpose - the latter
    /// would desynchronize `Elaborator`'s lockstep index-counting (`Elaborator::next_index`),
    /// which assumes exactly as many `UVar`s are allocated here as indices it increments while
    /// walking the same format, with no allowance for additional unaccounted-for allocations.
    /// Callers that already have such a `UVar` on hand (i.e. `Format::ItemVar`'s own `newvar`)
    /// should supply it; the fallback allocation path is for callers that run no `Elaborator`
    /// afterwards (i.e. [`TypeChecker::solve_batch_types`]).
    pub(super) fn infer_var_format_level(
        &mut self,
        level: usize,
        ctxt: Ctxt<'_>,
        placeholder: Option<UVar>,
    ) -> TCResult<UVar> {
        if let Some(ret) = self.level_vars.get(&level) {
            return Ok(*ret);
        }
        // Reserve the level's cache entry *before* recursing into its own format body, so that a
        // self-reference reached during that recursion (which can only ever occur inside a
        // `Format::Phantom`, the one place `ItemVar` may validly name its own not-yet-resolved
        // level) resolves to this placeholder instead of re-entering this same call and
        // recursing without bound. Once the real result is known, it is unified with the
        // placeholder, so anything that observed the placeholder in the meantime ends up
        // equated with the real type regardless.
        let placeholder = placeholder.unwrap_or_else(|| self.get_new_uvar());
        self.level_vars.insert(level, placeholder);
        let ret = self.infer_var_format(ctxt.module.get_format(level), ctxt)?;
        self.unify_var_pair(placeholder, ret)?;
        // A self-reference in the body closes its cycle only here, through a var-var
        // unification, which (unlike `unify_utype`'s `Var`-vs-shape cases) runs no occurs-check.
        self.occurs(placeholder)?;
        Ok(placeholder)
    }

    pub(super) fn infer_var_view_format(
        &mut self,
        view_format: &ViewFormat,
        ctxt: Ctxt<'_>,
    ) -> TCResult<UVar> {
        match view_format {
            ViewFormat::CaptureBytes(len) => {
                let newvar = self.get_new_uvar();
                let len_var = self.infer_var_expr(len, ctxt.scope)?;
                self.unify_var_baseset(len_var, BaseSet::UAny)?;
                // REVIEW - should we have a special UType for captured View-window reads?
                self.unify_var_utype(
                    newvar,
                    Rc::new(UType::seq_view(Rc::new(UType::Base(BaseType::U8)))),
                )?;
                Ok(newvar)
            }
            ViewFormat::ReadArray(len, kind) => {
                let newvar = self.get_new_uvar();
                let len_var = self.infer_var_expr(len, ctxt.scope)?;
                self.unify_var_baseset(len_var, BaseSet::U(UintSet::ANY))?;
                let elem_t = match kind {
                    FixedReadKind::Base(kind) => Rc::new(match BaseNumType::from(*kind) {
                        BaseNumType::Unsigned(bt) => UType::Base(bt),
                        BaseNumType::Signed(sit) => UType::Int(IntType::from(sit)),
                    }),
                    FixedReadKind::FixedFormat(format_ref) => {
                        let level = format_ref.get_level();
                        let format = ctxt.module.get_format(level);
                        // Validate that `format` is eligible to be read via a strided
                        // `ReadArray` -- i.e. that it is fixed-size and composed entirely of
                        // primitive base-kind fields. This is a precondition enforced on
                        // construction (mirroring `Format::to_record_format`'s `.unwrap()`),
                        // not a recoverable `TCError`, since it can only be violated by
                        // constructing a `FixedReadKind::FixedFormat` around an ineligible
                        // `FormatRef` directly (`helper::read_array` cannot check this itself,
                        // as it has no `&FormatModule` access).
                        analyze_fixed_shape(ctxt.module, *format_ref).unwrap_or_else(|e| {
                            panic!(
                                "format `{}` is not eligible for FixedFormat ReadArray: {e}",
                                ctxt.module.get_name(level),
                            )
                        });
                        // The level-var already reflects the (regular, non-fixed-size-aware)
                        // value-type of the referenced format, exactly as `Format::ItemVar`
                        // computes it -- reuse it rather than re-deriving from `ValueType`.
                        //
                        // Unlike `Format::ItemVar`, this bypasses `infer_var_format_level`'s
                        // self-reference guard entirely rather than threading a `UVar` through
                        // its `placeholder` parameter: the `analyze_fixed_shape` call above
                        // already proves `level`'s body is a flat record of primitive base-kind
                        // fields with no `Format::ItemVar`/`Format::Phantom` anywhere inside it,
                        // so it can never recurse into itself (or into anything else still being
                        // inferred further up the call stack) and the guard has nothing to do.
                        // Reserving a placeholder anyway would allocate an extra `UVar` with no
                        // matching `next_index` increment on the `Elaborator` side -- its mirror-
                        // image `elaborate_kind` FixedFormat arm reserves no index of its own,
                        // only whatever `level`'s own body-walk costs -- desynchronizing the
                        // lockstep invariant `infer_var_format_level`'s doc comment describes.
                        let level_var = if let Some(v) = self.level_vars.get(&level) {
                            *v
                        } else {
                            let ret = self.infer_var_format(format, ctxt)?;
                            self.level_vars.insert(level, ret);
                            ret
                        };
                        Rc::new(UType::Var(level_var))
                    }
                };
                // REVIEW - should we have a special UType for captured View-window reads?
                self.unify_var_utype(
                    newvar,
                    // REVIEW - how do we distinguish CaptureBytes (seq_view ~> &'a [u8]) from ReadArray (seq_view ~> ReadArray<'a, K>)?
                    Rc::new(UType::seq_array(elem_t)),
                )?;
                Ok(newvar)
            }
            ViewFormat::ReifyView => {
                let (newvar, _) = self.init_var_simple(UType::ViewObj)?;
                Ok(newvar)
            }
        }
    }

    pub(super) fn infer_var_dyn_format(
        &mut self,
        dynf: &DynFormat,
        ctxt: Ctxt<'_>,
    ) -> TCResult<UVar> {
        match dynf {
            DynFormat::Huffman(code_lengths, opt_values_expr) => {
                let newvar = self.get_new_uvar();
                let codes_var = self.infer_var_expr(code_lengths, ctxt.scope)?;
                let code_var = self.get_new_uvar();

                // unify on expected type of Seq<u8> | Seq<u16>
                self.unify_var_proj_elem(codes_var, code_var)?;
                self.unify_var_constraint(code_var, Constraint::Elem(BaseSet::U(UintSet::SHORT8)))?;

                if let Some(values_expr) = opt_values_expr {
                    let values_var = self.infer_var_expr(values_expr, ctxt.scope)?;
                    let value_var = self.get_new_uvar();

                    self.unify_var_proj_elem(values_var, value_var)?;
                    self.unify_var_constraint(
                        value_var,
                        Constraint::Elem(BaseSet::U(UintSet::SHORT8)),
                    )?;
                }

                self.unify_var_constraint(
                    newvar,
                    Constraint::Elem(BaseSet::U(UintSet::any_default(BitWidth::Bits16))),
                )?;
                Ok(newvar)
            }
        }
    }

    pub(super) fn traverse_view_expr(&mut self, view: &ViewExpr, ctxt: Ctxt<'_>) -> TCResult<()> {
        match view {
            ViewExpr::Var(ident) => {
                if ctxt.views.includes_name(ident) {
                    Ok(())
                } else {
                    Err(TCError::from(TCErrorKind::MissingView(ident.clone())))
                }
            }
            ViewExpr::Offset(base, offs) => {
                self.traverse_view_expr(base.as_ref(), ctxt)?;
                let v_offs = self.infer_var_expr(offs, ctxt.scope)?;
                self.unify_var_baseset(v_offs, BaseSet::UAny)?;
                Ok(())
            }
        }
    }

    /// Attempts to coerce `prim` to a member of `bs` and returns a constraint `c` if successful, or an error otherwise.
    pub(super) fn unify_primint_baseset(prim: PrimInt, bs: BaseSet) -> TCResult<Constraint> {
        if bs.is_empty() {
            return Err(CrossLayerNumericError::EmptyBase.into());
        }

        let ps = IntSet::try_from_base_set(bs)?;
        if !ps.contains(prim) {
            return Err(CrossLayerNumericError::PrimNotInBaseSet(prim, bs).into());
        } else {
            Ok(Constraint::NumTree(IntSet::Single(prim)))
        }
    }
}
// !SECTION
