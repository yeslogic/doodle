use super::*;

// SECTION - Pairwise unification steps
impl TypeChecker {
    /// Attempts to add a direct (non-Variant) constraint to an existing, possibly recently-created UVar
    ///
    /// Will panic if the UVar is pointing to a Variant Constraints structure and therefore cannot have
    /// any constraints added to it directly, but will not otherwise attempt to check for mutual satisfiability
    /// with other constraints on that variable, or any other it is aliased or equated to.
    pub(super) fn unify_var_constraint(
        &mut self,
        uvar: UVar,
        constraint: Constraint,
    ) -> TCResult<Constraint> {
        let can_ix = self.get_canonical_uvar(uvar).0;

        match &self.constraints[can_ix] {
            Constraints::Indefinite => {
                let ret = constraint.clone();
                self.constraints[can_ix] = Constraints::Invariant(constraint);
                Ok(ret)
            }
            Constraints::Variant(vmid) => Err(TCErrorKind::VarianceMismatch(
                uvar,
                *vmid,
                self.varmaps.get_varmap(*vmid).clone(),
                constraint,
                Polarity::PriorInvariant,
            )
            .into()),
            Constraints::Invariant(prior) => {
                let c1 = prior.clone();
                if c1 == constraint {
                    return Ok(c1);
                }
                let _tmp = (
                    "unify_var_constraint@Invariant",
                    format!("{uvar} {prior}"),
                    format!("{uvar} {constraint}"),
                );
                let ret = try_with!( self.unify_constraint_pair(c1, constraint) => _tmp );
                self.constraints[can_ix] = Constraints::Invariant(ret.clone());
                Ok(ret)
            }
        }
    }

    /// Unifies according to `?i ~ Tuple(..., ?j, ...?)`, with `tuple_var` on the lhs and `ix_var` on the rhs
    /// of the metavariable equation, with `ix_var` occurring at index `ix` of the tuple being projected.
    pub(super) fn unify_var_proj_index(
        &mut self,
        tuple_var: UVar,
        ix: usize,
        ix_var: UVar,
    ) -> TCResult<()> {
        let can_v = self.get_canonical_uvar(tuple_var);
        // A vacuous constraint (`Equiv` of `Hole` or `Empty`, the type of `Format::Fail`) is
        // equivalent to `Indefinite` (as in `transfer_constraints`), and is solved as one
        if let Constraints::Invariant(c) = &self.constraints[can_v.0]
            && c.is_vacuous()
        {
            self.constraints[can_v.0] = Constraints::Indefinite;
        }
        match &mut self.constraints[can_v.0] {
            Constraints::Indefinite => {
                let mut proj = ProjShape::new_tuple();
                proj.as_tuple_mut().insert(ix, ix_var);
                self.unify_var_constraint(tuple_var, Constraint::Proj(proj))?;
                Ok(())
            }
            Constraints::Variant(_) => unreachable!("cannot solve tuple projection on union"),
            Constraints::Invariant(c) => match c {
                Constraint::Elem(_) => unreachable!("cannot solve tuple projection on base-set"),
                Constraint::OrdKey => Err(UnificationError::Unsatisfiable(
                    Constraint::OrdKey,
                    Constraint::Proj(ProjShape::TupleWith(BTreeMap::from([(ix, ix_var)]))),
                )
                .into()),
                Constraint::NumTree(_) => unreachable!("cannot solve tuple projection on int-set"),
                Constraint::Equiv(ut) => match ut.as_ref() {
                    UType::Tuple(ts) => {
                        assert!(ts.len() > ix);
                        let type_at_ix = ts[ix].clone();
                        self.unify_var_utype(ix_var, type_at_ix)?;
                        Ok(())
                    }
                    other => unreachable!("expected UType::Tuple, found {other:?}"),
                },
                Constraint::Proj(ps) => match ps {
                    ProjShape::TupleWith(map) => {
                        if let Some(&other_var) = map.get(&ix) {
                            self.unify_var_pair(ix_var, other_var)?;
                            Ok(())
                        } else {
                            map.insert(ix, ix_var);
                            Ok(())
                        }
                    }
                    _ => unreachable!("cannot unify on index of non-tuple projection"),
                },
            },
        }
    }

    /// Unifies according to `?i ~ Record(name: ?j, ...?)`, with `rec_var` on the lhs and `fld_var` on the rhs
    /// of the metavariable equation, with `fld_var` being the field with label `fname`.
    pub(super) fn unify_var_proj_field(
        &mut self,
        rec_var: UVar,
        fname: Label,
        fld_var: UVar,
    ) -> TCResult<()> {
        let can_v = self.get_canonical_uvar(rec_var);
        // A vacuous constraint (`Equiv` of `Hole` or `Empty`, the type of `Format::Fail`) is
        // equivalent to `Indefinite` (as in `transfer_constraints`), and is solved as one
        if let Constraints::Invariant(c) = &self.constraints[can_v.0]
            && c.is_vacuous()
        {
            self.constraints[can_v.0] = Constraints::Indefinite;
        }
        match &mut self.constraints[can_v.0] {
            Constraints::Indefinite => {
                let mut proj = ProjShape::new_record();
                proj.as_record_mut().insert(fname, fld_var);
                self.unify_var_constraint(rec_var, Constraint::Proj(proj))?;
                Ok(())
            }
            Constraints::Variant(_) => unreachable!("cannot solve record projection on union"),
            Constraints::Invariant(c) => match c {
                Constraint::Elem(_) => unreachable!("cannot solve record projection on base-set"),
                Constraint::OrdKey => Err(UnificationError::Unsatisfiable(
                    Constraint::OrdKey,
                    Constraint::Proj(ProjShape::RecordWith(BTreeMap::from([(
                        fname.clone(),
                        fld_var,
                    )]))),
                )
                .into()),
                Constraint::NumTree(_) => unreachable!("cannot solve record projection on int-set"),
                Constraint::Equiv(ut) => match ut.as_ref() {
                    UType::Record(fs) => {
                        let fld_type = fs
                            .iter()
                            .find(|(name, _)| name == &fname)
                            .unwrap()
                            .1
                            .clone();
                        let _tmp = (
                            "unify_var_proj_field",
                            rec_var,
                            fname,
                            fld_var,
                            format!("{:?}", fld_type),
                        );
                        try_with!(self.unify_var_utype(fld_var, fld_type) => _tmp);
                        Ok(())
                    }
                    UType::Var(v_other) => {
                        let v = *v_other;
                        self.unify_var_proj_field(v, fname, fld_var)
                    }
                    other => unreachable!("expected UType::Record, found {other:?}"),
                },
                Constraint::Proj(ps) => match ps {
                    ProjShape::RecordWith(map) => {
                        if let Some(&other_var) = map.get(&fname) {
                            self.unify_var_pair(fld_var, other_var)?;
                            Ok(())
                        } else {
                            map.insert(fname, fld_var);
                            Ok(())
                        }
                    }
                    _ => unreachable!("cannot unify on field of non-record projection"),
                },
            },
        }
    }

