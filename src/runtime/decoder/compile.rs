use super::*;

pub struct Compiler<'a> {
    module: &'a FormatModule,
    program: Program,
    /// The decoder compiled for each call to a level, keyed on the level and the continuation the
    /// call is compiled against: that continuation, truncated to the minimum required byte-depth, if
    /// the level's decoder can depend on it (see `NextDependence`), and `Next::Empty` otherwise.
    /// Continuations are compared structurally, so a dependent level called with continuations
    /// that differ, but not in anything its decisions consult, gets identical decoders; those are
    /// merged once compilation finishes (see [`merge_identical_decoders`]).
    decoder_map: HashMap<(usize, Rc<Next<'a>>), usize>,
    /// Formats awaiting compilation, with the continuation to compile each against, the index of
    /// its decoder, and the name of its level if that level is recursive (see
    /// [`FormatModule::is_recursive_level`]), in which case its decoder is a `Decoder::Recursive`.
    compile_queue: Vec<(&'a Format, Rc<Next<'a>>, usize, Option<Label>)>,
    next_dependence: NextDependence<'a>,
}

impl<'a> Compiler<'a> {
    pub(super) fn new(module: &'a FormatModule) -> Self {
        let program = Program::new();
        let decoder_map = HashMap::new();
        let compile_queue = Vec::new();
        Compiler {
            module,
            program,
            decoder_map,
            compile_queue,
            next_dependence: NextDependence::default(),
        }
    }

    /// Compiles a top-level entry-point `Format` into a `Program` using the provided `FormatModule`.
    pub fn compile_program(module: &FormatModule, format: &Format) -> AResult<Program> {
        Self::compile_program_with(module, format, NextDependence::default())
    }

    /// Like [`Self::compile_program`], but with every call compiled against its continuation cut
    /// at `MATCH_TREE_MAX_DEPTH` bytes, as before calls were cut to what their level consults
    /// (see `NextDependence::cutting_at_max_depth`).
    #[cfg(test)]
    pub(crate) fn compile_program_cutting_at_max_depth(
        module: &FormatModule,
        format: &Format,
    ) -> AResult<Program> {
        Self::compile_program_with(module, format, NextDependence::cutting_at_max_depth())
    }

