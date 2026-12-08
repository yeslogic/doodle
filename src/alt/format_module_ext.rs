use super::*;

#[derive(Debug, Serialize)]
pub struct FormatModuleExt {
    names: Vec<Label>,
    args: Vec<Vec<(Label, ValueTypeExt)>>,
    views: IxHeap<Vec<Label>>,
    formats: Vec<FormatExt>,
    format_types: Vec<ValueTypeExt>,
}

impl FormatModuleExt {
    pub fn new() -> FormatModuleExt {
        FormatModuleExt {
            names: Vec::new(),
            args: Vec::new(),
            views: IxHeap::new(),
            formats: Vec::new(),
            format_types: Vec::new(),
        }
    }

    pub fn compile(self, compiler: &FormatCompiler) -> FormatModule {
        FormatModule {
            names: self.names,
            args: self
                .args
                .into_iter()
                .map(|args| {
                    args.into_iter()
                        .map(|(name, t)| (name, t.reify(compiler)))
                        .collect()
                })
                .collect(),
            views: self.views,
            formats: self.formats.iter().map(|f| compiler.compile(f)).collect(),
            format_types: self
                .format_types
                .into_iter()
                .map(|t| t.reify(compiler))
                .collect(),
            // `FormatModuleExt` has no recursive batches
            recursive_levels: Default::default(),
        }
    }

    pub fn define_format<Name: IntoLabel, F>(&mut self, name: Name, format: F) -> FormatRef
    where
        FormatExt: From<F>,
    {
        self.define_format_ext(name, FormatExt::from(format))
    }

    pub fn define_format_ext<Name: IntoLabel>(
        &mut self,
        name: Name,
        format_ext: FormatExt,
    ) -> FormatRef {
        self.define_format_args(name, vec![], vec![], format_ext)
    }

    pub fn define_format_args<Name: IntoLabel>(
        &mut self,
        name: Name,
        args: Vec<(Label, ValueTypeExt)>,
        views: Vec<Label>,
        format_ext: FormatExt,
    ) -> FormatRef {
        let mut scope = TypeScope::<'_, ValueTypeExt>::new();
        for (arg_name, arg_type) in &args {
            scope.push(arg_name.clone(), arg_type.clone());
        }
        let format_type = match self.infer_format_ext_type(&scope, &format_ext) {
            Ok(t) => t,
            Err(msg) => panic!("{msg}"),
        };
        let level = self.names.len();
        self.names.push(name.into());
        self.args.push(args);
        self.views.push(views);
        self.formats.push(format_ext);
        self.format_types.push(format_type);
        FormatRef(level)
    }

    pub fn get_args(&self, level: usize) -> &[(Label, ValueTypeExt)] {
        &self.args[level]
    }

    pub fn get_views(&self, level: usize) -> &[Label] {
        &self.views[level]
    }

    pub fn get_format_type(&self, level: usize) -> &ValueTypeExt {
        &self.format_types[level]
    }
}