    /// Establishes `?i ~ Opt(?j)` through projective unification, where `opt_v` is the lhs
    /// and `param_v` is the rhs metavariable.
    pub(super) fn unify_var_proj_param(&mut self, opt_v: UVar, param_v: UVar) -> TCResult<()> {
        let can_v = self.get_canonical_uvar(opt_v);
        // A vacuous constraint (`Equiv` of `Hole` or `Empty`, the type of `Format::Fail`) is
        // equivalent to `Indefinite` (as in `transfer_constraints`), and is solved as one
        if let Constraints::Invariant(c) = &self.constraints[can_v.0]
            && c.is_vacuous()
        {
            self.constraints[can_v.0] = Constraints::Indefinite;
        }
        match &mut self.constraints[can_v.0] {
            Constraints::Indefinite => {
                let proj = ProjShape::opt_of(param_v);
                self.unify_var_constraint(opt_v, Constraint::Proj(proj))?;
                Ok(())
            }
            Constraints::Variant(vmid) => {
                let vm = self.varmaps.get_varmap(*vmid);
                unreachable!(
                    "cannot solve param projection on distinguished union ({vmid}): {vm:?}"
                )
            }
            Constraints::Invariant(c) => match c {
                Constraint::Elem(_) => unreachable!("cannot solve param projection on base-set"),
                Constraint::OrdKey => Err(UnificationError::Unsatisfiable(
                    Constraint::OrdKey,
                    Constraint::Proj(ProjShape::OptOf(param_v)),
                )
                .into()),
                Constraint::NumTree(_) => unreachable!("cannot solve param projection on int-set"),
                Constraint::Equiv(ut) => match ut.as_ref() {
                    UType::Option(inner) => {
                        let param_t = inner.clone();
                        let _tmp = (
                            "unify_var_proj_param",
                            opt_v,
                            param_v,
                            format!("{:?}", param_t),
                        );
                        try_with!(self.unify_var_utype(param_v, param_t) => _tmp);
                        Ok(())
                    }
                    other => unreachable!("expected UType::Option, found {other:?}"),
                },
                Constraint::Proj(ps) => match ps {
                    ProjShape::OptOf(other_var) => {
                        let tmp = *other_var;
                        self.unify_var_pair(param_v, tmp)?;
                        Ok(())
                    }
                    _ => unreachable!("cannot unify on parameter type of non-opt projection"),
                },
            },
        }
    }

    /// Establishes `?i ~ Seq(?j)` through projective unification, where `seq_v` is the lhs
    /// and `elem_v` is the rhs metavariable.
    pub(super) fn unify_var_proj_elem(&mut self, seq_v: UVar, elem_v: UVar) -> TCResult<()> {
        let can_v = self.get_canonical_uvar(seq_v);
        // A vacuous constraint (`Equiv` of `Hole` or `Empty`, the type of `Format::Fail`) is
        // equivalent to `Indefinite` (as in `transfer_constraints`), and is solved as one
        if let Constraints::Invariant(c) = &self.constraints[can_v.0]
            && c.is_vacuous()
        {
            self.constraints[can_v.0] = Constraints::Indefinite;
        }
        match &mut self.constraints[can_v.0] {
            Constraints::Indefinite => {
                let proj = ProjShape::seq_of(elem_v);
                self.unify_var_constraint(seq_v, Constraint::Proj(proj))?;
                Ok(())
            }
            Constraints::Variant(_) => unreachable!("cannot solve elem projection on union"),
            Constraints::Invariant(c) => match c {
                Constraint::Elem(_) => unreachable!("cannot solve elem projection on base-set"),
                // the byte-string case of a key
                Constraint::OrdKey => {
                    self.constraints[can_v.0] =
                        Constraints::Invariant(Constraint::Proj(ProjShape::seq_of(elem_v)));
                    self.unify_var_baseset(elem_v, BaseSet::Single(BaseType::U8))?;
                    Ok(())
                }
                Constraint::NumTree(_) => unreachable!("cannot solve elem projection on int-set"),
                Constraint::Equiv(ut) => match ut.as_ref() {
                    UType::Seq(inner, _) => {
                        let elem_t = inner.clone();
                        let _tmp = (
                            "unify_var_proj_elem",
                            seq_v,
                            elem_v,
                            format!("{:?}", elem_t),
                        );
                        try_with!(self.unify_var_utype(elem_v, elem_t) => _tmp);
                        Ok(())
                    }
                    other => unreachable!("expected UType::Seq, found {other:?}"),
                },
                Constraint::Proj(ps) => match ps {
                    ProjShape::SeqOf(other_var) => {
                        let tmp = *other_var;
                        self.unify_var_pair(elem_v, tmp)?;
                        Ok(())
                    }
                    _ => unreachable!("cannot unify on element type of non-seq projection"),
                },
            },
        }
    }

    pub(super) fn proj_shape_to_vtype(&self, shape: &ProjShape) -> VType {
        match shape {
            ProjShape::TupleWith(ix_vars) => {
                let mut flat = Vec::new();
                for (ix, var) in ix_vars.iter() {
                    while *ix > flat.len() {
                        flat.push(Rc::new(UType::Hole));
                    }
                    flat.push((*var).into());
                }
                VType::ImplicitTuple(flat)
            }
            ProjShape::RecordWith(fld_vars) => {
                let mut flat = Vec::new();
                for (lbl, var) in fld_vars.iter() {
                    flat.push((lbl.clone(), (*var).into()));
                }
                VType::ImplicitRecord(flat)
            }
            ProjShape::SeqOf(v) => VType::Abstract(Rc::new(UType::seq((*v).into()))),
            ProjShape::OptOf(v) => VType::Abstract(Rc::new(UType::opt((*v).into()))),
        }
    }

    fn repoint_vmid(&mut self, v: UVar, id: VMId) {
        match &mut self.constraints[v.0] {
            Constraints::Variant(placeholder) => {
                *placeholder = id;
            }
            other => unreachable!("repoint_vmid expects Constraints::Variant, found {other:?}"),
        }
    }

