use super::*;
use crate::codegen::*;

#[derive(Clone, Copy)]
pub(crate) struct ProdCtxt<'a> {
    pub(super) input_varname: &'a Label,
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
pub(crate) enum CaseLogic<ExprT = Expr> {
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
pub(crate) enum SimpleLogic<ExprT, ViewExprT = TypedViewExpr<GenType>> {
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
pub(crate) enum ViewLogic<ExprT> {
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
pub(crate) enum EngineLogic<ExprT> {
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
pub(crate) enum RepeatLogic<ExprT> {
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
pub(crate) enum SequentialLogic<ExprT> {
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
pub(crate) enum OtherLogic<ExprT> {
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
pub(crate) enum ParallelLogic<ExprT> {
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
pub(crate) enum DerivedLogic<ExprT> {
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
pub(crate) enum DynamicLogic<ExprT> {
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

/// Template-name production function for the default, pre-replacement-pass string to use for a Decoder-Function based on a unique IxLabel.
pub(crate) fn decoder_fname(ixlabel: IxLabel) -> Label {
    Label::from(format!("Decoder{}", ixlabel.to_usize()))
}

#[derive(Clone, Debug)]
pub struct DecoderFn<ExprT> {
    /// If the return-type for the decoder happens to be a locally-defiend ad-hoc type, stores the raw identifier for said ad-hoc type.
    pub(crate) adhoc_name: Option<Label>,
    /// Unique index-based identifier fragment as the canonical identifier before ad-hoc name cribbing or rebinding passes.
    pub(crate) ixlabel: IxLabel,
    /// Semi-abstract parse-logic translated from the corresponding `TypedDecoder`.
    pub(crate) logic: CaseLogic<ExprT>,
    /// Possibly-none list of arguments, beyond the parse-object (`&mut Parser<'_>`), that the decoder depends on (for value-dependent or view-dependent formats).
    pub(crate) extra_args: Option<Vec<(Label, GenType)>>,
    /// RustType of the return-object (what `PResult` ends up being parametrized with).
    pub(crate) ret_type: RustType,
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

mod __impls {
    use super::*;

    impl<'a> Default for ProdCtxt<'a> {
        fn default() -> Self {
            Self {
                input_varname: &Cow::Borrowed(""),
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