    fn compile_program_with<'m>(
        module: &'m FormatModule,
        format: &'m Format,
        next_dependence: NextDependence<'m>,
    ) -> AResult<Program> {
        let mut compiler = Compiler::new(module);
        compiler.next_dependence = next_dependence;
        // type
        let scope = TypeScope::with_rec_types(&module.format_types);
        let t = module.infer_format_type(&scope, format)?;
        // decoder
        compiler.queue_compile(t, format, Rc::new(Next::Empty), None);
        while let Some((f, next, n, recursive)) = compiler.compile_queue.pop() {
            let d = compiler.compile_format(f, next)?;
            compiler.program.decoders[n].0 = match recursive {
                Some(level) => Decoder::Recursive(level, Box::new(d)),
                None => d,
            };
        }
        merge_identical_decoders(&mut compiler.program.decoders);
        Ok(compiler.program)
    }

    fn queue_compile(
        &mut self,
        t: ValueType,
        f: &'a Format,
        next: Rc<Next<'a>>,
        recursive: Option<Label>,
    ) -> usize {
        let n = self.program.decoders.len();
        self.program.decoders.push((Decoder::Fail(None), t));
        self.compile_queue.push((f, next, n, recursive));
        n
    }

    /// Single-entrypoint for compiling a standalone `Format` that does not call into any `FormatRef`s.
    ///
    /// Constructs an empty `FormatModule` to use for registration.
    pub fn compile_one(format: &Format) -> AResult<Decoder> {
        let module = FormatModule::new();
        let mut compiler = Compiler::new(&module);
        compiler.compile_format(format, Rc::new(Next::Empty))
    }

    /// Compiles a [`crate::fixed::SpineElem`] into its interpreter-ready [`SpineDecoder`]
    /// counterpart. `Raw` needs no compilation; `Indirect` compiles the (validated, single-hop)
    /// target of the `FormatRef` into a self-contained `Decoder`, which never emits its own
    /// `Decoder::Call` since `SpineElem::Indirect` only ever refers to a target that performs
    /// exactly one `CommonOp` read (optionally `Variant`-wrapped) with no further indirection.
    fn compile_spine_elem(&mut self, elem: &SpineElem) -> AResult<SpineDecoder> {
        match elem {
            SpineElem::Raw(kind) => Ok(SpineDecoder::Raw(*kind)),
            SpineElem::Indirect(format_ref, _kind) => {
                let target = self.module.get_format(format_ref.get_level());
                let dec = self.compile_format(target, Rc::new(Next::Empty))?;
                Ok(SpineDecoder::Indirect { dec: Rc::new(dec) })
            }
        }
    }

    /// Extracted helper to construct the inner `next` value to be used for
    /// compiling the inner format of `RepeatCount` and similar repeat-style
    /// formats that terminate on a non-MatchTree condition.
    fn __repeat_next(format: &'a Format, next: Rc<Next<'a>>) -> Rc<Next<'a>> {
        // NOTE - stop condition is determined by value at runtime, but structurally the matchtree looks identical to a standard Repeat
        Rc::new(Next::Repeat(MaybeTyped::Untyped(format), next))
    }

    pub(super) fn compile_format(
        &mut self,
        format: &'a Format,
        next: Rc<Next<'a>>,
    ) -> AResult<Decoder> {
        match format {
            Format::ItemVar(level, arg_exprs, arg_views) => {
                let f = self.module.get_format(*level);
                let next = self
                    .next_dependence
                    .call_continuation(self.module, *level, &next);
                let n = if let Some(n) = self.decoder_map.get(&(*level, next.clone())) {
                    *n
                } else {
                    let t = self.module.get_format_type(*level).clone();
                    let recursive = self
                        .module
                        .is_recursive_level(*level)
                        .then(|| Label::from(self.module.get_name(*level).to_string()));
                    let n = self.queue_compile(t, f, next.clone(), recursive);
                    self.decoder_map.insert((*level, next.clone()), n);
                    n
                };
                let arg_names = self.module.get_args(*level);
                let mut args = Vec::with_capacity(arg_names.len());
                for ((name, _type), expr) in Iterator::zip(arg_names.iter(), arg_exprs.iter()) {
                    args.push((name.clone(), expr.clone()));
                }
                let view_names = self.module.get_view_args(*level);
                let mut views = Vec::with_capacity(view_names.len());
                for (name, view) in Iterator::zip(view_names.iter(), arg_views.iter()) {
                    views.push((name.clone(), view.clone()));
                }
                Ok(Decoder::Call(n, args, views))
            }
            Format::RecVar(_) => unreachable!(
                "Format::RecVar is rewritten to ItemVar at batch registration; never appears in a stored Format"
            ),
            Format::Phantom(_inner) => Ok(Decoder::Phantom),
            Format::FailWith(msg) => Ok(Decoder::Fail(msg.clone())),
            Format::DecodeBytes(expr, inner) => {
                let d = self.compile_format(inner, Rc::new(Next::Empty))?;
                Ok(Decoder::DecodeBytes(expr.clone(), Box::new(d)))
            }
            Format::ParseFromView(v_expr, inner) => {
                let d = self.compile_format(inner, Rc::new(Next::Empty))?;
                Ok(Decoder::ParseFromView(v_expr.clone(), Box::new(d)))
            }
            Format::Pos => Ok(Decoder::Pos),
            Format::LetView(ident, a) => {
                let d = self.compile_format(a, next.clone())?;
                Ok(Decoder::LetView(ident.clone(), Box::new(d)))
            }
            Format::EndOfInput => Ok(Decoder::EndOfInput),
            Format::Align(n) => Ok(Decoder::Align(*n)),
            Format::Byte(bs) => Ok(Decoder::Byte(*bs)),
            Format::SkipRemainder => Ok(Decoder::SkipRemainder),
            // tried at each offset in turn, as the `f` branch of `S := UnionNondet[f, ANY_BYTE ~ S]` would be
            Format::SkipTo(f) => {
                let d = self.compile_format(f, next.clone())?;
                Ok(Decoder::SkipTo(Box::new(d)))
            }
            Format::Variant(label, f) => {
                let d = self.compile_format(f, next.clone())?;
                Ok(Decoder::Variant(label.clone(), Box::new(d)))
            }
            Format::Union(branches) => {
                let mut ds = Vec::with_capacity(branches.len());
                for f in branches {
                    ds.push(self.compile_format(f, next.clone())?);
                }
                let tree =
                    MatchTree::build_for(self.module, branches, next, || format!("{format:?}"))?;
                Ok(Decoder::Branch(tree, ds))
            }
            Format::UnionNondet(branches) => {
                let mut ds = Vec::with_capacity(branches.len());
                for f in branches {
                    let d = self.compile_format(f, next.clone())?;
                    ds.push(d);
                }
                Ok(Decoder::Parallel(ds))
            }
            Format::Tuple(elems) => {
                let mut decs = Vec::with_capacity(elems.len());
                let mut fields = elems.iter();
                while let Some(f) = fields.next() {
                    let field_next =
                        Next::sequence(MaybeTyped::Untyped(fields.as_slice()), next.clone());
                    let df = self.compile_format(f, field_next)?;
                    decs.push(df);
                }
                Ok(Decoder::Tuple(decs))
            }
            Format::Sequence(formats) => {
                let mut decs = Vec::with_capacity(formats.len());
                let mut fields = formats.iter();
                while let Some(f) = fields.next() {
                    let field_next =
                        Next::sequence(MaybeTyped::Untyped(fields.as_slice()), next.clone());
                    let df = self.compile_format(f, field_next)?;
                    decs.push(df);
                }
                Ok(Decoder::Sequence(decs))
            }
            Format::Repeat(a) => {
                if a.is_nullable(self.module) {
                    return Err(anyhow!("cannot repeat nullable format: {a:?}"));
                }
                let da = self.compile_format(
                    a,
                    Rc::new(Next::Repeat(MaybeTyped::Untyped(a), next.clone())),
                )?;
                let astar = Format::Repeat(a.clone());
                let fa = Format::Tuple(vec![(**a).clone(), astar]);
                let fb = Format::EMPTY;
                let tree =
                    MatchTree::build_for(self.module, &[fa, fb], next, || format!("{format:?}"))?;
                Ok(Decoder::While(tree, Box::new(da)))
            }
            Format::Repeat1(a) => {
                if a.is_nullable(self.module) {
                    return Err(anyhow!("cannot repeat nullable format: {a:?}"));
                }
                let da = self.compile_format(
                    a,
                    Rc::new(Next::Repeat(MaybeTyped::Untyped(a), next.clone())),
                )?;
                let astar = Format::Repeat(a.clone());
                let fa = Format::EMPTY;
                let fb = Format::Tuple(vec![(**a).clone(), astar]);
                let tree =
                    MatchTree::build_for(self.module, &[fa, fb], next, || format!("{format:?}"))?;
                Ok(Decoder::Until(tree, Box::new(da)))
            }
            Format::RepeatCount(expr, a) => {
                let next = Self::__repeat_next(a, next);
                let da = Box::new(self.compile_format(a, next)?);
                Ok(Decoder::RepeatCount(expr.clone(), da))
            }
            Format::RepeatBetween(range, a) => {
                let (min, max) = (range.min(), range.max());
                let da = self.compile_format(
                    a,
                    Rc::new(Next::RepeatBetween(
                        min.saturating_sub(1),
                        max.saturating_sub(1),
                        MaybeTyped::Untyped(a),
                        next.clone(),
                    )),
                )?;

                let tree = {
                    let mut branches: Vec<Format> = Vec::new();
                    // FIXME: this is inefficient but probably works
                    for count in 0..=max {
                        let f_count =
                            Format::RepeatCount(Box::new(Expr::U32(count as u32)), a.clone());
                        branches.push(f_count);
                    }
                    MatchTree::build_for(self.module, &branches[..], next, || {
                        format!("{format:?}")
                    })?
                };
                Ok(Decoder::RepeatBetween(tree, *range, Box::new(da)))
            }
            Format::RepeatUntilLast(expr, a) => {
                let next = Self::__repeat_next(a, next);
                let da = Box::new(self.compile_format(a, next)?);
                Ok(Decoder::RepeatUntilLast(expr.clone(), da))
            }
            Format::ForEach(expr, lbl, a) => {
                let next = Self::__repeat_next(a, next);
                let da = Box::new(self.compile_format(a, next)?);
                Ok(Decoder::ForEach(expr.clone(), lbl.clone(), da))
            }
            Format::RepeatUntilSeq(expr, a) => {
                let next = Self::__repeat_next(a, next);
                let da = Box::new(self.compile_format(a, next)?);
                Ok(Decoder::RepeatUntilSeq(expr.clone(), da))
            }
            Format::AccumUntil(f_done, f_update, init, vt, a) => {
                let next = Self::__repeat_next(a, next);
                let da = Box::new(self.compile_format(a, next)?);
                Ok(Decoder::AccumUntil(
                    f_done.clone(),
                    f_update.clone(),
                    init.clone(),
                    vt.clone(),
                    da,
                ))
            }
            Format::Maybe(x, a) => {
                let da = Box::new(self.compile_format(a, Rc::new(Next::Empty))?);
                Ok(Decoder::Maybe(x.clone(), da))
            }
            Format::Peek(a) => {
                let da = Box::new(self.compile_format(a, Rc::new(Next::Empty))?);
                Ok(Decoder::Peek(da))
            }
            Format::PeekNot(a) => {
                const MAX_LOOKAHEAD: usize = 1024;
                match a.lookahead_bounds(self.module).max {
                    None => return Err(anyhow!("PeekNot cannot require unbounded lookahead")),
                    Some(n) if n > MAX_LOOKAHEAD => {
                        return Err(anyhow!(
                            "PeekNot cannot require > {MAX_LOOKAHEAD} bytes lookahead"
                        ));
                    }
                    _ => {}
                }
                let da = Box::new(self.compile_format(a, Rc::new(Next::Empty))?);
                Ok(Decoder::PeekNot(da))
            }
            Format::Slice(expr, a) => {
                let da = Box::new(self.compile_format(a, Rc::new(Next::Empty))?);
                Ok(Decoder::Slice(expr.clone(), da))
            }
            Format::Bits(a) => {
                // registration rejects this too, but `compile_one` compiles without registering
                if a.reaches_bits(self.module, &mut std::collections::HashSet::new()) {
                    return Err(anyhow!(
                        "nested `Bits`: the body of a `Bits` can reach another `Bits` on the same stream \
                         (one under `ParseFromView` counts, whatever mode its view was taken in)"
                    ));
                }
                let da = Box::new(self.compile_format(a, Rc::new(Next::Empty))?);
                Ok(Decoder::Bits(da))
            }
            Format::WithRelativeOffset(addr, expr, a) => {
                let da = Box::new(self.compile_format(a, Rc::new(Next::Empty))?);
                Ok(Decoder::WithRelativeOffset(addr.clone(), expr.clone(), da))
            }
            Format::Map(a, expr) => {
                let da = Box::new(self.compile_format(a, next.clone())?);
                Ok(Decoder::Map(da, expr.clone()))
            }
            Format::Where(a, expr) => {
                let da = Box::new(self.compile_format(a, next.clone())?);
                Ok(Decoder::Where(da, expr.clone()))
            }
            #[cfg(feature = "format_enforce")]
            Format::Enforce(a) => {
                let da = Box::new(self.compile_format(a, next.clone())?);
                Ok(Decoder::Enforce(da))
            }
            Format::Permit(a, expr) => {
                let da = Box::new(self.compile_format(a, next.clone())?);
                Ok(Decoder::Permit(da, expr.clone()))
            }
            Format::Compute(expr) => Ok(Decoder::Compute(expr.clone())),
            Format::Let(name, expr, a) => {
                let da = Box::new(self.compile_format(a, next.clone())?);
                Ok(Decoder::Let(name.clone(), expr.clone(), da))
            }
            Format::Match(head, branches) => {
                let branches = branches
                    .iter()
                    .map(|(pattern, f)| {
                        Ok((pattern.clone(), self.compile_format(f, next.clone())?))
                    })
                    .collect::<AResult<_>>()?;
                Ok(Decoder::Match(head.clone(), branches))
            }
            Format::Dynamic(name, dynformat, a) => {
                let da = Box::new(self.compile_format(a, next.clone())?);
                Ok(Decoder::Dynamic(name.clone(), dynformat.clone(), da))
            }
            Format::Apply(name) => Ok(Decoder::Apply(name.clone())),
            Format::LetFormat(first, name, second) => {
                // When `second` is a non-productive format (e.g. `Format::Compute`), we compile against `next` directly and avoid cache-misses in `decoder_map` for self-referential `first` formats
                let a_next = Next::cat(MaybeTyped::Untyped(second), next.clone());
                let da = Box::new(self.compile_format(first, a_next)?);
                let db = Box::new(self.compile_format(second, next.clone())?);
                Ok(Decoder::LetFormat(da, name.clone(), db))
            }
            Format::MonadSeq(first, second) => {
                // When `second` is a non-productive format (e.g. `Format::Compute`), we compile against `next` directly and avoid cache-misses in `decoder_map` for self-referential `first` formats
                let a_next = Next::cat(MaybeTyped::Untyped(second), next.clone());
                let da = Box::new(self.compile_format(first, a_next)?);
                let db = Box::new(self.compile_format(second, next.clone())?);
                Ok(Decoder::MonadSeq(da, db))
            }
            Format::Hint(_hint, a) => {
                // REVIEW - do we want to preserve any facet of the hinting within the Decoder?
                self.compile_format(a, next)
            }
            Format::LiftedOption(None) => Ok(Decoder::LiftedOption(None)),
            Format::LiftedOption(Some(a)) => Ok(Decoder::LiftedOption(Some(Box::new(
                self.compile_format(a, next)?,
            )))),
            Format::WithView(v_expr, vf) => match vf {
                ViewFormat::CaptureBytes(len) => {
                    // REVIEW - do we want to fuse WithView and ViewFormat, or keep them separate?
                    Ok(Decoder::CaptureBytes(v_expr.clone(), len.clone()))
                }
                ViewFormat::ReadArray(len, FixedReadKind::Base(k)) => Ok(Decoder::ReadArray(
                    v_expr.clone(),
                    len.clone(),
                    ReadArrayKind::Base(*k),
                )),
                ViewFormat::ReadArray(len, FixedReadKind::FixedFormat(format_ref)) => {
                    let level = format_ref.get_level();
                    // Re-derives the same `FixedShape` already validated by
                    // `typecheck::infer_var_view_format` -- cheap and pure over `&Format`, so
                    // recomputing here (rather than threading it through the AST) keeps this
                    // as the single source of truth for the field layout.
                    let shape = analyze_fixed_shape(self.module, *format_ref).unwrap_or_else(|e| {
                        panic!(
                            "format `{}` is not eligible for FixedFormat ReadArray: {e}",
                            self.module.get_name(level),
                        )
                    });
                    let read_array_kind = match shape {
                        crate::fixed::FixedShape::Single { format, stride } => {
                            let elem = self.compile_spine_elem(&format)?;
                            ReadArrayKind::Single { elem, stride }
                        }
                        crate::fixed::FixedShape::Record { fields, stride } => {
                            let mut accum = Vec::with_capacity(fields.len());
                            for (name, field) in fields.iter() {
                                let dec = self.compile_spine_elem(field)?;
                                accum.push((name.clone(), dec));
                            }
                            ReadArrayKind::FixedFormat {
                                fields: accum,
                                stride,
                            }
                        }
                    };
                    Ok(Decoder::ReadArray(
                        v_expr.clone(),
                        len.clone(),
                        read_array_kind,
                    ))
                }
                ViewFormat::ReifyView => Ok(Decoder::ReifyView(v_expr.clone())),
            },
        }
    }
}