    pub(super) fn unify_utype(&mut self, left: Rc<UType>, right: Rc<UType>) -> TCResult<Rc<UType>> {
        match (left.as_ref(), right.as_ref()) {
            (UType::Hole, UType::Hole) => {
                log::warn!("Hole-Hole unification");
                Ok(left)
            }
            (UType::Hole, _) => Ok(right),
            (_, UType::Hole) => Ok(left),
            (UType::Empty, _) => Ok(right),
            (_, UType::Empty) => Ok(left),
            (UType::ViewObj, UType::ViewObj) => Ok(left),
            (UType::Seq(e1, h1), UType::Seq(e2, h2)) => {
                if e1 == e2 {
                    // NOTE - we rely on the implicit ordering of [`SeqBorrowHint`] to tie-break, always picking the earlier value of the two
                    if h1 <= h2 { Ok(left) } else { Ok(right) }
                } else {
                    let inner = try_with!( self.unify_utype(e1.clone(), e2.clone()) => "unify_utype@Seq|Seq" );
                    Ok(Rc::new(UType::Seq(inner, Ord::min(*h1, *h2))))
                }
            }
            (UType::Option(o1), UType::Option(o2)) => {
                if o1 == o2 {
                    Ok(left)
                } else {
                    let inner = try_with!( self.unify_utype(o1.clone(), o2.clone()) => "unify_utype@Option|Option" );
                    Ok(Rc::new(UType::Option(inner)))
                }
            }
            (UType::PhantomData(p1), UType::PhantomData(p2)) => {
                if p1 == p2 {
                    Ok(left)
                } else {
                    let inner = try_with!(self.unify_utype(p1.clone(), p2.clone()) => "unify_utype@PhantomData|PhantomData");
                    Ok(Rc::new(UType::PhantomData(inner)))
                }
            }
            (UType::Base(b1), UType::Base(b2)) => {
                if b1 != b2 {
                    return Err(UnificationError::Unsatisfiable(left, right).into());
                }
                Ok(left)
            }
            (UType::Tuple(ts1), UType::Tuple(ts2)) => {
                if ts1.len() != ts2.len() {
                    return Err(UnificationError::Unsatisfiable(left, right).into());
                }
                if ts1 == ts2 {
                    return Ok(left);
                }
                let mut ts0 = Vec::with_capacity(ts1.len());
                for (_ix, (t1, t2)) in Iterator::zip(ts1.iter(), ts2.iter()).enumerate() {
                    ts0.push(try_with!(self.unify_utype(t1.clone(), t2.clone()) => ("unify_utype@Tuple|Tuple", _ix)));
                }
                Ok(Rc::new(UType::Tuple(ts0)))
            }
            (UType::Record(fs1), UType::Record(fs2)) => {
                if fs1.len() != fs2.len() {
                    return Err(UnificationError::Unsatisfiable(left, right).into());
                }
                if fs1 == fs2 {
                    return Ok(left);
                }
                let mut fs0 = Vec::with_capacity(fs1.len());
                for ((l1, f1), (l2, f2)) in Iterator::zip(fs1.iter(), fs2.iter()) {
                    if l1 != l2 {
                        return Err(UnificationError::Unsatisfiable(left, right).into());
                    }
                    fs0.push((l1.clone(), try_with!( self.unify_utype(f1.clone(), f2.clone()) => ("unify_utype@Record|Record", l2.clone()) )));
                }
                Ok(Rc::new(UType::Record(fs0)))
            }
            (&UType::Var(v1), &UType::Var(v2)) => {
                self.unify_var_pair(v1, v2)?;
                Ok(Rc::new(UType::Var(Ord::min(v1, v2))))
            }
            (&UType::Int(it1), &UType::Int(it2)) => {
                if it1 == it2 {
                    Ok(left)
                } else {
                    Err(UnificationError::Unsatisfiable(left, right).into())
                }
            }
            (&UType::Int(it), &UType::Base(bt)) | (&UType::Base(bt), &UType::Int(it)) => {
                Self::unify_primint_basetype(it.to_prim(), bt)
            }
            // NOTE - the fact that we return `Var(v)` here becomes crucial for the [`TypeChecker::expand_type`] step, which relies on [`WHNFSolution::coerce`] seeing [`UType::Var`] within the body of a shapeful UType
            (&UType::Var(v), _) => {
                let constraint = Constraint::Equiv(right.clone());
                let _tmp = (
                    "unify_utype@Var|_",
                    format!("var: {}", v),
                    format!("other: {:?}", right),
                );
                let _ = try_with!(self.unify_var_constraint(v, constraint) => _tmp);
                self.occurs(v)?;
                Ok(Rc::new(UType::Var(v)))
            }
            (_, &UType::Var(v)) => {
                let constraint = Constraint::Equiv(left.clone());
                let _tmp = (
                    "unify_utype@_|Var",
                    format!("var: {}", v),
                    format!("other: {:?}", left),
                );
                let _ = try_with!( self.unify_var_constraint(v, constraint) => _tmp );
                self.occurs(v)?;
                Ok(Rc::new(UType::Var(v)))
            }
            // all the remaining cases are mismatched UType constructors
            _ => Err(UnificationError::Unsatisfiable(left, right).into()),
        }
    }

    /// Assigns a 'solution' (destructively-updated invariant constraint) to a UVar
    pub(super) fn unify_var_utype(&mut self, v1: UVar, solution: Rc<UType>) -> TCResult<()> {
        match solution.as_ref() {
            UType::Var(v2) => {
                self.unify_var_pair(v1, *v2)?;
                Ok(())
            }
            _ => {
                let _tmp = ("unify_var_utype", v1, format!("{:?}", solution));
                try_with!( self.unify_var_constraint(v1, Constraint::Equiv(solution.clone())) => _tmp );
                Ok(())
            }
        }
    }

    /// Unifies a UType against a BaseSet, updating any variable constraints in the process.
    ///
    /// Returns a copy of the novel Constraint implied by the unification.
    ///
    /// Will succeed if `ut` is ground-shape (non-structural), which is generally
    /// true of variants `Base`, `Int`, `Var`, and `Hole`.
    ///
    /// In the case of `UType::Hole`, simply returns the constraint-form of `bs` without
    /// any further unification.
    ///
    /// For `Int` and `Base`, attempts to reconcile the inner type against the `BaseSet`,
    /// possibly failing if this is not possible.
    ///
    /// For `Var`, recursively applies the constraint of `bs` to the variable in question.
    ///
    /// For failed ground-unifications, or shapeful UTypes, returns an `Err` indicating
    /// that the unification was not possible.
    pub(super) fn unify_utype_baseset(
        &mut self,
        ut: Rc<UType>,
        bs: BaseSet,
    ) -> TCResult<Constraint> {
        match ut.as_ref() {
            UType::Var(uv) => self.unify_var_baseset(*uv, bs),
            UType::Int(it) => Self::unify_primint_baseset(it.to_prim(), bs),
            UType::Base(b) => {
                let ret = bs.unify(BaseSet::Single(*b))?.to_constraint();
                Ok(ret)
            }
            // `Empty` (the type of `Format::Fail`) is bottom, as in `unify_utype`.
            UType::Hole | UType::Empty => Ok(bs.to_constraint()),
            _other => Err(UnificationError::Unsatisfiable(
                Constraint::Equiv(ut),
                bs.to_constraint(),
            )
            .into()),
        }
    }

    /// Unifies a UType against an IntSet, updating any variable constraints in the process.
    ///
    /// Returns a copy of the novel Constraint implied by the unification.
    ///
    /// Will fail outright unless  `ut` is a ground-UType (viz. non-shapeful), which is generally
    /// true of variants `Base`, `Int`, `Var`, and `Hole`.
    ///
    /// In the case of `UType::Hole`, simply returns the constraint-form of `is` without
    /// any further unification.
    ///
    /// For `Int` and `Base`, attempts to reconcile the inner type against the `IntSet`,
    /// possibly failing if this is not possible.
    ///
    /// For `Var`, recursively applies the constraint of `is` to the variable in question.
    ///
    /// For failed ground-unifications, or shapeful UTypes, returns an `Err` indicating
    /// that the unification was not possible.
    fn unify_utype_intset(&mut self, ut: Rc<UType>, ints: IntSet) -> TCResult<Constraint> {
        match ut.as_ref() {
            UType::Var(uv) => self.unify_var_intset(*uv, ints),
            UType::Int(it) => {
                let p = it.to_prim();
                let ret = ints.unify(IntSet::Single(p))?;
                Ok(ret.to_constraint())
            }
            UType::Base(b) => Self::unify_basetype_intset(*b, ints),
            // `Empty` (the type of `Format::Fail`) is bottom, as in `unify_utype`.
            UType::Hole | UType::Empty => Ok(ints.to_constraint()),
            _other => Err(UnificationError::Unsatisfiable(
                Constraint::Equiv(ut),
                ints.to_constraint(),
            )
            .into()),
        }
    }

