use super::*;

pub struct Elaborator<'a> {
    module: &'a FormatModule,
    pub(super) next_index: usize,
    pub(super) t_formats: StableMap<usize, LevelCell<GenType>, BTree>,
    tc: TypeChecker,
    pub(super) codegen: CodeGen,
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
    pub(super) fn elaborate_module(
        &mut self,
        module: &'a FormatModule,
        top_format: &Format,
    ) -> ElabForest {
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
