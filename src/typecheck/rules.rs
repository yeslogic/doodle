use super::*;

// SECTION - mid-to-high-level model-type inference rules
impl TypeChecker {
    fn infer_var_expr_acc(
        &mut self,
        e: &Expr,
        vt: &ValueType,
        scope: &UScope<'_>,
    ) -> TCResult<UVar> {
        let uv = self.infer_var_expr(e, scope)?;
        self.unify_var_valuetype(uv, vt)?;
        Ok(uv)
    }

    pub(super) fn infer_var_expr<'a>(&mut self, e: &Expr, scope: &'a UScope<'a>) -> TCResult<UVar> {
        Ok(match e {
            Expr::Var(lbl) => {
                let occ_var = self.get_new_uvar();
                match scope.get_uvar_by_name(lbl) {
                    Some(uv) => {
                        self.unify_var_pair(uv, occ_var)?;
                    }
                    None => unreachable!("variable {lbl} not in scope"),
                }
                occ_var
            }
            Expr::Bool(_) => self.init_var_simple(UType::Base(BaseType::Bool))?.0,
            Expr::U8(_) => self.init_var_simple(UType::Base(BaseType::U8))?.0,
            Expr::U16(_) => self.init_var_simple(UType::Base(BaseType::U16))?.0,
            Expr::U32(_) => self.init_var_simple(UType::Base(BaseType::U32))?.0,
            Expr::U64(_) => self.init_var_simple(UType::Base(BaseType::U64))?.0,
            Expr::Numeric(expr) => {
                // instantiate a new var for the Expr anchoring the root of the NumExpr
                let anchor_var = self.get_new_uvar();
                let (root_var, _rep) = self.infer_var_num_tree(expr, scope)?;
                self.unify_var_pair(anchor_var, root_var)?;
                anchor_var
            }
            Expr::Tuple(ts) => {
                let newvar = self.get_new_uvar();
                let mut uts = Vec::with_capacity(ts.len());
                for t in ts {
                    uts.push(self.infer_utype_expr(t, scope)?);
                }
                self.unify_var_utype(newvar, Rc::new(UType::Tuple(uts)))?;
                newvar
            }
            Expr::TupleProj(e_tup, ix) => {
                let newvar = self.get_new_uvar();
                let v_tup = self.infer_var_expr(e_tup, scope)?;
                self.unify_var_proj_index(v_tup, *ix, newvar)?;
                newvar
            }
            Expr::Record(fs) => {
                let newvar = self.get_new_uvar();
                let mut fields = Vec::with_capacity(fs.len());
                let mut child = UMultiScope::with_capacity(scope, fs.len());
                for (lbl, f) in fs {
                    let scope = UScope::Multi(&child);
                    let f_var = self.infer_var_expr(f, &scope)?;
                    child.push(lbl.clone(), f_var);
                    fields.push((lbl.clone(), f_var.into()));
                }
                self.unify_var_utype(newvar, Rc::new(UType::Record(fields)))?;
                newvar
            }
            Expr::RecordProj(e_rec, fname) => {
                let newvar = self.get_new_uvar();
                let rec_var = self.infer_var_expr(e_rec, scope)?;
                self.unify_var_proj_field(rec_var, fname.clone(), newvar)?;
                newvar
            }
            Expr::Seq(elems) => {
                let seq_uvar = self.get_new_uvar();
                let elem_uvar = self.get_new_uvar();
                for elem in elems.iter() {
                    let elem_t = self.infer_utype_expr(elem, scope)?;
                    self.unify_var_utype(elem_uvar, elem_t)?;
                }
                if elems.is_empty() {
                    self.unify_var_utype(
                        seq_uvar,
                        Rc::new(UType::seq_empty(Rc::new(UType::Var(elem_uvar)))),
                    )?;
                } else {
                    self.unify_var_utype(
                        seq_uvar,
                        Rc::new(UType::seq(Rc::new(UType::Var(elem_uvar)))),
                    )?;
                }
                seq_uvar
            }
            Expr::Match(head, branches) => {
                let newvar = self.get_new_uvar();
                let head_t = self.infer_utype_expr(head, scope)?;
                for (pat, rhs_expr) in branches.iter() {
                    self.unify_utype_expr_match_case(head_t.clone(), pat, newvar, rhs_expr, scope)?;
                }
                newvar
            }
            Expr::Destructure(head, pattern, rhs_expr) => {
                let newvar = self.get_new_uvar();
                let head_t = self.infer_utype_expr(head, scope)?;
                self.unify_utype_expr_match_case(head_t, pattern, newvar, rhs_expr, scope)?;
                newvar
            }
            Expr::Lambda(_, _) => {
                unreachable!("infer_utype_expr: cannot directly infer utype of lambda expression")
            }
            Expr::Variant(vname, inner) => {
                let newvar = self.get_new_uvar();
                let inner_t = self.infer_utype_expr(inner, scope)?;
                self.add_uvar_variant(newvar, vname.clone(), inner_t)?;
                newvar
            }
            Expr::Arith(Arith::BoolAnd | Arith::BoolOr, x, y) => {
                let zvar = self.get_new_uvar();

                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                let _cx = self.unify_var_baseset(xvar, BaseSet::Single(BaseType::Bool))?;

                let yvar = self.infer_var_expr(y.as_ref(), scope)?;
                let _cy = self.unify_var_baseset(yvar, BaseSet::Single(BaseType::Bool))?;

                self.unify_var_constraint(zvar, BaseSet::Single(BaseType::Bool).to_constraint())?;
                zvar
            }
            Expr::Unary(UnaryOp::BoolNot, x) => {
                let newvar = self.get_new_uvar();
                let xvar = self.infer_var_expr(x.as_ref(), scope)?;

                self.unify_var_constraint(xvar, BaseSet::Single(BaseType::Bool).to_constraint())?;
                self.unify_var_constraint(newvar, BaseSet::Single(BaseType::Bool).to_constraint())?;
                newvar
            }
            Expr::Unary(UnaryOp::IntSucc | UnaryOp::IntPred, x) => {
                let newvar = self.get_new_uvar();

                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                let _cx = self.unify_var_baseset(xvar, BaseSet::UAny)?;

                self.unify_var_pair(newvar, xvar)?;
                newvar
            }
            Expr::Arith(_, x, y) => {
                let zvar = self.get_new_uvar();

                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                let _cx = self.unify_var_baseset(xvar, BaseSet::UAny)?;

                let yvar = self.infer_var_expr(y.as_ref(), scope)?;
                let _cy = self.unify_var_baseset(yvar, BaseSet::UAny)?;

                self.unify_var_pair(zvar, xvar)?;
                self.unify_var_pair(zvar, yvar)?;
                zvar
            }
            Expr::IntRel(_rel, x, y) => {
                let zvar = self.get_new_uvar();

                // NOTE - signed operands are allowed, but both operands must still have the same type
                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                let _cx = self.unify_var_intset(xvar, IntSet::ZAny)?;

                let yvar = self.infer_var_expr(y.as_ref(), scope)?;
                let _cy = self.unify_var_intset(yvar, IntSet::ZAny)?;

                let _cxy = self.unify_var_pair(xvar, yvar)?;

                let cz = Constraint::Elem(BaseSet::Single(BaseType::Bool));
                self.unify_var_constraint(zvar, cz)?;

                zvar
            }
            Expr::AsU8(x) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::U8))?.0;
                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                // hint toward U8 to break any otherwise-unresolved tie, making the cast a no-op
                let xset = PrimIntSet::ANY.with_hint(BitWidth::Bits8, newvar);
                let _cx = self.unify_var_intset(xvar, IntSet::Z(xset))?;
                newvar
            }
            Expr::AsU16(x) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::U16))?.0;
                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                // hint toward U16 to break any otherwise-unresolved tie, making the cast a no-op
                let xset = PrimIntSet::ANY.with_hint(BitWidth::Bits16, newvar);
                let _cx = self.unify_var_intset(xvar, IntSet::Z(xset))?;
                newvar
            }
            Expr::AsU32(x) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::U32))?.0;
                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                // hint toward U32 to break any otherwise-unresolved tie, making the cast a no-op
                let xset = PrimIntSet::ANY.with_hint(BitWidth::Bits32, newvar);
                let _cx = self.unify_var_intset(xvar, IntSet::Z(xset))?;
                newvar
            }
            Expr::AsU64(x) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::U64))?.0;
                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                // hint toward U64 to break any otherwise-unresolved tie, making the cast a no-op
                let xset = PrimIntSet::ANY.with_hint(BitWidth::Bits64, newvar);
                let _cx = self.unify_var_intset(xvar, IntSet::Z(xset))?;
                newvar
            }
            Expr::AsChar(x) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::Char))?.0;
                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                let _cx = self.unify_var_baseset(xvar, BaseSet::UAny)?;
                newvar
            }

            Expr::U16Be(bytes) | Expr::U16Le(bytes) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::U16))?.0;
                let ut = self.infer_utype_expr(bytes.as_ref(), scope)?;
                self.unify_utype(ut, Rc::new(UType::tuple([BaseType::U8; 2])))?;
                newvar
            }
            Expr::U32Be(bytes) | Expr::U32Le(bytes) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::U32))?.0;
                let ut = self.infer_utype_expr(bytes.as_ref(), scope)?;
                self.unify_utype(ut, Rc::new(UType::tuple([BaseType::U8; 4])))?;
                newvar
            }
            Expr::U64Be(bytes) | Expr::U64Le(bytes) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::U64))?.0;
                let ut = self.infer_utype_expr(bytes.as_ref(), scope)?;
                self.unify_utype(ut, Rc::new(UType::tuple([BaseType::U8; 8])))?;
                newvar
            }
            Expr::SeqLength(seq_expr) => {
                let newvar = self.get_new_uvar();

                // we have extracted the BaseSet as a local const to make it more visible,
                // so it is easier for us to change the constraints we apply to SeqLength later.
                const SEQ_LEN_BASESET: BaseSet = BaseSet::UAny32;
                self.unify_var_baseset(newvar, SEQ_LEN_BASESET)?;
                let seq_var = self.infer_var_expr(seq_expr.as_ref(), scope)?;
                let elem_var = self.get_new_uvar();
                self.unify_var_proj_elem(seq_var, elem_var)?;
                newvar
            }
            Expr::SeqIx(seq_expr, index_expr) => {
                let newvar = self.get_new_uvar();
                let seq_var = self.infer_var_expr(seq_expr.as_ref(), scope)?;

                let index_t = self.infer_utype_expr(index_expr.as_ref(), scope)?;
                self.unify_utype_baseset(index_t, BaseSet::UAny32)?;

                // directly project newvar as the element-type of seq_var
                self.unify_var_proj_elem(seq_var, newvar)?;

                newvar
            }
            Expr::SubSeq(seq_expr, start_expr, len_expr) => {
                let newvar = self.get_new_uvar();
                let seq_var = self.infer_var_expr(seq_expr.as_ref(), scope)?;

                let start_t = self.infer_utype_expr(start_expr.as_ref(), scope)?;
                let len_t = self.infer_utype_expr(len_expr.as_ref(), scope)?;

                // start_t and len_t must both be unsigned integers, but are not currently required to unify with each other
                self.unify_utype_baseset(start_t, BaseSet::UAny32)?;
                self.unify_utype_baseset(len_t, BaseSet::UAny32)?;

                // ensure that seq_t is a sequence type, and then equate seq_t to newvar
                let elem_var = self.get_new_uvar();
                self.unify_var_proj_elem(seq_var, elem_var)?;
                self.unify_var_pair(newvar, seq_var)?;

                newvar
            }
            Expr::SubSeqInflate(seq_expr, start_expr, len_expr) => {
                let newvar = self.get_new_uvar();
                let seq_var = self.infer_var_expr(seq_expr.as_ref(), scope)?;

                let start_t = self.infer_utype_expr(start_expr.as_ref(), scope)?;
                let len_t = self.infer_utype_expr(len_expr.as_ref(), scope)?;

                // start_t and len_t must both be unsigned integers, but are not currently required to unify with each other
                self.unify_utype_baseset(start_t, BaseSet::UAny32)?;
                self.unify_utype_baseset(len_t, BaseSet::UAny32)?;

                // ensure that seq_t is a sequence type, and then equate it to newvar
                let elem_var = self.get_new_uvar();
                self.unify_var_proj_elem(seq_var, elem_var)?;
                self.unify_var_pair(newvar, seq_var)?;

                newvar
            }
            Expr::Append(seq0, seq1) => {
                let newvar = self.get_new_uvar();
                let seq0_var = self.infer_var_expr(seq0.as_ref(), scope)?;
                let seq1_var = self.infer_var_expr(seq1.as_ref(), scope)?;

                let elem_var = self.get_new_uvar();

                self.unify_var_pair(seq0_var, seq1_var)?;
                self.unify_var_proj_elem(seq0_var, elem_var)?;
                self.unify_var_proj_elem(newvar, elem_var)?;

                newvar
            }
            Expr::FlatMap(f_expr, seq_expr) => {
                let newvar = self.get_new_uvar();

                let (in_v, out_v) = self.infer_vars_expr_lambda(f_expr.as_ref(), scope)?;
                let seq_v = self.infer_var_expr(seq_expr.as_ref(), scope)?;

                let out_elem_v = self.get_new_uvar();

                self.unify_var_proj_elem(seq_v, in_v)?;
                self.unify_var_proj_elem(out_v, out_elem_v)?;
                self.unify_var_pair(newvar, out_v)?;

                newvar
            }
            Expr::FlatMapAccum(f_expr, acc_expr, acc_vt, seq_expr) => {
                /*
                    FlatMapAccum
                    :: ((acc, x) -> (acc, [y]))     (f_expr)
                    -> acc                          (acc_expr)
                    -> Vt(acc)                      (acc_vt)
                    -> [x]                          (seq_expr)
                    -> [y]                          ($ys_var)
                */
                let ys_var = self.get_new_uvar();

                let (acc_x_var, acc_ys_var) = self.infer_vars_expr_lambda(f_expr, scope)?;
                let acc_var = self.infer_var_expr_acc(acc_expr, acc_vt.as_ref(), scope)?;
                let xs_var = self.infer_var_expr(seq_expr, scope)?;
                let x_var = self.get_new_uvar();
                let y_var = self.get_new_uvar();

                self.unify_var_proj_elem(ys_var, y_var)?;
                self.unify_var_proj_elem(xs_var, x_var)?;

                // constrain the shape to be exactly the tuple we expect
                self.unify_var_utype(
                    acc_x_var,
                    Rc::new(UType::Tuple(vec![acc_var.into(), x_var.into()])),
                )?;
                self.unify_var_utype(
                    acc_ys_var,
                    Rc::new(UType::Tuple(vec![acc_var.into(), ys_var.into()])),
                )?;

                ys_var
            }
            Expr::LeftFold(f_expr, acc_expr, acc_vt, seq_expr) => {
                /*
                    LeftFold
                    :: ((acc, x) -> acc)            (f_expr)
                    -> acc                          (acc_expr)
                    -> Vt(acc)                      (acc_vt)
                    -> [x]                          (seq_expr)
                    -> acc                          ($newvar)
                */
                let newvar = self.get_new_uvar();

                let (acc_x_var, ret_var) = self.infer_vars_expr_lambda(f_expr, scope)?;
                let acc_var = self.infer_var_expr_acc(acc_expr, acc_vt.as_ref(), scope)?;
                let xs_var = self.infer_var_expr(seq_expr, scope)?;
                let x_var = self.get_new_uvar();

                self.unify_var_proj_elem(xs_var, x_var)?;

                self.unify_var_utype(
                    acc_x_var,
                    Rc::new(UType::Tuple(vec![acc_var.into(), x_var.into()])),
                )?;
                self.unify_var_pair(acc_var, ret_var)?;
                self.unify_var_pair(newvar, acc_var)?;

                newvar
            }
            Expr::FindByKey(_mode, f_get_key, query_key, seq_expr) => {
                // NOTE - KeySearch ~> (x -> key) -> key -> [x] -> Option(T), where key ~ OrdKey
                let newvar = self.get_new_uvar();

                let (elem_var, ret_var) = self.infer_vars_expr_lambda(f_get_key, scope)?;
                let key_var = self.infer_var_expr(query_key, scope)?;
                self.unify_var_constraint(key_var, Constraint::OrdKey)?;
                let xs_var = self.infer_var_expr(seq_expr, scope)?;

                let x_var = self.get_new_uvar();

                self.unify_var_proj_elem(xs_var, x_var)?;
                self.unify_var_pair(ret_var, key_var)?;
                self.unify_var_pair(elem_var, x_var)?;
                self.unify_var_utype(newvar, Rc::new(UType::Option(x_var.into())))?;

                newvar
            }
            Expr::FlatMapList(f_expr, ret_type, seq_expr) => {
                // NOTE - (([y], x) -> [y]) -> Vt(y) -> [x] -> [y]
                let ys_var = self.get_new_uvar();

                let (init_x_var, tail_var) = self.infer_vars_expr_lambda(f_expr, scope)?;
                let xs_var = self.infer_var_expr(seq_expr, scope)?;
                let x_var = self.get_new_uvar();
                let y_var = self.get_new_uvar();

                self.unify_var_proj_elem(ys_var, y_var)?;
                self.unify_var_proj_elem(xs_var, x_var)?;
                self.unify_var_valuetype(y_var, ret_type.as_ref())?;
                self.unify_var_pair(ys_var, tail_var)?;

                // constrain the shape of the lambda head-var type (`init_x_var` from `f_expr`) to match the expected tuple-shape `([y], x)`
                self.unify_var_utype(
                    init_x_var,
                    Rc::new(UType::Tuple(vec![ys_var.into(), x_var.into()])),
                )?;

                ys_var
            }
            Expr::EnumFromTo(start, stop) => {
                let newvar = self.get_new_uvar();
                let start_var = self.infer_var_expr(start, scope)?;
                let stop_var = self.infer_var_expr(stop, scope)?;

                self.unify_var_baseset(start_var, BaseSet::UAny32)?;
                self.unify_var_pair(start_var, stop_var)?;

                self.unify_var_proj_elem(newvar, start_var)?;

                newvar
            }
            Expr::Dup(count, x) => {
                let newvar = self.get_new_uvar();
                let count_var = self.infer_var_expr(count, scope)?;
                let x_var = self.infer_var_expr(x, scope)?;

                self.unify_var_baseset(count_var, BaseSet::UAny32)?;
                self.unify_var_proj_elem(newvar, x_var)?;

                newvar
            }
            Expr::LiftOption(opt) => {
                let newvar = self.get_new_uvar();

                let inner_var = if let Some(expr) = opt.as_ref() {
                    self.infer_var_expr(expr, scope)?
                } else {
                    self.get_new_uvar()
                };

                self.unify_var_utype(
                    newvar,
                    Rc::new(UType::Option(Rc::new(UType::Var(inner_var)))),
                )?;

                newvar
            }
        })
    }

    fn infer_utype_expr(&mut self, e: &Expr, scope: &'_ UScope<'_>) -> TCResult<Rc<UType>> {
        let var = self.infer_var_expr(e, scope)?;
        Ok(Rc::new(UType::Var(var)))
    }

    fn infer_var_num_tree(&mut self, e: &NExpr, scope: &'_ UScope<'_>) -> TCResult<(UVar, NumRep)> {
        let (top_var, top_rep) = match e {
            NExpr::NumVar(v_ident) => {
                let occ_var = self.get_new_uvar_numtree();
                match scope.get_uvar_by_name(v_ident) {
                    Some(uv) => {
                        self.unify_var_pair(occ_var, uv)?;
                        let rep = self.get_var_numrep(occ_var)?;
                        (occ_var, rep)
                    }
                    None => {
                        return Err(TCErrorKind::Inference(
                            occ_var,
                            InferenceError::UnscopedVariable(v_ident.clone()),
                        )
                        .into());
                    }
                }
            }
            NExpr::Const(tc) => {
                let rep = tc.get_rep();
                let var = match rep {
                    NumRep::AUTO => {
                        let this_var = self.get_new_uvar_numtree();
                        let bounds = ZBounds::singleton(tc.as_raw_value().clone());
                        self.unify_var_constraint(
                            this_var,
                            Constraint::NumTree(IntSet::from_bounds(&bounds)),
                        )?;
                        this_var
                    }
                    NumRep::U8 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::U8)))?
                            .0
                    }
                    NumRep::I8 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::I8)))?
                            .0
                    }
                    NumRep::U16 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::U16)))?
                            .0
                    }
                    NumRep::I16 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::I16)))?
                            .0
                    }
                    NumRep::U32 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::U32)))?
                            .0
                    }
                    NumRep::I32 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::I32)))?
                            .0
                    }
                    NumRep::U64 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::U64)))?
                            .0
                    }
                    NumRep::I64 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::I64)))?
                            .0
                    }
                };
                (var, rep)
            }
            NExpr::BinOp(bin_op, lhs, rhs) => {
                let this_var = self.get_new_uvar_numtree();
                let (l_var, l_rep) = self.infer_var_num_tree(&lhs, scope)?;
                let (r_var, r_rep) = self.infer_var_num_tree(&rhs, scope)?;
                let cast_rep = bin_op.cast_rep();
                let this_rep = match (l_rep, r_rep) {
                    (NumRep::AUTO, NumRep::AUTO) => {
                        self.unify_var_pair(this_var, l_var)?;
                        self.unify_var_pair(this_var, r_var)?;
                        if let Some(rep) = cast_rep {
                            self.unify_var_rep(this_var, NumRep::Concrete(rep))?;
                            NumRep::Concrete(rep)
                        } else {
                            NumRep::AUTO
                        }
                    }
                    (rep0, rep1) if rep0 == rep1 => {
                        if let Some(rep) = cast_rep {
                            let rep = rep.into();
                            self.unify_var_rep(this_var, rep)?;
                            rep
                        } else {
                            self.unify_var_rep(this_var, rep0)?;
                            rep0
                        }
                    }
                    (rep0, rep1) => {
                        if let Some(rep) = cast_rep {
                            let rep = rep.into();
                            self.unify_var_rep(this_var, rep)?;
                            if l_rep.is_auto() {
                                debug_assert!(!r_rep.is_auto());
                                self.unify_var_pair(this_var, l_var)?;
                            }
                            if r_rep.is_auto() {
                                debug_assert!(!l_rep.is_auto());
                                self.unify_var_pair(this_var, r_var)?;
                            }
                            rep
                        } else {
                            if l_rep.is_auto() {
                                debug_assert!(!r_rep.is_auto());
                                self.unify_var_rep(this_var, rep1)?;
                                self.unify_var_rep(l_var, rep1)?;
                                rep1
                            } else if r_rep.is_auto() {
                                self.unify_var_rep(this_var, rep0)?;
                                self.unify_var_rep(r_var, rep0)?;
                                rep0
                            } else {
                                return Err(TCErrorKind::from((
                                    this_var,
                                    InferenceError::Ambiguous,
                                ))
                                .into());
                            }
                        }
                    }
                };
                (this_var, this_rep)
            }
            NExpr::UnaryOp(unary_op, expr) => {
                let this_var = self.get_new_uvar_numtree();
                let (inner_var, inner_rep) = self.infer_var_num_tree(expr, scope)?;
                let cast_rep = unary_op.cast_rep();
                let this_rep = match inner_rep {
                    NumRep::AUTO => {
                        self.unify_var_pair(this_var, inner_var)?;
                        if let Some(m_rep) = cast_rep {
                            let n_rep = NumRep::Concrete(m_rep);
                            self.unify_var_rep(this_var, n_rep)?;
                            n_rep
                        } else {
                            NumRep::AUTO
                        }
                    }
                    rep0 => {
                        if let Some(m_rep) = cast_rep {
                            let n_rep = m_rep.into();
                            self.unify_var_rep(this_var, n_rep)?;
                            n_rep
                        } else {
                            self.unify_var_rep(this_var, rep0)?;
                            rep0
                        }
                    }
                };
                (this_var, this_rep)
            }
            &NExpr::Cast(cast_op, ref expr) => {
                let this_var = self.get_new_uvar_numtree();
                let (inner_var, inner_rep) = self.infer_var_num_tree(expr, scope)?;
                let m_rep = cast_op.out_rep;
                let cast_rep = NumRep::Concrete(m_rep);
                if inner_rep.is_auto() {
                    // not yet known; see `pending_cast_defaults`
                    self.check_var_is_numeric(inner_var)?;
                    self.pending_cast_defaults.push((inner_var, cast_rep));
                }
                self.unify_var_rep(this_var, cast_rep)?;
                (this_var, cast_rep)
            }
        };
        Ok((top_var, top_rep))
    }

    /// Given a NumRep, attempts to unify its implied type with the metavariable.
    ///
    /// Will only fail for `NumRep::Auto` when the the variable has non-numeric constraints already
    fn unify_var_rep(&mut self, var: UVar, rep: NumRep) -> TCResult<()> {
        if rep.is_auto() {
            self.check_var_is_numeric(var)?;
            return Ok(());
        }
        let t = UType::Int(IntType::Prim(PrimInt::try_from(rep).unwrap()));
        self.unify_var_utype(var, Rc::new(t))
    }

    fn check_var_is_numeric(&self, var: UVar) -> TCResult<()> {
        let var0 = self.get_canonical_uvar(var);
        let cx = &self.constraints[var0.0];
        match cx {
            Constraints::Indefinite => {}
            Constraints::Variant(..) => return Err(TCErrorKind::NonNumeric(var, cx.clone()).into()),
            Constraints::Invariant(c) => match c {
                Constraint::Equiv(ut) => match ut.as_ref() {
                    UType::Empty => {
                        log::warn!("check_var_is_numeric: {var} ~ Empty");
                    }
                    UType::Hole => {
                        log::warn!("check_var_is_numeric: {var} ~ Hole");
                    }
                    UType::Var(v) => {
                        unreachable!(
                            "var-var equivalence should have been aliased instead: {var} -> {var0} ~ {v}"
                        )
                    }
                    UType::Int(..) => {}
                    UType::Base(b) if b.is_numeric() => {}
                    _ => return Err(TCErrorKind::NonNumeric(var, cx.clone()).into()),
                },
                Constraint::Elem(bs) => match bs {
                    BaseSet::Single(b) if b.is_numeric() => {}
                    BaseSet::U(set) if !set.is_empty() => {}
                    BaseSet::U(set) => {
                        log::warn!("check_var_is_numeric: {var} ~ {set}");
                    }
                    _ => return Err(TCErrorKind::NonNumeric(var, cx.clone()).into()),
                },
                Constraint::Proj(_proj) => {
                    return Err(TCErrorKind::NonNumeric(var, cx.clone()).into());
                }
                // read as `Elem(BaseSet::UAny)` until decided
                Constraint::NumTree(..) | Constraint::OrdKey => {}
            },
        }
        Ok(())
    }

    /// Speculatively determines the `NumRep` corresponding to the type of a meta-variable.
    ///
    /// If a single solution is not found, returns `NumRep::Auto`.
    fn get_var_numrep(&self, uv: UVar) -> TCResult<NumRep> {
        let var = self.get_canonical_uvar(uv);
        let cx = &self.constraints[var.0];
        match cx {
            Constraints::Indefinite => Ok(NumRep::Auto),
            Constraints::Variant(_id) => Err(TCErrorKind::NonNumeric(uv, cx.clone()).into()),
            Constraints::Invariant(c) => match c {
                Constraint::Equiv(ut) => match ut.as_ref() {
                    UType::Empty => {
                        log::warn!("get_var_numrep: {uv} ~ Empty");
                        Ok(NumRep::Auto)
                    }
                    UType::Hole => {
                        log::warn!("get_var_numrep: {uv} ~ Hole");
                        Ok(NumRep::Auto)
                    }
                    UType::ViewObj => Err(TCErrorKind::NonNumeric(uv, cx.clone()).into()),
                    UType::Var(uvar) => {
                        log::warn!("get_var_numrep: {uv} -> {var} ~ Var({uvar})");
                        if *uvar == var {
                            unreachable!("canonical uvar {var} equated to itself");
                        } else if self.get_canonical_uvar(*uvar) == var {
                            unreachable!(
                                "canonical uvar {var} equated to member of its own alias-group ({uvar})"
                            );
                        } else {
                            unreachable!(
                                "get_var_numrep: {uv} ~ Var({uvar}) (not in its alias-group)"
                            );
                        }
                    }
                    UType::Base(bt) => match bt {
                        BaseType::Char | BaseType::Bool => {
                            Err(TCErrorKind::NonNumeric(uv, cx.clone()).into())
                        }
                        _ => {
                            // unwrap is safe because char and bool are precluded already
                            let pt = PrimInt::try_from(*bt).unwrap();
                            let rep = MachineRep::from(pt);
                            Ok(NumRep::Concrete(rep))
                        }
                    },
                    UType::Tuple(..)
                    | UType::Record(..)
                    | UType::Seq(..)
                    | UType::Option(..)
                    | UType::PhantomData(..) => Err(TCErrorKind::NonNumeric(uv, cx.clone()).into()),
                    UType::Int(it) => Ok(NumRep::Concrete(it.to_prim().into())),
                },
                Constraint::Elem(bs) => match bs {
                    BaseSet::Single(bt) => {
                        let prim = PrimInt::try_from(*bt)
                            .map_err(|_| TCErrorKind::NonNumeric(uv, cx.clone()))?;
                        let rep = MachineRep::from(prim);
                        Ok(NumRep::Concrete(rep))
                    }
                    BaseSet::U(set) => match set.as_singleton() {
                        Some(bt) => {
                            // Uintset only contains numeric base-types, so this unwrap is safe
                            let prim = PrimInt::try_from(bt).unwrap();
                            let rep = MachineRep::from(prim);
                            Ok(NumRep::Concrete(rep))
                        }
                        None => {
                            if set.is_empty() {
                                Err(TCErrorKind::NoSolution(uv).into())
                            } else {
                                log::info!(
                                    "get_var_numrep: {uv} ~ Elem({set}) has multiple potential solutions, inferring Auto"
                                );
                                Ok(NumRep::Auto)
                            }
                        }
                    },
                },
                Constraint::Proj(..) => Err(TCErrorKind::NonNumeric(uv, cx.clone()).into()),
                // read as `Elem(BaseSet::UAny)` until decided, which has several solutions
                Constraint::OrdKey => Ok(NumRep::Auto),
                Constraint::NumTree(is) => match is {
                    IntSet::Single(pt) => {
                        let rep = MachineRep::from(*pt);
                        Ok(NumRep::Concrete(rep))
                    }
                    IntSet::Z(set) => match set.as_singleton() {
                        Some(pt) => {
                            let rep = MachineRep::from(pt);
                            Ok(NumRep::Concrete(rep))
                        }
                        None => {
                            if set.is_empty() {
                                Err(TCErrorKind::NoSolution(uv).into())
                            } else {
                                log::info!(
                                    "get_var_numrep: {uv} ~ NumTree({set:?}) has multiple potential solutions, inferring Auto"
                                );
                                Ok(NumRep::Auto)
                            }
                        }
                    },
                },
            },
        }
    }

    fn infer_vars_expr_lambda<'a>(
        &mut self,
        expr: &Expr,
        scope: &'a UScope<'a>,
    ) -> TCResult<(UVar, UVar)> {
        match expr {
            Expr::Lambda(head, body) => {
                let head_var = self.get_new_uvar();
                let body_scope = USingleScope::new(scope, head, head_var);
                let body_var = self.infer_var_expr(body.as_ref(), &UScope::Single(body_scope))?;

                Ok((head_var, body_var))
            }
            _ => unreachable!("infer_utype_expr_lambda: unexpected non-lambda expr {expr:?}"),
        }
    }

    /// Attempt to substitute a variable for a VType with at least one more level of refinement
    ///
    /// If there is no possible direct substitution for a VType (i.e. no known constraints),
    /// or multiple possible non-base solutions that cannot be easily tie-broken, returns Ok(None).
    ///
    /// If the only possible refinement would be the identity transformation modulo aliasing, likewise returns
    /// Ok(None).
    ///
    /// If an occurs check fails, returns the corresponding `Err(_)` value.
    ///
    /// Otherwise, returns `Ok(Some(t))` where `t` is a UType other than UType::Var(_) on `v` or an alias thereof
    pub(crate) fn substitute_uvar_vtype(&self, v: UVar) -> Result<Option<VType>, TCError> {
        self.occurs(v)?;
        Ok(match &self.constraints[self.get_canonical_uvar(v).0] {
            Constraints::Indefinite => None,
            Constraints::Variant(vmid) => Some(VType::IndefiniteUnion(*vmid)),
            Constraints::Invariant(c) => match c {
                Constraint::Equiv(ut) => Some(self.to_whnf_vtype(ut.clone())),
                Constraint::Elem(bs) => Some(VType::Base(*bs)),
                Constraint::OrdKey => Some(VType::Base(BaseSet::UAny)),
                Constraint::NumTree(is) => Some(VType::Int(*is)),
                Constraint::Proj(ps) => Some(self.proj_shape_to_vtype(ps)),
            },
        })
    }
}
// !SECTION