    pub(super) fn unify_var_intset(&mut self, uv: UVar, is: IntSet) -> TCResult<Constraint> {
        let constraint = is.to_constraint();
        let _tmp = ("unify_var_intset", uv, is);
        Ok(try_with!(self.unify_var_constraint(uv, constraint) => _tmp))
    }

    /// Unifies a UVar against a BaseSet, updating any aliased-variable constraints in the process.
    ///
    /// Returns a copy of the novel Constraint implied by the unification if it was sound.
    /// Otherwise, returns an `Err` indicating that the unification was not possible.
    pub(super) fn unify_var_baseset(&mut self, uv: UVar, bs: BaseSet) -> TCResult<Constraint> {
        let constraint = bs.to_constraint();
        let _tmp = ("unify_var_baseset", uv, bs);
        Ok(try_with!(self.unify_var_constraint(uv, constraint) => _tmp))
    }

    /// Attempts to unify a [`PrimInt`] with a [`BaseType`], returning the unified [`UType`] if successful.
    ///
    /// No guarantees are made as to whether the UType, if successful, will store a `Base` or `Int` variant, so
    /// both cases should be handled properly by the caller.
    ///
    /// Returns an `Err` if the unification is not possible.
    ///
    /// # Notes
    ///
    /// For error-tracking purposes, the caller may wish to attach extra context using
    /// [`TCError::with_trace`] to indicate the `UVar` whose unification
    /// is being attempted.
    fn unify_primint_basetype(prim: PrimInt, base: BaseType) -> TCResult<Rc<UType>> {
        let prim0 = PrimInt::try_from(base).map_err(CrossLayerNumericError::TryFromBase)?;
        if prim == prim0 {
            Ok(Rc::new(UType::Base(base)))
        } else {
            Err(CrossLayerNumericError::NonMatching(prim, base).into())
        }
    }

    /// Attempt to unify a [`UVar`] with a [`ValueType`], primarily for use with `Expr::FlatMapAccum`.
    pub(super) fn unify_var_valuetype(&mut self, uv: UVar, vt: &ValueType) -> TCResult<()> {
        match UType::from_valuetype(vt) {
            Some(ref ut) => {
                let _tmp = ("unify_var_valuetype", uv, format!("{:?}", vt));
                try_with!(self.unify_var_utype(uv, Rc::new(ut.clone())) => _tmp)
            }
            _ => match vt {
                ValueType::Union(branches) => {
                    self.unify_var_valuetype_union(uv, branches)?;
                }
                // An annotation states the whole type, so a record or tuple is unified as one
                // (not as projections onto its fields, which only say that `uv` has them and
                // leave the shape unsolved if nothing else gives it). One `UVar` per field or
                // element, as before, so the `Elaborator`'s lockstep count is unaffected.
                ValueType::Record(fs) => {
                    let mut fields = Vec::with_capacity(fs.len());
                    for (lbl, fvt) in fs.iter() {
                        let fld_var = self.get_new_uvar();
                        self.unify_var_valuetype(fld_var, fvt)?;
                        fields.push((lbl.clone(), Rc::new(UType::Var(fld_var))));
                    }
                    let _tmp = ("unify_var_valuetype", uv, format!("{:?}", vt));
                    try_with!(self.unify_var_utype(uv, Rc::new(UType::Record(fields))) => _tmp);
                }
                ValueType::Tuple(ts) => {
                    let mut elems = Vec::with_capacity(ts.len());
                    for t in ts.iter() {
                        let ix_var = self.get_new_uvar();
                        self.unify_var_valuetype(ix_var, t)?;
                        elems.push(Rc::new(UType::Var(ix_var)));
                    }
                    let _tmp = ("unify_var_valuetype", uv, format!("{:?}", vt));
                    try_with!(self.unify_var_utype(uv, Rc::new(UType::Tuple(elems))) => _tmp);
                }
                ValueType::Seq(inner) => {
                    let elem_v = self.get_new_uvar();
                    self.unify_var_proj_elem(uv, elem_v)?;
                    self.unify_var_valuetype(elem_v, inner)?;
                }
                ValueType::Option(inner) => {
                    let param_v = self.get_new_uvar();
                    self.unify_var_proj_param(uv, param_v)?;
                    self.unify_var_valuetype(param_v, inner)?;
                }
                // The type of the format at `level`, which is that level's variable. This allocates
                // no `UVar`, so the `Elaborator`'s lockstep count is unaffected (see
                // `infer_var_format_level`).
                ValueType::Rec(level) => match self.level_vars.get(level) {
                    Some(&level_var) => {
                        self.unify_var_pair(uv, level_var)?;
                    }
                    None => self.pending_recs.push((uv, *level)),
                },
                other => unreachable!("unify_var_utype failed on non-nested ValueType {other:?}"),
            },
        }
        Ok(())
    }

    /// Unifies `Constraint::OrdKey` with `c`, which decides between its two cases, an unsigned
    /// integer and a byte string, unless `c` is vacuous or `OrdKey` itself.
    ///
    /// Returns the constraint that represents their unified form.
    fn unify_ordkey(&mut self, c: Constraint) -> TCResult<Constraint> {
        let unsatisfiable = |c: Constraint| -> TCResult<Constraint> {
            Err(UnificationError::Unsatisfiable(Constraint::OrdKey, c).into())
        };
        match c {
            Constraint::OrdKey => Ok(Constraint::OrdKey),
            // the integer case
            Constraint::Elem(bs) => Ok(bs.unify(BaseSet::UAny)?.to_constraint()),
            Constraint::NumTree(is) => self.unify_baseset_intset(BaseSet::UAny, is),
            // the byte-string case: its elements are `U8`, and its shape is kept as it is
            Constraint::Proj(ProjShape::SeqOf(elem_v)) => {
                self.unify_var_baseset(elem_v, BaseSet::Single(BaseType::U8))?;
                Ok(Constraint::Proj(ProjShape::SeqOf(elem_v)))
            }
            c @ Constraint::Proj(_) => unsatisfiable(c),
            Constraint::Equiv(ut) => match ut.as_ref() {
                UType::Var(v) => self.unify_var_constraint(*v, Constraint::OrdKey),
                // vacuous (`Empty` is the type of `Format::Fail`), so nothing is decided
                UType::Hole | UType::Empty => Ok(Constraint::OrdKey),
                UType::Base(_) | UType::Int(_) => self.unify_utype_baseset(ut, BaseSet::UAny),
                UType::Seq(elem_t, _) => {
                    self.unify_utype_baseset(elem_t.clone(), BaseSet::Single(BaseType::U8))?;
                    Ok(Constraint::Equiv(ut))
                }
                _ => unsatisfiable(Constraint::Equiv(ut)),
            },
        }
    }