impl FormatModuleExt {
    pub(crate) fn infer_format_ext_type(
        &self,
        scope: &TypeScope<'_, ValueTypeExt>,
        f: &FormatExt,
    ) -> AResult<ValueTypeExt> {
        match f {
            FormatExt::Ground(ground_format) => match ground_format {
                GroundFormat::ItemVar(level, args, _views) => {
                    let arg_names = self.get_args(*level);
                    if arg_names.len() != args.len() {
                        return Err(anyhow!(
                            "Expected {} arguments, found {}",
                            arg_names.len(),
                            args.len()
                        ));
                    }
                    for ((_name, arg_type), expr) in Iterator::zip(arg_names.iter(), args.iter()) {
                        let t = expr.infer_type_ext(scope)?;
                        let _t = arg_type.unify(&t)?;
                    }
                    Ok(self.get_format_type(*level).clone())
                }
                GroundFormat::Fail(_) => Ok(ValueTypeExt::Empty),

                GroundFormat::SkipRemainder | GroundFormat::EndOfInput | GroundFormat::Align(_) => {
                    Ok(ValueTypeExt::UNIT)
                }

                GroundFormat::Byte(_bs) => Ok(ValueTypeExt::Base(BaseType::U8)),
                GroundFormat::Compute(expr) => Ok(expr.infer_type_ext(scope)?),

                // REVIEW - do we want to hard-code this as U64 or make it a flexibly abstract integer type?
                GroundFormat::Pos => Ok(ValueTypeExt::Base(BaseType::U64)),

                GroundFormat::Apply(name) => match scope.get_type_by_name(name) {
                    ValueKind::Format(t) => Ok(t.clone()),
                    ValueKind::Value(t) => Err(anyhow!("Apply: expected format, found {t:?}")),
                    ValueKind::View => Err(anyhow!("Apply: expected format, found View")),
                },
                GroundFormat::WithView(ident, vf) => {
                    ident.check_type_ext(scope)?;
                    match vf {
                        ViewFormatExt::CaptureBytes(len) => {
                            // confirm that length is of an unsigned or auto type
                            match len.infer_type_ext(scope)? {
                                t if t.is_unsigned_or_auto() => {}
                                other => {
                                    return Err(anyhow!(
                                        "CaptureBytes: expected unsigned or auto len, found {other:?}"
                                    ));
                                }
                            }
                            // TODO - consider if we need to add a valuetype for borrowed u8 slice in APM (?)
                            Ok(ValueTypeExt::Seq(Box::new(ValueTypeExt::Base(
                                BaseType::U8,
                            ))))
                        }
                        ViewFormatExt::ReadArray(len, kind) => {
                            match len.infer_type_ext(scope)? {
                                t if t.is_unsigned_or_auto() => {}
                                other => {
                                    return Err(anyhow!(
                                        "ReadArray: expected unsigned or auto len, found {other:?}"
                                    ));
                                }
                            }
                            let elt = match kind {
                                FixedReadKind::Base(kind) => match BaseNumType::from(*kind) {
                                    BaseNumType::Unsigned(bt) => ValueTypeExt::Base(bt),
                                    BaseNumType::Signed(sit) => ValueTypeExt::Signed(sit),
                                },
                                // NOTE - eligibility (fixed-size, all-primitive-fields) of the
                                // referenced format is not (re-)validated here: `FormatRef`s
                                // embedded in a `FixedReadKind` are only ever produced by a
                                // completed `FormatModuleExt::define_format*` call, and the
                                // authoritative validation happens once, post-`.compile()`, in
                                // `typecheck::infer_var_view_format` over the base `Format`
                                // tree (see `record_fmt::analyze_fixed_shape`).
                                FixedReadKind::FixedFormat(format_ref) => {
                                    self.get_format_type(format_ref.get_level()).clone()
                                }
                            };
                            // TODO - consider if we need to add a valuetype for ReadArray in APM (?)
                            Ok(ValueTypeExt::Seq(Box::new(elt)))
                        }
                        ViewFormatExt::ReifyView => Ok(ValueTypeExt::ViewObj),
                    }
                }
            },
            FormatExt::Epi(epi_format) => match epi_format {
                EpiFormat::Mono(mono_kind, f) => {
                    match mono_kind {
                        MonoKind::Variant(label) => {
                            let t = self.infer_format_ext_type(scope, f)?;
                            Ok(ValueTypeExt::Union(BTreeMap::from([(label.clone(), t)])))
                        }
                        MonoKind::Repeat | MonoKind::Repeat1 => {
                            let t = self.infer_format_ext_type(scope, f)?;
                            Ok(ValueTypeExt::Seq(Box::new(t)))
                        }
                        MonoKind::RepeatCount(count) => match count.infer_type_ext(scope)? {
                            ValueTypeExt::EngineSpecific { .. } => unreachable!(
                                "RepeatCount: unexpected engine-specific type in numeric position"
                            ),
                            t if t.is_unsigned_or_auto() => {
                                let t = self.infer_format_ext_type(scope, f)?;
                                Ok(ValueTypeExt::Seq(Box::new(t)))
                            }
                            other => Err(anyhow!(
                                "RepeatCount first argument type should be unsigned or auto, found {other:?} instead"
                            )),
                        },
                        MonoKind::RepeatBetween(_range) => {
                            let t = self.infer_format_ext_type(scope, f)?;
                            Ok(ValueTypeExt::Seq(Box::new(t)))
                        }
                        MonoKind::LetView(ident) => {
                            let mut child_scope = TypeScope::child(scope);
                            child_scope.push_view(ident.clone());
                            self.infer_format_ext_type(scope, f)
                        }
                        MonoKind::RepeatUntilLast(lambda_elem) => match lambda_elem.as_ref() {
                            Expr::Lambda(head, expr) => {
                                let t = self.infer_format_ext_type(scope, f)?;
                                let mut child_scope = TypeScope::child(scope);
                                child_scope.push(head.clone(), t.clone());
                                let ret_type = expr.infer_type_ext(&child_scope)?;
                                match ret_type {
                                    ValueTypeExt::Base(BaseType::Bool) => {
                                        Ok(ValueTypeExt::Seq(Box::new(t)))
                                    }
                                    ValueTypeExt::EngineSpecific { .. } => unreachable!(
                                        "RepeatUntilLast@0.out: unexpected engine-specific type in boolean position"
                                    ),
                                    other => Err(anyhow!(
                                        "RepeatUntilLast first argument (lambda) return type should be Bool, found {other:?} instead"
                                    )),
                                }
                            }
                            other => Err(anyhow!(
                                "RepeatUntilLast first argument type should be lambda, found {other:?} instead"
                            )),
                        },
                        MonoKind::RepeatUntilSeq(lambda_seq) => match lambda_seq.as_ref() {
                            Expr::Lambda(head, expr) => {
                                let t = self.infer_format_ext_type(scope, f)?;
                                let mut child_scope = TypeScope::child(scope);
                                child_scope
                                    .push(head.clone(), ValueTypeExt::Seq(Box::new(t.clone())));
                                let ret_type = expr.infer_type_ext(&child_scope)?;
                                match ret_type {
                                    ValueTypeExt::Base(BaseType::Bool) => {
                                        Ok(ValueTypeExt::Seq(Box::new(t)))
                                    }
                                    ValueTypeExt::EngineSpecific { .. } => unreachable!(
                                        "RepeatUntilSeq@0.out: unexpected engine-specific type in boolean position"
                                    ),
                                    other => Err(anyhow!(
                                        "RepeatUntilSeq first argument (lambda) return type should be Bool, found {other:?} instead"
                                    )),
                                }
                            }
                            other => Err(anyhow!(
                                "RepeatUntilSeq first argument type should be lambda, found {other:?} instead"
                            )),
                        },
                        MonoKind::AccumUntil(lambda_acc_seq, lambda_acc_val, init, vt) => {
                            match lambda_acc_seq.as_ref() {
                                Expr::Lambda(head, expr) => {
                                    let t = self.infer_format_ext_type(scope, f)?;
                                    // Check that the initial accumulator value's type unifies with the type-claim
                                    let _acc_type =
                                        init.infer_type_ext(scope)?.unify(vt.as_ref())?;
                                    let mut child_scope = TypeScope::child(scope);
                                    let t_seq = ValueTypeExt::Seq(Box::new(t.clone()));
                                    let vt_acc_seq = ValueTypeExt::Tuple(vec![
                                        vt.as_ref().clone(),
                                        t_seq.clone(),
                                    ]);
                                    child_scope.push(head.clone(), vt_acc_seq.clone());
                                    let ret_type = expr.infer_type_ext(&child_scope)?;
                                    match ret_type {
                                        ValueTypeExt::Base(BaseType::Bool) => {
                                            match lambda_acc_val.as_ref() {
                                                Expr::Lambda(head, expr) => {
                                                    let mut child_scope =
                                                        TypeScope::child(&child_scope);
                                                    let vt_acc_elem = ValueTypeExt::Tuple(vec![
                                                        vt.as_ref().clone(),
                                                        t.clone(),
                                                    ]);
                                                    child_scope.push(head.clone(), vt_acc_elem);
                                                    // we just need to check that these types unify, the value is unimportant
                                                    let _ret_type = expr
                                                        .infer_type_ext(&child_scope)?
                                                        .unify(vt.as_ref())?;
                                                    Ok(vt_acc_seq)
                                                }
                                                other => Err(anyhow!(
                                                    "AccumUntil second argument type should be lambda, found {other:?} instead"
                                                )),
                                            }
                                        }
                                        ValueTypeExt::EngineSpecific { .. } => unreachable!(
                                            "AccumUntil@0.out: unexpected engine-specific type in boolean position"
                                        ),
                                        other => Err(anyhow!(
                                            "AccumUntil first argument (lambda) return type should be Bool, found {other:?} instead"
                                        )),
                                    }
                                }
                                other => Err(anyhow!(
                                    "AccumUntil first argument type should be lambda, found {other:?} instead"
                                )),
                            }
                        }
                        MonoKind::ForEach(expr, lbl) => {
                            let expr_t = expr.infer_type_ext(scope)?;
                            let elem_t = match expr_t.simplify().as_ref() {
                                ValueTypeExt::Seq(elem_t) => (**elem_t).clone(),
                                _ => {
                                    return Err(anyhow!("ForEach: expected Seq, found {expr_t:?}"));
                                }
                            };
                            let mut child_scope = TypeScope::child(scope);
                            child_scope.push(lbl.clone(), elem_t);
                            let inner_t = self.infer_format_ext_type(&child_scope, f)?;
                            Ok(ValueTypeExt::Seq(Box::new(inner_t)))
                        }
                        MonoKind::Maybe(x) => match x.infer_type_ext(scope)? {
                            ValueTypeExt::Base(BaseType::Bool) => {
                                let t = self.infer_format_ext_type(scope, f)?;
                                Ok(ValueTypeExt::Option(Box::new(t)))
                            }
                            other => Err(anyhow!(
                                "Maybe-predicate is not a bool-type: {x:?} ~ {other:?}"
                            )),
                        },
                        MonoKind::Peek => self.infer_format_ext_type(scope, f),
                        // (count, value), as in `infer_format_type`
                        MonoKind::SkipTo => Ok(ValueTypeExt::Tuple(vec![
                            ValueTypeExt::NumericHole,
                            self.infer_format_ext_type(scope, f)?,
                        ])),
                        MonoKind::PeekNot => Ok(ValueTypeExt::UNIT),
                        MonoKind::Slice(len) => match len.infer_type_ext(scope)? {
                            t if t.is_unsigned_or_auto() => self.infer_format_ext_type(scope, f),
                            other => Err(anyhow!(
                                "Slice length should be unsigned or auto, found {other:?} instead"
                            )),
                        },
                        MonoKind::Bits => self.infer_format_ext_type(scope, f),
                        MonoKind::WithRelativeOffset(base_addr, offset) => {
                            for (what, expr) in [("base address", base_addr), ("offset", offset)] {
                                let t = expr.infer_type_ext(scope)?;
                                if !t.is_unsigned_or_auto() {
                                    return Err(anyhow!(
                                        "WithRelativeOffset {what} should be unsigned or auto, found {t:?} instead"
                                    ));
                                }
                            }
                            self.infer_format_ext_type(scope, f)
                        }
                        MonoKind::Map(expr) => {
                            let arg_t = self.infer_format_ext_type(scope, f)?;
                            match expr.as_ref() {
                                Expr::Lambda(name, body) => {
                                    let mut child_scope = TypeScope::child(scope);
                                    child_scope.push(name.clone(), arg_t);
                                    body.infer_type_ext(&child_scope)
                                }
                                other => Err(anyhow!("Map: expected lambda, found {other:?}")),
                            }
                        }
                        MonoKind::Where(expr) => {
                            let arg_type = self.infer_format_ext_type(scope, f)?;
                            match expr.as_ref() {
                                Expr::Lambda(name, body) => {
                                    let mut child_scope = TypeScope::child(scope);
                                    child_scope.push(name.clone(), arg_type.clone());
                                    let t = body.infer_type_ext(&child_scope)?;
                                    if t != ValueTypeExt::Base(BaseType::Bool) {
                                        return Err(anyhow!(
                                            "Where: expected bool lambda, found {t:?}"
                                        ));
                                    }
                                    Ok(arg_type)
                                }
                                other => Err(anyhow!("Where: expected lambda, found {other:?}")),
                            }
                        }
                        MonoKind::Let(name, expr) => {
                            let t = expr.infer_type_ext(scope)?;
                            let mut child_scope = TypeScope::child(scope);
                            child_scope.push(name.clone(), t);
                            self.infer_format_ext_type(&child_scope, f)
                        }
                        MonoKind::Dynamic(name, dyn_format) => match dyn_format {
                            DynFormat::Huffman(lengths_expr, _opt_values_expr) => {
                                match lengths_expr.infer_type_ext(scope)? {
                                    ValueTypeExt::Seq(t) => match &*t {
                                        ValueTypeExt::Base(BaseType::U8 | BaseType::U16) => {
                                            let mut child_scope = TypeScope::child(scope);
                                            child_scope.push(
                                                name.clone(),
                                                ValueTypeExt::Base(BaseType::U16),
                                            );
                                            self.infer_format_ext_type(&child_scope, f)
                                        }
                                        other => Err(anyhow!(
                                            "Huffman: expected U8 or U16, found {other:?}"
                                        )),
                                    },
                                    other => Err(anyhow!("Huffman: expected Seq, found {other:?}")),
                                }
                            }
                        },
                        MonoKind::DecodeBytes(bytes) => {
                            let bytes_type = bytes.infer_type_ext(scope)?;
                            match bytes_type {
                                ValueTypeExt::Seq(bt)
                                    if matches!(*bt, ValueTypeExt::Base(BaseType::U8)) =>
                                {
                                    self.infer_format_ext_type(scope, f)
                                }
                                other => Err(anyhow!(
                                    "DecodeBytes first argument type should be Seq(U8), found {other:?} instead"
                                )),
                            }
                        }
                        MonoKind::ParseFromView(v_expr) => {
                            v_expr.check_type_ext(scope)?;
                            self.infer_format_ext_type(scope, f)
                        }
                        MonoKind::Hint(_) => self.infer_format_ext_type(scope, f),
                        #[cfg(feature = "format_enforce")]
                        MonoKind::Enforce => self.infer_format_ext_type(scope, f),
                        MonoKind::Permit(dft) => {
                            let t0 = dft.infer_type_ext(scope)?;
                            let t1 = self.infer_format_ext_type(scope, f)?;
                            Ok(t0.unify(&t1)?)
                        }
                        MonoKind::Phantom => {
                            let _ = self.infer_format_ext_type(scope, f);
                            Ok(ValueTypeExt::UNIT)
                        }
                    }
                }
                EpiFormat::Duo(duo_kind, f0, f1) => match duo_kind {
                    DuoKind::MonadSeq => {
                        let _ = self.infer_format_ext_type(scope, f0)?;
                        self.infer_format_ext_type(scope, f1)
                    }
                    DuoKind::LetFormat(name) => {
                        let t0 = self.infer_format_ext_type(scope, f0)?;
                        let mut new_scope = TypeScope::child(scope);
                        new_scope.push(name.clone(), t0);
                        self.infer_format_ext_type(&new_scope, f1)
                    }
                },
                EpiFormat::Poly(poly_kind, fs) => match poly_kind {
                    PolyKind::Union | PolyKind::UnionNondet => {
                        let mut t = ValueTypeExt::Empty;
                        for f in fs {
                            let t0 = self.infer_format_ext_type(scope, f)?;
                            t = t.unify(&t0)?;
                        }
                        Ok(t)
                    }
                    PolyKind::Tuple => {
                        let mut ts = Vec::new();
                        for f in fs {
                            let t0 = self.infer_format_ext_type(scope, f)?;
                            ts.push(t0);
                        }
                        Ok(ValueTypeExt::Tuple(ts))
                    }
                    PolyKind::Sequence => {
                        let mut elem_t = ValueTypeExt::Any;
                        for f in fs {
                            let t0 = self.infer_format_ext_type(scope, f)?;
                            elem_t = elem_t.unify(&t0)?;
                        }
                        Ok(ValueTypeExt::Seq(Box::new(elem_t)))
                    }
                },
                EpiFormat::Pat(pat_kind, pat_fs) => match pat_kind {
                    PatKind::Match(head) => {
                        if pat_fs.is_empty() {
                            return Err(anyhow!("infer_format_type: empty Match"));
                        }
                        let head_type = Rc::new(head.infer_type_ext(scope)?);
                        let mut t = ValueTypeExt::Any;
                        for (pattern, branch) in pat_fs {
                            let t0 = pattern.infer_format_branch_type_ext(
                                scope,
                                head_type.clone(),
                                self,
                                branch,
                            )?;
                            t = t.unify(&t0)?;
                        }
                        Ok(t)
                    }
                },
                EpiFormat::Opt(opt_kind, opt_f) => match opt_kind {
                    OptKind::LiftedOption => match opt_f {
                        None => Ok(ValueTypeExt::Option(Box::new(ValueTypeExt::Any))),
                        Some(f) => {
                            let t = self.infer_format_ext_type(scope, f)?;
                            Ok(ValueTypeExt::Option(Box::new(t)))
                        }
                    },
                },
            },
            FormatExt::Meta(meta_format) => match meta_format {
                MetaFormat::EngineSpecific {
                    base_model,
                    alt_model,
                } => {
                    let base_t = self.infer_format_ext_type(scope, base_model)?;
                    let alt_t = self.infer_format_ext_type(scope, alt_model)?;
                    Ok(ValueTypeExt::EngineSpecific {
                        base_model: Box::new(base_t),
                        alt_model: Box::new(alt_t),
                    })
                }
            },
        }
    }
}