// SECTION - inference rules for patterns, format-levels, views, and dynamic formats
impl TypeChecker {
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

    fn unify_utype_format_match_case(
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

    fn unify_utype_expr_match_case<'a>(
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

    /// `placeholder`, if supplied, is reused as the level's cache entry while its body is being
    /// recursively inferred, rather than allocating a fresh `UVar` for that purpose - the latter
    /// would desynchronize `Elaborator`'s lockstep index-counting (`Elaborator::next_index`),
    /// which assumes exactly as many `UVar`s are allocated here as indices it increments while
    /// walking the same format, with no allowance for additional unaccounted-for allocations.
    /// Callers that already have such a `UVar` on hand (i.e. `Format::ItemVar`'s own `newvar`)
    /// should supply it; the fallback allocation path is for callers that run no `Elaborator`
    /// afterwards (i.e. [`TypeChecker::solve_batch_types`]).
    fn infer_var_format_level(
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

    fn infer_var_view_format(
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

    fn infer_var_dyn_format(&mut self, dynf: &DynFormat, ctxt: Ctxt<'_>) -> TCResult<UVar> {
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

    fn traverse_view_expr(&mut self, view: &ViewExpr, ctxt: Ctxt<'_>) -> TCResult<()> {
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
}
// !SECTION

// SECTION - interface between the typechecker and the rest of the crate
impl TypeChecker {
    pub(crate) fn infer_var_format_union(
        &mut self,
        branches: &[Format],
        ctxt: Ctxt<'_>,
    ) -> TCResult<UVar> {
        let newvar = self.get_new_uvar();

        for f in branches {
            match f {
                Format::Variant(lbl, inner) => {
                    let typ = self.infer_utype_format(inner.as_ref(), ctxt)?;
                    self.add_uvar_variant(newvar, lbl.clone(), typ)?;
                }
                other => {
                    let branch_type = self.infer_utype_format(other, ctxt)?;
                    self.unify_var_utype(newvar, branch_type)?;
                }
            }
        }
        Ok(newvar)
    }

    /// Assigns new meta-variables and simple constraints for a format, and returns the novel toplevel UVar
    pub(crate) fn infer_var_format(&mut self, f: &Format, ctxt: Ctxt<'_>) -> TCResult<UVar> {
        match f {
            Format::Phantom(inner) => {
                let newvar = self.get_new_uvar();
                let inner_var = self.infer_var_format(inner, ctxt)?;
                self.unify_var_utype(newvar, Rc::new(UType::PhantomData(inner_var.into())))?;
                Ok(newvar)
            }
            Format::ItemVar(level, args, views) => {
                let newvar = self.get_new_uvar();
                let level_var = if !args.is_empty() || !views.is_empty() {
                    let mut arg_scope = UMultiScope::new(ctxt.scope);
                    let mut view_scope = ViewMultiScope::new(&ctxt.views);
                    let expected = ctxt.module.get_args(*level);
                    for ((lbl, vt), arg) in Iterator::zip(expected.iter(), args.iter()) {
                        let v_arg = self.infer_var_expr(arg, ctxt.scope)?;
                        arg_scope.push(lbl.clone(), v_arg);
                        self.unify_var_valuetype(v_arg, vt)?;
                    }
                    let expected = ctxt.module.get_view_args(*level);
                    for (lbl, view_x) in Iterator::zip(expected.iter(), views.iter()) {
                        self.traverse_view_expr(view_x, ctxt)?;
                        view_scope.push_view(lbl.clone());
                    }
                    let new_scope = UScope::Multi(&arg_scope);
                    let tmp = ctxt.with_scope(&new_scope);
                    let new_ctxt = tmp.with_view_bindings(&view_scope);
                    self.infer_var_format_level(*level, new_ctxt, Some(newvar))?
                } else {
                    self.infer_var_format_level(*level, ctxt, Some(newvar))?
                };
                self.unify_var_pair(newvar, level_var)?;
                Ok(newvar)
            }
            Format::RecVar(_) => unreachable!(
                "Format::RecVar is rewritten to ItemVar at batch registration; never appears in a stored Format"
            ),
            Format::ForEach(expr, lbl, inner) => {
                let newvar = self.get_new_uvar();
                let v_expr = self.infer_var_expr(expr, ctxt.scope)?;
                let v_elem = self.get_new_uvar();
                self.unify_var_proj_elem(v_expr, v_elem)?;
                let new_scope = UScope::Single(USingleScope::new(ctxt.scope, lbl, v_elem));
                let new_ctxt = ctxt.with_scope(&new_scope);
                let t_inner = self.infer_utype_format(inner.as_ref(), new_ctxt)?;
                self.unify_var_utype(newvar, Rc::new(UType::seq(t_inner)))?;
                Ok(newvar)
            }
            Format::FailWith(_) => Ok(self.init_var_simple(UType::Empty)?.0),
            Format::SkipRemainder | Format::EndOfInput | Format::Align(_) => {
                Ok(self.init_var_simple(UType::UNIT)?.0)
            }
            Format::DecodeBytes(expr, inner) => {
                let newvar = self.get_new_uvar();

                let v_expr = self.infer_var_expr(expr, ctxt.scope)?;
                let v_inner = self.infer_var_format(inner.as_ref(), ctxt)?;

                // we can only apply DecodeBytes to expressions of type `Seq(U8)`.
                self.unify_var_utype(
                    v_expr,
                    Rc::new(UType::seq(Rc::new(UType::Base(BaseType::U8)))),
                )?;

                // provided the previous unification succeeded, our output type is equivalent to the inferred type of the inner format
                self.unify_var_pair(newvar, v_inner)?;

                Ok(newvar)
            }
            Format::ParseFromView(view, inner) => {
                let newvar = self.get_new_uvar();

                // view requires discovery but will always have View-kind
                self.traverse_view_expr(view, ctxt)?;

                // infer inner-format type and equate it with newvar
                let v_inner = self.infer_var_format(inner.as_ref(), ctxt)?;
                self.unify_var_pair(newvar, v_inner)?;

                Ok(newvar)
            }
            Format::Byte(_set) => {
                // REVIEW - is there a better approach when matching an empty set of bytes?
                if _set.is_empty() {
                    Ok(self.init_var_simple(UType::Empty)?.0)
                } else {
                    Ok(self.init_var_simple(UType::Base(BaseType::U8))?.0)
                }
            }
            Format::Variant(cname, inner) => {
                let newvar = self.get_new_uvar();
                let t_inner = self.infer_utype_format(inner.as_ref(), ctxt)?;
                self.add_uvar_variant(newvar, cname.clone(), t_inner)?;
                Ok(newvar)
            }
            Format::Union(branches) | Format::UnionNondet(branches) => {
                let newvar = self.infer_var_format_union(branches, ctxt)?;
                Ok(newvar)
            }
            Format::Tuple(ts) => {
                let newvar = self.get_new_uvar();
                let mut uts = Vec::with_capacity(ts.len());
                for t in ts {
                    uts.push(self.infer_utype_format(t, ctxt)?);
                }
                self.unify_var_utype(newvar, Rc::new(UType::Tuple(uts)))?;
                Ok(newvar)
            }
            Format::Sequence(ts) => {
                let newvar = self.get_new_uvar();
                let elem_v = self.get_new_uvar();
                for t in ts {
                    let v = self.infer_var_format(t, ctxt)?;
                    self.unify_var_pair(elem_v, v)?;
                }
                self.unify_var_utype(newvar, Rc::new(UType::seq(Rc::new(UType::Var(elem_v)))))?;
                Ok(newvar)
            }
            Format::Repeat(inner) | Format::Repeat1(inner) => {
                let newvar = self.get_new_uvar();
                let t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(newvar, Rc::new(UType::seq(t)))?;
                Ok(newvar)
            }
            Format::RepeatCount(n, inner) => {
                let newvar = self.get_new_uvar();
                let n_type = self.infer_utype_expr(n, ctxt.scope)?;
                // NOTE - we don't care about the constraint, only whether it was successfully computed
                let _constraint = self.unify_utype_baseset(n_type, BaseSet::UAny)?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(newvar, Rc::new(UType::seq(inner_t)))?;
                Ok(newvar)
            }
            Format::RepeatBetween(_range, inner) => {
                let newvar = self.get_new_uvar();
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(newvar, Rc::new(UType::seq(inner_t)))?;
                Ok(newvar)
            }
            Format::RepeatUntilLast(f, inner) => {
                let newvar = self.get_new_uvar();
                let (in_var, out_var) = self.infer_vars_expr_lambda(f, ctxt.scope)?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(in_var, inner_t.clone())?;
                self.unify_var_utype(out_var, Rc::new(UType::Base(BaseType::Bool)))?;
                self.unify_var_utype(newvar, Rc::new(UType::seq(inner_t)))?;
                Ok(newvar)
            }
            Format::RepeatUntilSeq(f, inner) => {
                let newvar = self.get_new_uvar();
                let (in_var, out_var) = self.infer_vars_expr_lambda(f, ctxt.scope)?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(in_var, Rc::new(UType::seq(inner_t.clone())))?;
                self.unify_var_utype(out_var, Rc::new(UType::Base(BaseType::Bool)))?;
                self.unify_var_utype(newvar, Rc::new(UType::seq(inner_t)))?;
                Ok(newvar)
            }
            Format::AccumUntil(lambda_acc_seq, lambda_acc_elt, init_acc, vt_acc, inner) => {
                // NOTE - ((acc, [x]) -> bool) -> ((acc. x) -> acc) -> acc -> Vt(acc) -> x -> (acc, [x])
                let newvar = self.get_new_uvar();
                let (acc_seq_var, done_var) =
                    self.infer_vars_expr_lambda(lambda_acc_seq, ctxt.scope)?;
                let (acc_elt_var, update_var) =
                    self.infer_vars_expr_lambda(lambda_acc_elt, ctxt.scope)?;
                let acc_var = self.infer_var_expr(init_acc, ctxt.scope)?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;

                // establish known equivalences

                // Initial accumulator value has the declared type
                self.unify_var_valuetype(acc_var, vt_acc.as_ref())?;

                // terminal predicate is (acc, [x]) -> bool
                self.unify_var_utype(
                    acc_seq_var,
                    Rc::new(UType::tuple([
                        UType::Var(acc_var),
                        UType::seq(inner_t.clone()),
                    ])),
                )?;
                self.unify_var_utype(done_var, Rc::new(UType::Base(BaseType::Bool)))?;

                // update function is (acc, x) -> acc
                self.unify_var_utype(
                    acc_elt_var,
                    Rc::new(UType::tuple([UType::Var(acc_var), (*inner_t).clone()])),
                )?;
                self.unify_var_pair(update_var, acc_var)?;

                // assign correct type to newvar
                self.unify_var_pair(newvar, acc_seq_var)?;
                Ok(newvar)
            }
            Format::Maybe(cond, inner) => {
                let newvar = self.get_new_uvar();
                let cond_var = self.infer_var_expr(cond, ctxt.scope)?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(cond_var, Rc::new(UType::Base(BaseType::Bool)))?;
                self.unify_var_utype(newvar, Rc::new(UType::Option(inner_t)))?;
                Ok(newvar)
            }
            Format::Peek(peek) => {
                let newvar = self.get_new_uvar();
                let peek_t = self.infer_utype_format(peek, ctxt)?;
                self.unify_var_utype(newvar, peek_t)?;
                Ok(newvar)
            }
            Format::SkipTo(inner) => {
                // (count, value), with `count` typed as `Format::Pos` is
                let newvar = self.get_new_uvar();
                let count_var = self.get_new_uvar();
                self.unify_var_baseset(
                    count_var,
                    BaseSet::U(UintSet::any_default(BitWidth::Bits64)),
                )?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(
                    newvar,
                    Rc::new(UType::Tuple(vec![Rc::new(UType::Var(count_var)), inner_t])),
                )?;
                Ok(newvar)
            }
            Format::PeekNot(peek) => {
                let newvar = self.init_var_simple(UType::UNIT)?.0;
                let _peek_t = self.infer_utype_format(peek, ctxt)?;
                Ok(newvar)
            }
            Format::Slice(sz, inner) => {
                let newvar = self.get_new_uvar();
                let sz_t = self.infer_utype_expr(sz, ctxt.scope)?;
                self.unify_utype_baseset(sz_t, BaseSet::UAny32)?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(newvar, inner_t)?;
                Ok(newvar)
            }
            Format::Bits(inner) => {
                let newvar = self.get_new_uvar();
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(newvar, inner_t)?;
                Ok(newvar)
            }
            Format::WithRelativeOffset(addr, offs, inner) => {
                let newvar = self.get_new_uvar();
                let addr_var = self.infer_var_expr(addr, ctxt.scope)?;
                let offs_var = self.infer_var_expr(offs, ctxt.scope)?;
                self.unify_var_baseset(addr_var, BaseSet::UAny32)?;
                self.unify_var_baseset(offs_var, BaseSet::UAny32)?;
                // REVIEW - without unification below, the current implementation fails to resolve unique solutions for at least one metavariable
                self.unify_var_pair(addr_var, offs_var)?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(newvar, inner_t)?;
                Ok(newvar)
            }
            Format::Map(inner, f) => {
                let newvar = self.get_new_uvar();
                let inner_t = self.infer_utype_format(inner, ctxt)?;

                let (in_v, out_var) = self.infer_vars_expr_lambda(f, ctxt.scope)?;
                self.unify_var_utype(in_v, inner_t)?;
                self.unify_var_pair(newvar, out_var)?;
                Ok(newvar)
            }
            Format::Where(inner, cond) => {
                let newvar = self.get_new_uvar();
                let inner_t = self.infer_utype_format(inner, ctxt)?;

                let (in_v, out_var) = self.infer_vars_expr_lambda(cond.as_ref(), ctxt.scope)?;
                self.unify_var_pair(newvar, in_v)?;
                self.unify_var_utype(newvar, inner_t)?;
                self.unify_var_utype(out_var, Rc::new(UType::Base(BaseType::Bool)))?;
                Ok(newvar)
            }
            Format::Compute(x) => {
                let newvar = self.get_new_uvar();
                let xt = self.infer_utype_expr(x, ctxt.scope)?;
                self.unify_var_utype(newvar, xt)?;
                Ok(newvar)
            }
            Format::Let(lab, x, inner) => {
                let newvar = self.get_new_uvar();
                let xvar = self.infer_var_expr(x, ctxt.scope)?;
                let new_scope = UScope::Single(USingleScope::new(ctxt.scope, lab, xvar));
                let new_ctxt = ctxt.with_scope(&new_scope);
                let inner_t = self.infer_utype_format(inner, new_ctxt)?;
                self.unify_var_utype(newvar, inner_t)?;
                Ok(newvar)
            }
            Format::LetView(lab, inner) => {
                let newvar = self.get_new_uvar();
                let new_ctxt = ctxt.with_view_binding(lab);
                let inner_t = self.infer_utype_format(inner, new_ctxt)?;
                self.unify_var_utype(newvar, inner_t)?;
                Ok(newvar)
            }
            Format::Match(x, branches) => {
                let newvar = self.get_new_uvar();
                let tx = self.infer_utype_expr(x, ctxt.scope)?;
                for (pat, rhs) in branches.iter() {
                    self.unify_utype_format_match_case(tx.clone(), pat, newvar, rhs, ctxt)?;
                }
                Ok(newvar)
            }
            Format::Dynamic(lbl, dynf, inner) => {
                let newvar = self.get_new_uvar();
                let uv_dynf = self.infer_var_dyn_format(dynf, ctxt)?;
                let new_ctxt = ctxt.with_dyn_binding(lbl, uv_dynf);
                let inner_t = self.infer_utype_format(inner, new_ctxt)?;
                self.unify_var_utype(newvar, inner_t)?;
                Ok(newvar)
            }
            Format::Apply(label) => {
                let newvar = self.get_new_uvar();
                let uv_dynf = ctxt
                    .dyn_s
                    .get_dynf_var_by_name(label)
                    .unwrap_or_else(|| panic!("missing dynformat {label}"));
                self.unify_var_pair(newvar, uv_dynf)?;
                Ok(newvar)
            }
            Format::Pos => {
                let newvar = self.get_new_uvar();
                self.unify_var_baseset(newvar, BaseSet::U(UintSet::any_default(BitWidth::Bits64)))?;
                Ok(newvar)
            }
            Format::LetFormat(f0, name, f) => {
                let newvar = self.get_new_uvar();
                let f0_v = self.infer_var_format(f0, ctxt)?;
                let scope = UScope::Single(USingleScope::new(ctxt.scope, name, f0_v));
                let new_ctxt = ctxt.with_scope(&scope);
                let f_v = self.infer_var_format(f, new_ctxt)?;
                self.unify_var_pair(newvar, f_v)?;
                Ok(newvar)
            }
            Format::MonadSeq(f0, f) => {
                let newvar = self.get_new_uvar();
                let _f0_v = self.infer_var_format(f0, ctxt)?;
                let f_v = self.infer_var_format(f, ctxt)?;
                self.unify_var_pair(newvar, f_v)?;
                Ok(newvar)
            }
            Format::Hint(.., inner) => {
                let newvar = self.get_new_uvar();
                let inner_v = self.infer_var_format(inner, ctxt)?;
                self.unify_var_pair(newvar, inner_v)?;
                Ok(newvar)
            }
            #[cfg(feature = "format_enforce")]
            Format::Enforce(inner) => {
                let newvar = self.get_new_uvar();
                let inner_v = self.infer_var_format(inner, ctxt)?;
                self.unify_var_pair(newvar, inner_v)?;
                Ok(newvar)
            }
            Format::Permit(inner, dft) => {
                let newvar = self.get_new_uvar();
                let inner_v = self.infer_var_format(inner, ctxt)?;
                let dft_v = self.infer_var_expr(dft, ctxt.scope)?;
                self.unify_var_pair(newvar, inner_v)?;
                self.unify_var_pair(newvar, dft_v)?;
                Ok(newvar)
            }
            Format::LiftedOption(opt_f) => {
                let newvar = self.get_new_uvar();
                let inner_var = match opt_f {
                    None => self.get_new_uvar(),
                    Some(inner_f) => self.infer_var_format(inner_f, ctxt)?,
                };
                self.unify_var_utype(newvar, Rc::new(UType::Option(inner_var.into())))?;
                Ok(newvar)
            }
            Format::WithView(view, vf) => {
                let newvar = self.get_new_uvar();

                // fully explore the ViewExpr
                self.traverse_view_expr(view, ctxt)?;

                let vf_var = self.infer_var_view_format(vf, ctxt)?;
                self.unify_var_pair(newvar, vf_var)?;
                Ok(newvar)
            }
        }
    }

    pub(crate) fn infer_utype_format(
        &mut self,
        format: &Format,
        ctxt: Ctxt<'_>,
    ) -> TCResult<Rc<UType>> {
        let uv = self.infer_var_format(format, ctxt)?;
        Ok(uv.into())
    }

    /// Infers the type of `level`, which no call has reached, with its parameters bound to
    /// their declared types (as the `Format::ItemVar` arm would bind them to a call's
    /// arguments).
    fn infer_unreached_level(&mut self, level: usize, module: &FormatModule) -> TCResult<UVar> {
        let scope = UScope::Empty;
        let ctxt = Ctxt::new(module, &scope);
        let mut arg_scope = UMultiScope::new(&scope);
        for (lbl, vt) in module.get_args(level) {
            let v_arg = self.get_new_uvar();
            self.unify_var_valuetype(v_arg, vt)?;
            arg_scope.push(lbl.clone(), v_arg);
        }
        let level_scope = UScope::Multi(&arg_scope);
        self.infer_var_format_level(level, ctxt.with_scope(&level_scope), None)
    }

    /// Unifies each [`Self::pending_recs`] entry with its level's variable, inferring any level
    /// that hasn't been reached (which may add further entries).
    ///
    /// In [`Self::infer_module`], every level has been inferred by the time this runs, so it
    /// allocates no `UVar`s there and leaves the `Elaborator`'s lockstep count intact.
    pub(super) fn resolve_pending_recs(&mut self, module: &FormatModule) -> TCResult<()> {
        while let Some((uv, level)) = self.pending_recs.pop() {
            let level_var = match self.level_vars.get(&level) {
                Some(&v) => v,
                None => self.infer_unreached_level(level, module)?,
            };
            self.unify_var_pair(uv, level_var)?;
        }
        Ok(())
    }

    /// Gives each [`Self::pending_cast_defaults`] operand that is still without a
    /// representation the representation of its cast. Allocates no `UVar`s.
    pub(super) fn apply_cast_defaults(&mut self) -> TCResult<()> {
        for (uv, rep) in std::mem::take(&mut self.pending_cast_defaults) {
            if self.get_var_numrep(uv)?.is_auto() {
                self.unify_var_rep(uv, rep)?;
            }
        }
        Ok(())
    }

    pub(crate) fn infer_module(module: &FormatModule, top_format: &Format) -> TCResult<Self> {
        let mut this = Self::new();
        let scope = UScope::Empty;
        let ctxt = Ctxt::new(module, &scope);

        let mut unexplored = BTreeSet::from_iter(0..module.formats.len());

        let _ = this.infer_var_format(top_format, ctxt)?;
        let mut seen_levels = this.level_vars.keys().copied().collect::<BTreeSet<usize>>();
        for already_seen in seen_levels.iter() {
            unexplored.remove(already_seen);
        }

        loop {
            let Some(next_level) = unexplored.pop_first() else {
                break;
            };
            let var = this.infer_var_format(module.get_format(next_level), ctxt)?;
            // Record `next_level` (unreachable from `top_format`) as if it had been reached via `ItemVar`, so that
            // later references to it hit the cache in `infer_var_format_level` rather than re-inferring its body, and
            // so that `lookup_level_var` can find it. An entry may already exist if the body is self-referential
            // (via `Phantom`), in which case it is kept.
            //
            // NOTE - `Elaborator::elaborate_module` must record `t_formats` identically, or `UVar` allocation and
            // `Elaborator::next_index` will desynchronize.
            this.level_vars.entry(next_level).or_insert(var);
            let all_seen_levels = this.level_vars.keys().copied().collect::<BTreeSet<usize>>();
            for just_seen in all_seen_levels.difference(&seen_levels) {
                unexplored.remove(just_seen);
            }
            seen_levels = all_seen_levels;
        }
        this.resolve_pending_recs(module)?;
        this.apply_cast_defaults()?;
        this.check_unique_solutions()?;
        Ok(this)
    }

    /// Typechecks the recursive-batch members at `levels` of `module` (and every level they
    /// reference), and returns each member's type in the form registration's own inference
    /// (`FormatModule::infer_format_type`) gives a format, except that a reference back to a batch
    /// level whose type is still being expanded is [`ValueType::Rec`] rather than a placeholder
    /// (see [`Self::legacy_valuetype_var`]). Used by `FormatModule::infer_batch_types`.
    ///
    /// Unlike [`Self::infer_module`], this runs no `Elaborator` afterwards, so it checks only that
    /// a consistent typing exists: it does not require unique numeric solutions
    /// (`check_unique_solutions`), and it accepts recursive cycles through anonymous types
    /// (`nominal_cycles_only` unset), both of which only codegen needs.
    pub(crate) fn solve_batch_types(
        module: &FormatModule,
        levels: std::ops::Range<usize>,
    ) -> TCResult<Vec<ValueType>> {
        let mut this = Self::new();
        this.nominal_cycles_only = false;
        for level in levels.clone() {
            if this.level_vars.contains_key(&level) {
                // Already inferred, as the callee of an earlier member, with that call's
                // arguments bound to its parameters.
                continue;
            }
            // Not reached through any call yet, so its parameters are bound to their declared types
            this.infer_unreached_level(level, module)?;
        }
        this.resolve_pending_recs(module)?;
        this.apply_cast_defaults()?;

        let mut level_of: HashMap<UVar, Vec<usize>> = HashMap::new();
        for (&level, &uv) in this.level_vars.iter() {
            level_of
                .entry(this.get_canonical_uvar(uv))
                .or_default()
                .push(level);
        }
        let cx = LegacyCtxt {
            module,
            batch: levels.clone(),
            level_of,
        };
        Ok(levels
            .map(|level| {
                this.legacy_valuetype_var(this.level_vars[&level], &cx, &mut HashSet::new())
            })
            .collect())
    }

    /// Converts a solved `UType` into the `ValueType` registration's own inference would assign
    /// it. See [`Self::legacy_valuetype_var`].
    fn legacy_valuetype(
        &self,
        t: &UType,
        cx: &LegacyCtxt<'_>,
        expanding: &mut HashSet<UVar>,
    ) -> ValueType {
        match t {
            UType::Hole => ValueType::Any,
            UType::Empty => ValueType::Empty,
            UType::ViewObj => ValueType::ViewObj,
            &UType::Base(b) => ValueType::Base(b),
            &UType::Int(it) => ValueType::from(it),
            &UType::Var(uv) => self.legacy_valuetype_var(uv, cx, expanding),
            UType::Tuple(ts) => ValueType::Tuple(
                ts.iter()
                    .map(|t| self.legacy_valuetype(t, cx, expanding))
                    .collect(),
            ),
            UType::Record(fs) => ValueType::Record(
                fs.iter()
                    .map(|(lbl, t)| (lbl.clone(), self.legacy_valuetype(t, cx, expanding)))
                    .collect(),
            ),
            UType::Seq(t, _) => ValueType::Seq(Box::new(self.legacy_valuetype(t, cx, expanding))),
            UType::Option(t) => {
                ValueType::Option(Box::new(self.legacy_valuetype(t, cx, expanding)))
            }
            UType::PhantomData(t) => {
                ValueType::PhantomData(Box::new(self.legacy_valuetype(t, cx, expanding)))
            }
        }
    }

    /// Converts the solution of `uv` into the `ValueType` registration's own inference would
    /// assign it, given the levels in `cx`.
    ///
    /// Mirrors that inference's conventions rather than [`Self::reify`]'s:
    /// - an unconstrained variable is `Any`, as is one that is only known to have some tuple or
    ///   record projection;
    /// - a numeric variable whose candidate set is not a singleton is `NumericHole`, even where
    ///   the set has a default (highest-priority) solution;
    /// - a union keeps every branch, including any judged uninhabitable;
    /// - a level outside the batch is its registered type, as inlined by `ItemVar`.
    ///
    /// A batch level reached again while its own type is being expanded (in `expanding`) becomes
    /// [`ValueType::Rec`]; reached otherwise, it is expanded in place. Every cycle in the solution
    /// closes at a level's placeholder variable (see [`Self::infer_var_format_level`]), so this
    /// always terminates.
    fn legacy_valuetype_var(
        &self,
        uv: UVar,
        cx: &LegacyCtxt<'_>,
        expanding: &mut HashSet<UVar>,
    ) -> ValueType {
        let v = self.get_canonical_uvar(uv);
        if let Some(levels) = cx.level_of.get(&v) {
            match levels.iter().find(|level| cx.batch.contains(level)) {
                Some(&level) if expanding.contains(&v) => return ValueType::Rec(level),
                Some(_) => {}
                None => return cx.module.get_format_type(levels[0]).clone(),
            }
        }
        if !expanding.insert(v) {
            unreachable!("cycle through {v:?} does not pass through any batch level's variable");
        }
        let ret = match &self.constraints[v.0] {
            Constraints::Indefinite => ValueType::Any,
            Constraints::Variant(vmid) => ValueType::Union(
                self.varmaps
                    .get_varmap(*vmid)
                    .iter()
                    .map(|(lbl, t)| (lbl.clone(), self.legacy_valuetype(t, cx, expanding)))
                    .collect(),
            ),
            Constraints::Invariant(c) => match c {
                Constraint::Equiv(t) => self.legacy_valuetype(t, cx, expanding),
                &Constraint::Elem(BaseSet::Single(b)) => ValueType::Base(b),
                Constraint::Elem(BaseSet::U(us)) => us
                    .as_singleton()
                    .map_or(ValueType::NumericHole, ValueType::Base),
                Constraint::OrdKey => ValueType::NumericHole,
                &Constraint::NumTree(IntSet::Single(prim)) => ValueType::from(prim),
                Constraint::NumTree(IntSet::Z(zs)) => zs
                    .as_singleton()
                    .map_or(ValueType::NumericHole, ValueType::from),
                &Constraint::Proj(ProjShape::SeqOf(elem)) => {
                    ValueType::Seq(Box::new(self.legacy_valuetype_var(elem, cx, expanding)))
                }
                &Constraint::Proj(ProjShape::OptOf(param)) => {
                    ValueType::Option(Box::new(self.legacy_valuetype_var(param, cx, expanding)))
                }
                // Projected from, but with no type of its own, such as the value of a `Format::Fail`
                // (whose `Empty` is dropped by `unify_var_proj_index` and `unify_var_proj_field`)
                Constraint::Proj(ProjShape::TupleWith(..) | ProjShape::RecordWith(..)) => {
                    ValueType::Any
                }
            },
        };
        expanding.remove(&v);
        ret
    }

    /// Checks that every canonical variable with an `Elem` or `NumTree` constraint has a unique solution,
    /// so that [`TypeChecker::expand_var`] cannot fail on them during elaboration.
    pub(super) fn check_unique_solutions(&self) -> TCResult<()> {
        for (ix, constraints) in self.constraints.iter().enumerate() {
            let v = UVar(ix);
            if self.get_canonical_uvar(v) != v {
                continue;
            }
            match constraints {
                Constraints::Invariant(Constraint::Elem(bs)) => {
                    bs.get_unique_solution(v)?;
                }
                // an undecided key, read as `Elem(BaseSet::UAny)` (which has no unique solution)
                Constraints::Invariant(Constraint::OrdKey) => {
                    BaseSet::UAny.get_unique_solution(v)?;
                }
                Constraints::Invariant(Constraint::NumTree(is)) => {
                    is.get_unique_solution(v)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn lookup_level_var(&self, level: usize) -> Option<UVar> {
        self.level_vars.get(&level).copied()
    }

    /// Attempt to fully solve a `UType` until all free meta-variables are replaced with concrete type-assignments
    ///
    /// Returns None if at least one meta-variable cannot be reduced without more information, or if any constraint
    /// is insoluble as-is.
    ///
    /// # Panics
    ///
    /// Will panic if any `UVar` has an unresolved record- or tuple- `ProjShape` constraint.
    pub(crate) fn reify(&self, t: Rc<UType>) -> Option<AugValueType> {
        self.reify_rec(t, &mut HashSet::new())
    }

    /// Low-level helper for [`TypeChecker::reify`] that additionally tracks which canonical
    /// [`UVar`]s are currently being expanded, so that a self-reference reached through a
    /// [`UType::PhantomData`] (the only way a `UType` graph can legitimately be cyclic, per
    /// `Format::Phantom`/`define_format_phantom_rec`) resolves to `None` instead of re-entering
    /// the same expansion without bound.
    fn reify_rec(&self, t: Rc<UType>, visiting: &mut HashSet<UVar>) -> Option<AugValueType> {
        match t.as_ref() {
            UType::Hole => {
                log::error!(
                    "attempted to reify a UType::Hole, which should have been erased by unification with any non-Hole type! This likely indicates a bug in the unification algorithm, or an attempt to reify a type before unification is complete."
                );
                None
            }
            UType::ViewObj => Some(AugValueType::ViewObj),
            &UType::Int(it) => Some(AugValueType::Int(it.to_prim())),
            &UType::Var(uv) => {
                let v = self.get_canonical_uvar(uv);
                if !visiting.insert(v) {
                    // `v` is already being expanded further up this same call-stack, i.e. we've
                    // gone all the way around a self-referential (`Phantom`-guarded) type - there
                    // is no finite `AugValueType` that can represent this, so give up cleanly
                    // rather than recursing forever.
                    return None;
                }
                let ret = match self.substitute_uvar_vtype(v) {
                    Ok(Some(t0)) => match t0 {
                        VType::Base(bs) => match bs.get_unique_solution(uv) {
                            Ok(b) => Some(AugValueType::from(b)),
                            Err(_e) => None,
                        },
                        VType::Int(is) => match is.get_unique_solution(uv) {
                            Ok(i) => Some(AugValueType::Int(i)),
                            Err(_e) => None,
                        },
                        VType::Abstract(ut) => self.reify_rec(ut, visiting),
                        VType::IndefiniteUnion(vmid) => self.reify_union(vmid, visiting),
                        VType::ImplicitRecord(..) | VType::ImplicitTuple(..) => unreachable!(
                            "Unsolved implicit Tuple or Record leftover from un-unified projection: {t0:?}"
                        ),
                    },
                    Err(_) => None,
                    Ok(None) => {
                        // substitute_uvar_utype returns none for assumed-partial union types, so handle that case proactively
                        match &self.constraints[v.0] {
                            Constraints::Variant(vmid) => self.reify_union(*vmid, visiting),
                            _ => None,
                        }
                    }
                };
                visiting.remove(&v);
                ret
            }
            &UType::Base(base_t) => Some(AugValueType::from(base_t)),
            UType::Empty => Some(AugValueType::Empty),
            UType::Tuple(ts) => {
                let mut vts = Vec::with_capacity(ts.len());
                for elt in ts.iter() {
                    vts.push(self.reify_rec(elt.clone(), visiting)?);
                }
                Some(AugValueType::Tuple(vts))
            }
            UType::Record(fs) => {
                let mut vfs = Vec::with_capacity(fs.len());
                for (lab, ft) in fs.iter() {
                    vfs.push((lab.clone(), self.reify_rec(ft.clone(), visiting)?));
                }
                Some(AugValueType::Record(vfs))
            }
            UType::Seq(t0, h) => Some(AugValueType::Seq(
                Box::new(self.reify_rec(t0.clone(), visiting)?),
                *h,
            )),
            UType::Option(t0) => Some(AugValueType::Option(Box::new(
                self.reify_rec(t0.clone(), visiting)?,
            ))),
            UType::PhantomData(t0) => Some(AugValueType::PhantomData(Box::new(
                self.reify_rec(t0.clone(), visiting)?,
            ))),
        }
    }

    fn reify_union(&self, vmid: VMId, visiting: &mut HashSet<UVar>) -> Option<AugValueType> {
        let vm = self.varmaps.get_varmap(vmid);
        let mut branches = BTreeMap::new();
        for (label, ut) in vm.iter() {
            let variant_type = self.reify_rec(ut.clone(), visiting)?;
            // NOTE - only add a variant to the union-type if its inner type is inhabitable, by the same judgement as `expand_union`
            //
            // `is_empty_var` panics (via `expand_var`) on Indefinite or ambiguous meta-variables, where `reify` would
            // return `None`; it is only safe to call here because `reify_rec` has already succeeded on `ut`, and the
            // void-judgement never visits anything that `reify_rec` did not.
            if !self.is_empty_var(WHNFSolution::coerce(ut)) {
                branches.insert(label.clone(), variant_type);
            }
        }
        Some(AugValueType::Union(branches))
    }
}
// !SECTION