    /// Takes two standalone `Constraint` objects and attempts to unify them, unifying any intermediate
    /// constraints that may occur in the same position in their expansion.
    ///
    /// Returns the value of the constraint that represents their unified form.
    ///
    /// If any subordinate unification results in an error, short-circuits and returns this error to the caller instead.
    fn unify_constraint_pair(&mut self, c1: Constraint, c2: Constraint) -> TCResult<Constraint> {
        match (c1, c2) {
            (Constraint::OrdKey, c) | (c, Constraint::OrdKey) => self.unify_ordkey(c),
            // SECTION - homogenous recursive unification
            (Constraint::Equiv(t1), Constraint::Equiv(t2)) => {
                if t1 == t2 {
                    Ok(Constraint::Equiv(t1.clone()))
                } else {
                    let t0 = try_with!( self.unify_utype(t1.clone(), t2.clone()) => "unify_constraint_pair" );
                    Ok(Constraint::Equiv(t0))
                }
            }
            (Constraint::Elem(bs1), Constraint::Elem(bs2)) => {
                let bs0 = bs1.unify(bs2)?;
                Ok(bs0.to_constraint())
            }
            (Constraint::Proj(p1), Constraint::Proj(p2)) => match p1 {
                ProjShape::TupleWith(t1) => match p2 {
                    ProjShape::TupleWith(t2) => {
                        if t1 == t2 {
                            return Ok(Constraint::Proj(ProjShape::TupleWith(t1)));
                        }

                        let mut t0 = BTreeMap::new();

                        let keys_t1 = t1.keys().copied().collect::<HashSet<_>>();
                        let keys_t2 = t2.keys().copied().collect::<HashSet<_>>();

                        let keys_t0 = HashSet::union(&keys_t1, &keys_t2);

                        for key in keys_t0.into_iter() {
                            match (t1.get(key), t2.get(key)) {
                                (Some(var1), Some(var2)) => {
                                    self.unify_var_pair(*var1, *var2)?;
                                    t0.insert(*key, Ord::min(*var1, *var2));
                                }
                                (Some(var), None) | (None, Some(var)) => {
                                    t0.insert(*key, *var);
                                }
                                _ => unreachable!("key must be in at least one of t1, t2"),
                            }
                        }

                        Ok(Constraint::Proj(ProjShape::TupleWith(t0)))
                    }
                    _ => Err(UnificationError::Unsatisfiable(
                        Constraint::Proj(ProjShape::TupleWith(t1)),
                        Constraint::Proj(p2),
                    )
                    .into()),
                },
                ProjShape::RecordWith(r1) => match p2 {
                    ProjShape::RecordWith(r2) => {
                        if r1 == r2 {
                            return Ok(Constraint::Proj(ProjShape::RecordWith(r1)));
                        }

                        let mut r0 = BTreeMap::new();

                        let keys_r1 = r1.keys().cloned().collect::<HashSet<_>>();
                        let keys_r2 = r2.keys().cloned().collect::<HashSet<_>>();

                        let keys_r0 = HashSet::union(&keys_r1, &keys_r2);

                        for key in keys_r0.into_iter() {
                            match (r1.get(key), r2.get(key)) {
                                (Some(var1), Some(var2)) => {
                                    self.unify_var_pair(*var1, *var2)?;
                                    r0.insert(key.clone(), Ord::min(*var1, *var2));
                                }
                                (Some(var), None) | (None, Some(var)) => {
                                    r0.insert(key.clone(), *var);
                                }
                                _ => unreachable!("key must be in at least one of r1, r2"),
                            }
                        }

                        Ok(Constraint::Proj(ProjShape::RecordWith(r0)))
                    }
                    _ => Err(UnificationError::Unsatisfiable(
                        Constraint::Proj(ProjShape::RecordWith(r1)),
                        Constraint::Proj(p2),
                    )
                    .into()),
                },
                ProjShape::SeqOf(elt_var1) => match p2 {
                    ProjShape::SeqOf(elt_var2) => {
                        self.unify_var_pair(elt_var1, elt_var2)?;
                        Ok(Constraint::Proj(ProjShape::SeqOf(elt_var1)))
                    }
                    _ => Err(UnificationError::Unsatisfiable(
                        Constraint::Proj(ProjShape::SeqOf(elt_var1)),
                        Constraint::Proj(p1),
                    )
                    .into()),
                },
                ProjShape::OptOf(param_var1) => match p2 {
                    ProjShape::OptOf(param_var2) => {
                        self.unify_var_pair(param_var1, param_var2)?;
                        Ok(Constraint::Proj(ProjShape::OptOf(param_var1)))
                    }
                    _ => Err(UnificationError::Unsatisfiable(
                        Constraint::Proj(ProjShape::OptOf(param_var1)),
                        Constraint::Proj(p2),
                    )
                    .into()),
                },
            },
            // !SECTION

            // SECTION - compatible heterogenous constraint-pairs
            (Constraint::Equiv(ut), Constraint::Elem(bs))
            | (Constraint::Elem(bs), Constraint::Equiv(ut)) => {
                Ok(self.unify_utype_baseset(ut.clone(), bs)?)
            }

            (ref c1 @ Constraint::Proj(ref p), ref c2 @ Constraint::Equiv(ref ut))
            | (ref c1 @ Constraint::Equiv(ref ut), ref c2 @ Constraint::Proj(ref p)) => {
                match (p, ut.as_ref()) {
                    (proj, UType::Var(var)) => {
                        self.unify_var_constraint(*var, Constraint::Proj(proj.clone()))
                    }
                    // `Empty` (the type of `Format::Fail`) is bottom, as in `unify_utype`.
                    (proj, UType::Empty) => Ok(Constraint::Proj(proj.clone())),
                    (ProjShape::RecordWith(fld_p), typ) => match typ {
                        UType::Record(fld_ut) => {
                            let keys_p = fld_p.keys().cloned().collect::<HashSet<_>>();
                            let mut keys_ut = HashSet::new();

                            for (fld, ut) in fld_ut.iter() {
                                keys_ut.insert(fld.clone());
                                if let Some(var) = fld_p.get(fld) {
                                    let _tmp = (
                                        "unify_constraint_pair@Proj<->Equiv",
                                        fld.clone(),
                                        *var,
                                        format!("{:?}", ut),
                                    );
                                    try_with!(self.unify_var_utype(*var, ut.clone()) => _tmp);
                                }
                            }

                            if keys_ut.is_superset(&keys_p) {
                                Ok(Constraint::Equiv(ut.clone()))
                            } else {
                                Err(UnificationError::Unsatisfiable(c1.clone(), c2.clone()).into())
                            }
                        }

                        other => {
                            unreachable!("could not match Record-Shape {fld_p:?} against {other:?}")
                        }
                    },
                    (ProjShape::TupleWith(elt_p), typ) => match typ {
                        UType::Tuple(elt_ut) => {
                            let keys_p = elt_p.keys().copied().collect::<HashSet<_>>();
                            let mut keys_ut = HashSet::new();

                            for (ix, ut) in elt_ut.iter().enumerate() {
                                keys_ut.insert(ix);
                                if let Some(var) = elt_p.get(&ix) {
                                    self.unify_var_utype(*var, ut.clone())?;
                                }
                            }

                            if keys_ut.is_superset(&keys_p) {
                                Ok(Constraint::Equiv(ut.clone()))
                            } else {
                                Err(UnificationError::Unsatisfiable(c1.clone(), c2.clone()).into())
                            }
                        }
                        other => {
                            unreachable!("could not match Tuple-Shape {elt_p:?} against {other:?}")
                        }
                    },
                    (ProjShape::SeqOf(elem_v), typ) => match typ {
                        UType::Seq(elem_t, _) => {
                            self.unify_var_utype(*elem_v, elem_t.clone())?;
                            Ok(Constraint::Equiv(ut.clone()))
                        }
                        other => {
                            unreachable!("could not match Seq-Shape against {other:?}")
                        }
                    },
                    (ProjShape::OptOf(param_v), typ) => match typ {
                        UType::Option(param_t) => {
                            self.unify_var_utype(*param_v, param_t.clone())?;
                            Ok(Constraint::Equiv(ut.clone()))
                        }
                        other => {
                            unreachable!("could not match Opt-Shape against {other:?}")
                        }
                    },
                }
            }
            (
                ref c1 @ (Constraint::Elem(_) | Constraint::NumTree(_)),
                ref c2 @ Constraint::Proj(_),
            )
            | (
                ref c1 @ Constraint::Proj(_),
                ref c2 @ (Constraint::Elem(_) | Constraint::NumTree(_)),
            ) => Err(UnificationError::Unsatisfiable(c1.clone(), c2.clone()).into()),
            (Constraint::NumTree(is1), Constraint::NumTree(is2)) => {
                if is1 == is2 {
                    return Ok(Constraint::NumTree(is1));
                }
                match (is1.is_empty(), is2.is_empty()) {
                    (true, true) => {
                        log::warn!("unify_constraint_pair: unification between two empty IntSets")
                    }
                    (true, false) | (false, true) => log::warn!(
                        "unify_constraint_pair: unification between empty and non-empty IntSet: `{is1}`, `{is2}`"
                    ),
                    _ => {}
                }

                let ret = is1.unify(is2)?;
                if ret.is_empty() {
                    log::warn!(
                        "unify_constraint_pair: unification between IntSets resulted in empty IntSet: `{is1}`, `{is2}`"
                    );
                }
                Ok(Constraint::NumTree(ret))
            }

            (Constraint::Equiv(ut), Constraint::NumTree(set))
            | (Constraint::NumTree(set), Constraint::Equiv(ut)) => self.unify_utype_intset(ut, set),

            (Constraint::Elem(base_set), Constraint::NumTree(int_set))
            | (Constraint::NumTree(int_set), Constraint::Elem(base_set)) => {
                self.unify_baseset_intset(base_set, int_set)
            }
        }
    }

    /// Takes two pairs UVar and VMId, which are implicitly equated within each pair (i.e. `v1 ~ vmid1` and `v2 ~ vmid2`)
    /// and performs VarMap unification, erasing the unused map after all updates are made, and returning the new VMId
    /// of the remaining VarMap that both variables should now be equated with.
    fn unify_varmaps(&mut self, v1: UVar, vmid1: VMId, v2: UVar, vmid2: VMId) -> TCResult<VMId> {
        if vmid1 == vmid2 {
            return Ok(vmid1);
        }

        let (lo, hi) = if vmid1 < vmid2 {
            (vmid1, vmid2)
        } else {
            (vmid2, vmid1)
        };

        let vm_hi = self.varmaps.get_varmap_mut(hi);
        let hi_entries = vm_hi.drain().collect::<Vec<_>>();

        for (vname, inner) in hi_entries.into_iter() {
            if let Some(t_lo) = self.varmaps.get_varmap(lo).get(&vname) {
                let t_hi = inner;
                let unified = try_with!(self.unify_utype(t_lo.clone(), t_hi.clone()) => ("unify_varmaps", v1, vmid1, v2, vmid2));
                let _ = self.varmaps.get_varmap_mut(lo).insert(vname, unified);
            } else {
                self.varmaps.get_varmap_mut(lo).insert(vname, inner);
            }
        }

        // delete varmap at hi to end up in a clean-ish state
        let Some(_hi) = self.varmaps.as_inner_mut().remove(&hi.0) else {
            unreachable!("missing varmap {hi} could not be removed")
        };

        // ensure both variables now point to lo
        self.repoint_vmid(v1, lo);
        self.repoint_vmid(v2, lo);

        // return the de-facto vmid for both variables
        Ok(lo)
    }

    /// Trial unification between a `BaseSet` and an `IntSet`, primarily for use in unifying `Elem` and `NumTree` constraints against each other.
    fn unify_baseset_intset(&self, base: BaseSet, int: IntSet) -> TCResult<Constraint> {
        if base.is_empty() {
            return Err(CrossLayerNumericError::EmptyBase.into());
        }
        if int.is_empty() {
            return Err(CrossLayerNumericError::EmptyInt.into());
        }

        cfg_if::cfg_if! {
            if #[cfg(feature = "__unify_mixed_to_int")] {
                // -> NumTree
                let other = IntSet::from_base_set(base);
                let res = int.unify(other)?;
                Ok(Constraint::NumTree(res))
            } else {
                // -> Elem
                let other = try_with!( int.to_base_set().map_err(TCError::from) => ("unify_baseset_intset @ IntSet::to_base_set", int) );
                let res = base.unify(other)?;
                Ok(Constraint::Elem(res))
            }
        }
    }

    /// Trial unification of a `BaseType` against an `IntSet`.
    fn unify_basetype_intset(b: BaseType, ints: IntSet) -> Result<Constraint, TCError> {
        let p = PrimInt::try_from(b)?;

        let ret = ints.unify(IntSet::Single(p))?;
        if ret.is_empty() {
            return Err(CrossLayerNumericError::BaseNotInIntSet(b, ints).into());
        };
        Ok(ret.to_constraint())
    }
}

// SECTION - conversion and unification of embedded type-representations
impl TypeChecker {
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

    fn unify_var_valuetype_union<'a>(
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

    /// Attempts to coerce `prim` to a member of `bs` and returns a constraint `c` if successful, or an error otherwise.
    fn unify_primint_baseset(prim: PrimInt, bs: BaseSet) -> TCResult<Constraint> {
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

// SECTION - low-level methods dealing with UVar aliasing concerns
impl TypeChecker {
    /// Performs re-aliasing, recanonicalization, and any other constraint propagation as necessary,
    /// to establish direct equality requirements between two external variables
    ///
    /// Returns the canonical external variable that both `ext1` and `ext2` should now be aliased
    /// with.
    #[cfg(any())]
    fn unify_tree_var_pair(&mut self, ext1: TVar, ext2: TVar) -> TCResult<TVar> {
        self.sub_extension.resolve_alias(ext1, ext2)?;
        Ok(self.sub_extension.get_canonical_treevar(ext1))
    }

    /// Performs re-aliasing, recanonicalization, constraint propagation, and constraint unification
    /// to establish direct equality requirements between two meta-variables.
    pub(super) fn unify_var_pair(&mut self, v1: UVar, v2: UVar) -> TCResult<&Constraints> {
        if v1 == v2 {
            return Ok(&self.constraints[v1.0]);
        }

        // short-circuit if already equated
        match (&self.aliases[v1.0], &self.aliases[v2.0]) {
            (Alias::Ground, Alias::Ground) => {
                if v1 < v2 {
                    unsafe {
                        self.repoint(v1.0, v2.0);
                        self.transfer_constraints(v1.0, v2.0)
                    }
                } else {
                    unsafe {
                        self.repoint(v2.0, v1.0);
                        self.transfer_constraints(v2.0, v1.0)
                    }
                }
            }
            (Alias::Ground, &Alias::BackRef(can_ix)) if v1.0 > can_ix => unsafe {
                self.repoint(can_ix, v1.0);
                self.transfer_constraints(can_ix, v1.0)
            },
            (Alias::Ground, &Alias::BackRef(can_ix)) if v1.0 < can_ix => {
                debug_assert!(
                    self.aliases[can_ix].is_canonical_nonempty(),
                    "half-alias ?{can_ix}-|<-{v2}"
                );
                debug_assert!(
                    !self.aliases[can_ix].contains_fwd_ref(v1.0),
                    "retrograde half-aliased 'forward' ref ?{can_ix}->|-{v1}"
                );
                unsafe { self.recanonicalize(v1.0, can_ix) }
            }
            (Alias::Ground, &Alias::BackRef(_can_ix)) => {
                unreachable!("unexpected half-alias {v1}-|<-{v2}");
            }
            (&Alias::BackRef(can_ix), Alias::Ground) if v2.0 > can_ix => unsafe {
                self.repoint(can_ix, v2.0);
                self.transfer_constraints(can_ix, v2.0)
            },
            (&Alias::BackRef(can_ix), Alias::Ground) if v2.0 < can_ix => {
                debug_assert!(
                    self.aliases[can_ix].is_canonical_nonempty(),
                    "half-alias ?{can_ix}-|<-{v1}"
                );
                debug_assert!(
                    !self.aliases[can_ix].contains_fwd_ref(v2.0),
                    "retrograde half-aliased 'forward' ref ?{can_ix}->|-{v2}"
                );
                unsafe { self.recanonicalize(v2.0, can_ix) }
            }
            (&Alias::BackRef(_can_ix), Alias::Ground) => {
                unreachable!("unexpected half-alias {v2}-|<-{v1}");
            }
            (Alias::Ground, Alias::Canonical(_)) => {
                if v1.0 < v2.0 {
                    debug_assert!(
                        !self.aliases[v2.0].contains_fwd_ref(v1.0),
                        "retrograde half-aliased 'forward' ref {v2}->|-{v1}"
                    );
                    unsafe { self.recanonicalize(v1.0, v2.0) }
                } else {
                    unsafe {
                        self.repoint(v2.0, v1.0);
                        self.transfer_constraints(v2.0, v1.0)
                    }
                }
            }
            (Alias::Canonical(_), Alias::Ground) => {
                if v2.0 < v1.0 {
                    debug_assert!(
                        !self.aliases[v1.0].contains_fwd_ref(v2.0),
                        "retrograde half-aliased 'forward' ref {v1}->|-{v2}"
                    );
                    unsafe { self.recanonicalize(v2.0, v1.0) }
                } else {
                    unsafe {
                        self.repoint(v1.0, v2.0);
                        self.transfer_constraints(v1.0, v2.0)
                    }
                }
            }
            (&Alias::BackRef(ix1), &Alias::BackRef(ix2)) if ix1 < ix2 => unsafe {
                self.recanonicalize(ix1, ix2)
            },
            (&Alias::BackRef(ix1), &Alias::BackRef(ix2)) if ix2 < ix1 => unsafe {
                self.recanonicalize(ix2, ix1)
            },
            (&Alias::BackRef(ix), &Alias::BackRef(_ix)) => {
                // the two are equal so nothing needs to be changed; we will check both are forward-aliased, however
                let common = &self.aliases[ix];
                debug_assert!(
                    common.contains_fwd_ref(v1.0),
                    "unexpected half-alias ?{ix}<-{v1}"
                );
                debug_assert!(
                    common.contains_fwd_ref(v2.0),
                    "unexpected half-alias ?{ix}<-{v2}"
                );
                Ok(&self.constraints[ix])
            }
            (a1 @ Alias::BackRef(tgt), a2 @ Alias::Canonical(fwd_refs)) => {
                let left = fwd_refs.contains(&v1.0);
                let right = *tgt == v2.0;

                match (left, right) {
                    (true, true) => {
                        return Ok(&self.constraints[v2.0]);
                    }
                    (true, false) | (false, true) => unreachable!(
                        "mismatched back- and forward-references for {v1} ({a1:?}) and {v2} ({a2:?})"
                    ),
                    (false, false) => (),
                }

                let ix1 = *tgt;
                let ix2 = v2.0;

                // check not the actual indices, but the canonical indices for tie-breaking
                if ix1 < ix2 {
                    unsafe { self.recanonicalize(ix1, ix2) }
                } else {
                    unsafe { self.recanonicalize(ix2, ix1) }
                }
            }
            (a1 @ Alias::Canonical(fwd_refs), a2 @ Alias::BackRef(tgt)) => {
                let left = fwd_refs.contains(&v2.0);
                let right = *tgt == v1.0;

                match (left, right) {
                    (true, true) => {
                        return Ok(&self.constraints[v1.0]);
                    }
                    (true, false) | (false, true) => unreachable!(
                        "mismatched forward- and back-references for {v1} ({a1:?}) and {v2} ({a2:?})"
                    ),
                    (false, false) => (),
                }

                let ix1 = v1.0;
                let ix2 = *tgt;

                // check not the actual indices, but the canonical indices for tie-breaking
                if ix1 < ix2 {
                    unsafe { self.recanonicalize(ix1, ix2) }
                } else {
                    unsafe { self.recanonicalize(ix2, ix1) }
                }
            }
            (Alias::Canonical(_), Alias::Canonical(_)) => {
                if v1 < v2 {
                    unsafe { self.recanonicalize(v1.0, v2.0) }
                } else {
                    unsafe { self.recanonicalize(v2.0, v1.0) }
                }
            }
        }
    }

    /// Modifies the aliasing table of `self` so that the alias stored at `a1` is canonical and takes over
    /// the old status of canonical `a2`, modifying its back-references and unifying with its constraints
    ///
    /// # Safety
    ///
    /// As this method is designed to be internal with a specific singular use-case, there are a number of preconditions that must either be
    /// assumed or asserted, in order to ensure that the call is sound and valid. These preconditions are numerous enough to merit unsafe status for
    /// the call to this method, at least as a temporary linting-helper, to avoid unguarded calls from neutral contexts.
    ///
    /// Preconditions:
    /// - `a1 < a2`
    /// - `a1` has no back-references, and is allowed (but not required) to have forward-references
    /// - `a2` has no back-references, and is allowed (but not required) to have forward-references
    unsafe fn recanonicalize(&mut self, a1: usize, a2: usize) -> TCResult<&Constraints> {
        let tmp = self.aliases[a2].set_backref(a1);
        let iter = tmp.iter_fwd_refs();
        for a in iter {
            assert!(
                !self.aliases[a1].contains_fwd_ref(a),
                "forward ref of ?{a2} is also a forward ref of ?{a1}, somehow"
            );
            unsafe { self.repoint(a1, a) };
        }
        self.aliases[a1].add_forward_ref(a2);
        let _tmp = ("recanonicalize", UVar(a1), UVar(a2));
        Ok(try_with!( unsafe { self.transfer_constraints(a1, a2) } => _tmp))
    }

    /// Rewrites the aliasing of `self` so that `lo<->hi` is enforced, without any other changes.
    ///
    /// Assumes that this aliasing does not exist already, and may cause unexpected but not undefined behavior
    /// if called in a context that does not check certain preconditions.
    ///
    /// # Safety
    ///
    /// Like [`Self::recanonicalize`], this method is niche enough to not be suitable for calls in a neutral context,
    /// and may be marked safe after code stabilizes. Otherwise it is not known to lead to any UB.
    /// guards are enforced in advance.
    unsafe fn repoint(&mut self, lo: usize, hi: usize) {
        self.aliases[hi].set_backref(lo);
        self.aliases[lo].add_forward_ref(hi);
    }

    /// Ensures that all constraints on `a2` are inherited by `a1`, with the reverse occurring as a side-effect.
    ///
    /// # Safety
    ///
    /// While no inherently unsafe functions are called, the caller must ensure that certain preconditions are met,
    ///
    unsafe fn transfer_constraints(&mut self, a1: usize, a2: usize) -> TCResult<&Constraints> {
        let v1 = UVar(a1);
        let v2 = UVar(a2);
        if v1 == v2 {
            return Ok(&self.constraints[v1.0]);
        }

        match (&self.constraints[v1.0], &self.constraints[v2.0]) {
            (Constraints::Indefinite, Constraints::Indefinite) => Ok(&Constraints::Indefinite),
            (Constraints::Indefinite, _) => Ok(self.replace_constraints_from_index(v1.0, v2.0)),
            (_, Constraints::Indefinite) => Ok(self.replace_constraints_from_index(v2.0, v1.0)),
            (Constraints::Variant(vmid1), Constraints::Variant(vmid2)) => {
                let _ = self.unify_varmaps(v1, *vmid1, v2, *vmid2)?;
                Ok(&self.constraints[v1.0])
            }
            // A vacuous constraint (`Equiv` of `Hole` or `Empty`, the type of `Format::Fail`) is
            // equivalent to `Indefinite`, so these mirror the `Indefinite` arms above: the
            // union is copied onto the vacuous side, which (as the canonical variable, when it
            // is `v1`) would otherwise keep `Empty` and lose the union.
            (Constraints::Variant(vmid), Constraints::Invariant(c)) => {
                if c.is_vacuous() {
                    Ok(self.replace_constraints_from_index(v2.0, v1.0))
                } else {
                    Err(TCErrorKind::VarianceMismatch(
                        Ord::min(v1, v2),
                        *vmid,
                        self.varmaps.get_varmap(*vmid).clone(),
                        c.clone(),
                        Polarity::PriorVariant,
                    )
                    .into())
                }
            }
            (Constraints::Invariant(c), Constraints::Variant(vmid)) => {
                if c.is_vacuous() {
                    Ok(self.replace_constraints_from_index(v1.0, v2.0))
                } else {
                    Err(TCErrorKind::VarianceMismatch(
                        Ord::min(v1, v2),
                        *vmid,
                        self.varmaps.get_varmap(*vmid).clone(),
                        c.clone(),
                        Polarity::PriorInvariant,
                    )
                    .into())
                }
            }
            (Constraints::Invariant(c1), Constraints::Invariant(c2)) => {
                let _tmp = ("transfer_constraints", UVar(a1), UVar(a2));
                let c0 = try_with!(self.unify_constraint_pair(c1.clone(), c2.clone()) => _tmp);
                let _ =
                    self.replace_constraints_with_value(v1.0, Constraints::Invariant(c0.clone()));
                let _ = self.replace_constraints_with_value(v2.0, Constraints::Invariant(c0));
                Ok(&self.constraints[v1.0])
            }
        }
    }

    /// Overwrites the [`Constraints`] at the specified index `tgt_ix` with the immediate value at the specified index `src_ix`, returning
    /// an up-to-date reference to the value at the rewritten index.
    #[must_use]
    fn replace_constraints_from_index(&mut self, tgt_ix: usize, src_ix: usize) -> &Constraints {
        assert_ne!(tgt_ix, src_ix);
        let val = self.constraints[src_ix].clone();
        self.replace_constraints_with_value(tgt_ix, val)
    }

    /// Overwrites the constraints at the specified index with the provided value, returning
    /// an up-to-date reference to the target-indexed [`Constraints`]` element.
    #[must_use]
    fn replace_constraints_with_value(&mut self, ix: usize, val: Constraints) -> &Constraints {
        self.constraints[ix] = val;
        &self.constraints[ix]
    }

    pub fn get_canonical_uvar(&self, v: UVar) -> UVar {
        match self.aliases[v.0] {
            Alias::Canonical(_) | Alias::Ground => v,
            Alias::BackRef(ix) => UVar(ix),
        }
    }

    /// Public interface for [`SubExtension::get_canonical_treevar`].
    #[cfg(any())]
    pub fn get_canonical_treevar(&self, ext_v: TVar) -> TVar {
        self.sub_extension.get_canonical_treevar(ext_v)
    }

    /// Checks whether two UVars are equated via aliasing.
    ///
    /// Returns true for implicit reflexive aliasing, as well as direct referential aliasing.
    pub(super) fn is_aliased(&self, v: UVar, v1: UVar) -> bool {
        if v == v1 {
            return true;
        }

        let a = &self.aliases[v.0];
        let a1 = &self.aliases[v1.0];

        match (a, a1) {
            (Alias::Ground, _) | (_, Alias::Ground) => false,
            (Alias::BackRef(tgt1), Alias::BackRef(tgt2)) => tgt1 == tgt2,
            (Alias::BackRef(tgt), Alias::Canonical(..)) => *tgt == v1.0,
            (Alias::Canonical(..), Alias::BackRef(tgt)) => *tgt == v.0,
            (Alias::Canonical(_), Alias::Canonical(_)) => false,
        }
    }
}
// !SECTION
