use super::*;
use crate::codegen::*;

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub(super) enum ByteCriterion {
    Any,
    MustBe(u8),         // singleton
    OtherThan(u8),      // negated singleton
    WithinSet(ByteSet), // use embed_byteset to bridge to RustExpr
}

impl ByteCriterion {
    /// Returns `true` if the ByteCriterion is satisfied by every possible byte from 0 to 255.
    pub fn is_always_true(&self) -> bool {
        matches!(self, ByteCriterion::Any)
    }

    /// Returns a RustExpr that evaluates to `true` if the argument (`arg`) satisfies the criterion
    /// represented by `self`.
    pub(super) fn as_predicate(&self, arg: RustExpr) -> RustExpr {
        match self {
            ByteCriterion::Any => RustExpr::TRUE,
            ByteCriterion::MustBe(byte) => {
                RustExpr::Operation(RustOp::op_eq(arg, RustExpr::num_lit(*byte)))
            }
            ByteCriterion::OtherThan(byte) => {
                RustExpr::Operation(RustOp::op_neq(arg, RustExpr::num_lit(*byte)))
            }
            ByteCriterion::WithinSet(bs) => embed_byteset(bs).call_method_with("contains", [arg]),
        }
    }
}

fn embed_byteset(bs: &ByteSet) -> RustExpr {
    if bs.is_full() {
        RustExpr::scoped(["ByteSet"], "full").call()
    } else if bs.len() == 1 {
        let Some(elt) = bs.min_elem() else {
            unreachable!("len == 1 but no min_elem")
        };
        RustExpr::scoped(["ByteSet"], "singleton").call_with([RustExpr::num_lit(elt)])
    } else {
        let [q0, q1, q2, q3] = bs.to_bits();
        RustExpr::scoped(["ByteSet"], "from_bits").call_with([RustExpr::ArrayLit(vec![
            RustExpr::u64lit(q0),
            RustExpr::u64lit(q1),
            RustExpr::u64lit(q2),
            RustExpr::u64lit(q3),
        ])])
    }
}

/// this production should be a RustExpr whose compiled type is usize, and whose
/// runtime value is the index of the successful match relative to the input
pub(super) fn invoke_matchtree(tree: &MatchTree, ctxt: ProdCtxt<'_>) -> RustExpr {
    embed_matchtree(tree, ctxt).into()
}

// follows the same rules as CaseLogic::to_ast as far as the expression type of the generated code
fn embed_matchtree(tree: &MatchTree, ctxt: ProdCtxt<'_>) -> GenBlock {
    fn expand_matchtree(tree: &MatchTree, ctxt: ProdCtxt<'_>) -> GenBlock {
        match &tree.branches[..] {
            [] => {
                if let Some(ix) = tree.accept {
                    GenBlock::simple_expr(RustExpr::num_lit(ix))
                } else {
                    let err_val = RustExpr::scoped(["ParseError"], "ExcludedBranch")
                        .call_with([RustExpr::u64lit(get_trace(&(tree, "empty-non-accepting")))]);
                    GenBlock::explicit_return(RustExpr::err(err_val))
                }
            }
            [(bs, branch)] => {
                let bc = ByteCriterion::from(bs);

                let call = ctxt.parser().call_method("read_byte").wrap_try();

                if bc.is_always_true() {
                    // this always accepts, but needs to read a byte
                    let ignore_byte = GenStmt::Embed(RustStmt::Expr(call));
                    let branch_block = expand_matchtree(branch, ctxt);
                    // REVIEW - need append-stable indexing, or dedicated method for prepend/append
                    let all_stmts =
                        Iterator::chain(std::iter::once(ignore_byte), branch_block.stmts).collect();
                    GenBlock {
                        stmts: all_stmts,
                        ..branch_block
                    }
                } else {
                    let bind = RustStmt::assign("b", call);
                    let guard = Box::new(bc.as_predicate(RustExpr::local("b")));
                    let b_true: Vec<RustStmt> = expand_matchtree(branch, ctxt).flatten();
                    let b_false = {
                        if let Some(ix) = tree.accept {
                            vec![RustStmt::Return(
                                ReturnKind::Implicit,
                                RustExpr::num_lit(ix),
                            )]
                        } else {
                            let err_val = RustExpr::scoped(["ParseError"], "ExcludedBranch")
                                .call_with([RustExpr::u64lit(get_trace(&(
                                    tree,
                                    "failed-descent-condition",
                                )))]);
                            vec![RustStmt::Return(
                                ReturnKind::Keyword,
                                RustExpr::err(err_val),
                            )]
                        }
                    };
                    GenBlock::lift_block(
                        [bind],
                        RustExpr::Control(Box::new(RustControl::If(guard, b_true, Some(b_false)))),
                    )
                }
            }
            _ => {
                let call = Box::new(ctxt.parser().call_method("read_byte").wrap_try());
                let mut cases = Vec::new();

                for (bs, branch) in tree.branches.iter() {
                    let crit = ByteCriterion::from(bs);
                    match crit {
                        ByteCriterion::Any => {
                            unreachable!("unconditional descent with more than one branch");
                        }
                        ByteCriterion::MustBe(b) => {
                            let lhs = MatchCaseLHS::Pattern(RustPattern::PrimLiteral(
                                RustPrimLit::Numeric(RustNumLit::U8(b)),
                            ));
                            let rhs = expand_matchtree(branch, ctxt).flatten();
                            cases.push((lhs, rhs));
                        }
                        ByteCriterion::OtherThan(_) | ByteCriterion::WithinSet(_) => {
                            let guard = crit.as_predicate(RustExpr::local("byte"));
                            let lhs = MatchCaseLHS::WithGuard(
                                RustPattern::CatchAll(Some(Label::from("byte"))),
                                guard,
                            );
                            let rhs = expand_matchtree(branch, ctxt).flatten();
                            cases.push((lhs, rhs));
                        }
                    }
                }

                let value = Box::new(RustExpr::err(
                    RustExpr::scoped(["ParseError"], "ExcludedBranch")
                        .call_with([RustExpr::u64lit(get_trace(&(tree, "catchall-nomatch")))]),
                ));
                let match_block = RustControl::Match(
                    call,
                    RustMatchBody::Refutable(cases, RustCatchAll::ReturnErrorValue { value }),
                );
                GenBlock::simple_expr(RustExpr::Control(Box::new(match_block)))
            }
        }
    }

    let open_peek = GenStmt::Embed(RustStmt::Expr(
        ctxt.parser().call_method("open_peek_context"),
    ));

    // this is a stub for alternate parsing models to replace the `Parser` argument in the context of the expansion
    let ll_context = ProdCtxt { ..ctxt };

    let mut tree_block = expand_matchtree(tree, ll_context);
    let close_peek = GenStmt::Embed(RustStmt::Expr(
        ctxt.parser().call_method("close_peek_context").wrap_try(),
    ));

    // REVIEW - we could definitely clean up the structural grouping of the pieces below
    let mut stmts =
        Vec::with_capacity(tree_block.stmts.len() + if tree_block.ret.is_some() { 1 } else { 2 });

    stmts.push(open_peek);
    stmts.append(&mut tree_block.stmts);
    let ret = match tree_block.ret {
        None => {
            stmts.push(close_peek);
            None
        }
        Some(expr) => Some(GenExpr::BlockScope(Box::new(GenBlock {
            stmts: vec![
                GenStmt::assign("ret", GenBlock::single_expr(expr)),
                close_peek,
            ],
            ret: Some(GenExpr::Embed(RustExpr::local("ret"))),
        }))),
    };
    GenBlock { stmts, ret }
}

pub(crate) fn embed_view_expr(view: &TypedViewExpr<GenType>) -> RustExpr {
    match view {
        TypedViewExpr::Var(name) => RustExpr::local(name.clone()),
        TypedViewExpr::Offset(base, offset) => {
            let offset = embed_expr_nat(offset);
            model::view_offset(embed_view_expr(base), offset.cast_as_usize())
        }
    }
}

pub(crate) fn embed_pattern(pat: &GTPattern) -> RustPattern {
    match pat {
        TypedPattern::Tuple(_, elts) => match elts.as_slice() {
            [TypedPattern::Wildcard(..)] => RustPattern::Fill,
            _ => RustPattern::TupleLiteral(elts.iter().map(embed_pattern).collect()),
        },
        TypedPattern::Variant(gt, vname, inner) => match gt {
            GenType::Def((_, tname), _def) => {
                let constr = Constructor::Compound(tname.clone(), vname.clone());
                let inner_pat = match inner.as_ref() {
                    TypedPattern::Wildcard(..) => RustPattern::Fill,
                    _ => {
                        let inner_t = inner.get_type();
                        let tmp = embed_pattern(inner);
                        // TODO[epic=multiphase] - replace with Phase2 copy_hint
                        if inner_t.is_copy() {
                            tmp
                        } else {
                            tmp.ref_hack()
                        }
                    }
                };
                RustPattern::Variant(constr, Box::new(inner_pat))
            }
            other => {
                unreachable!("cannot inline TypedPattern::Variant with abstract GenType: {other:?}")
            }
        },
        TypedPattern::Option(gt, inner) => match gt {
            GenType::Inline(RustType::Atom(AtomType::Comp(CompType::Option(t)))) => {
                match inner.as_ref() {
                    Some(inner_pat) => {
                        RustPattern::Option(Some(Box::new({
                            let tmp = embed_pattern(inner_pat);
                            // NOTE - when T is Copy, we want `Option<T>` to be destructed to allow direct arithmetic
                            if t.is_copy() {
                                tmp
                            } else {
                                // FIXME - this is a hack to get `Some(ref x)` when matching on Option over non-Copy types
                                tmp.ref_hack()
                            }
                        })))
                    }
                    None => RustPattern::Option(None),
                }
            }
            _ => unreachable!("cannot inline TypedPattern::Option with non-Option GenType: {gt:?}"),
        },
        TypedPattern::Seq(_t, elts) => {
            RustPattern::ArrayLiteral(elts.iter().map(embed_pattern).collect())
        }
        TypedPattern::Wildcard(_) => RustPattern::CatchAll(None),
        TypedPattern::Binding(_, name) => RustPattern::CatchAll(Some(name.clone())),
        TypedPattern::Bool(b) => RustPattern::PrimLiteral(RustPrimLit::Boolean(*b)),
        TypedPattern::U8(n) => RustPattern::PrimLiteral(RustPrimLit::Numeric(RustNumLit::U8(*n))),
        TypedPattern::U16(n) => RustPattern::PrimLiteral(RustPrimLit::Numeric(RustNumLit::U16(*n))),
        TypedPattern::U32(n) => RustPattern::PrimLiteral(RustPrimLit::Numeric(RustNumLit::U32(*n))),
        TypedPattern::U64(n) => RustPattern::PrimLiteral(RustPrimLit::Numeric(RustNumLit::U64(*n))),
        TypedPattern::ZConst(_, z) => {
            RustPattern::PrimLiteral(RustPrimLit::Numeric(RustNumLit::SomeInt(z.clone())))
        }
        TypedPattern::ZRange(_, range) => RustPattern::PrimRange(
            RustPrimLit::Numeric(RustNumLit::SomeInt(range.min.clone())),
            Some(RustPrimLit::Numeric(RustNumLit::SomeInt(range.max.clone()))),
        ),
        TypedPattern::Int(gt, bounds) => match bounds.as_exact() {
            Some(n) => RustPattern::PrimLiteral(RustPrimLit::Numeric(RustNumLit::Usize(n))),
            None => match gt {
                GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::U8))) => {
                    let Ok((min, opt_max)): Result<(u8, Option<u8>), _> = (*bounds).try_into()
                    else {
                        panic!(
                            "ascribed type PrimType::U8 does not match with inherent value-range of bounds: {bounds:?}"
                        )
                    };
                    RustPattern::PrimRange(
                        RustPrimLit::Numeric(RustNumLit::U8(min)),
                        opt_max.map(|n| RustPrimLit::Numeric(RustNumLit::U8(n))),
                    )
                }
                GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::U16))) => {
                    let Ok((min, opt_max)): Result<(u16, Option<u16>), _> = (*bounds).try_into()
                    else {
                        panic!(
                            "ascribed type PrimType::U16 does not match with inherent value-range of bounds: {bounds:?}"
                        )
                    };
                    RustPattern::PrimRange(
                        RustPrimLit::Numeric(RustNumLit::U16(min)),
                        opt_max.map(|n| RustPrimLit::Numeric(RustNumLit::U16(n))),
                    )
                }
                GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::U32))) => {
                    let Ok((min, opt_max)): Result<(u32, Option<u32>), _> = (*bounds).try_into()
                    else {
                        panic!(
                            "ascribed type PrimType::U32 does not match with inherent value-range of bounds: {bounds:?}"
                        )
                    };
                    RustPattern::PrimRange(
                        RustPrimLit::Numeric(RustNumLit::U32(min)),
                        opt_max.map(|n| RustPrimLit::Numeric(RustNumLit::U32(n))),
                    )
                }
                GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::U64))) => {
                    let Ok((min, opt_max)): Result<(u64, Option<u64>), _> = (*bounds).try_into()
                    else {
                        panic!(
                            "ascribed type PrimType::U64 does not match with inherent value-range of bounds: {bounds:?}"
                        )
                    };
                    RustPattern::PrimRange(
                        RustPrimLit::Numeric(RustNumLit::U64(min)),
                        opt_max.map(|n| RustPrimLit::Numeric(RustNumLit::U64(n))),
                    )
                }
                _ => unreachable!("incoherent type for integer bounds: {bounds:?}"),
            },
        },
        TypedPattern::Char(c) => RustPattern::PrimLiteral(RustPrimLit::Char(*c)),
    }
}

/// Helper type that dictates the ownership model when transcribing a `GTExpr` into a `RustExpr`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum ExprInfo {
    #[default]
    /// Uses implicit copy-or-move semantics on referenced local variables
    Natural,
    /// Applies type-aware owned-value coercion to referenced local variables
    EmbedOwned,
}

pub(super) fn embed_expr(expr: &GTExpr, info: ExprInfo) -> RustExpr {
    match expr {
        TypedExpr::Numeric(_gt, num) => embed_numeric_expr(num),
        TypedExpr::Record(gt, fields) => {
            // `field_types` is `None` only for the `Inline(LocalDef)` case, which (unlike `Def`)
            // carries no inline struct definition to consult - no known case has ever needed a
            // `RecBox` field there, so it's left as a plain pass-through rather than speculatively
            // threading a `defined_types` table into this free function to cover it.
            let (tname, field_types) = match gt {
                GenType::Def((_, tname), decl) => {
                    let field_types = match &decl.def {
                        RustTypeDef::Struct(RustStruct::Record(fts)) => Some(fts.as_slice()),
                        other => unreachable!(
                            "TypedExpr::Record's Def-type is not a Record struct: {other:?}"
                        ),
                    };
                    (tname, field_types)
                }
                GenType::Inline(RustType::Atom(AtomType::TypeRef(LocalType::LocalDef(
                    _ix,
                    tname,
                    _,
                )))) => (tname, None),
                other => unreachable!(
                    "TypedExpr::Record has unexpected type (looking for Def or Inline LocalDef): {other:?}"
                ),
            };
            RustExpr::Struct(
                Constructor::Simple(tname.clone()),
                StructExpr::Record(
                    fields
                        .iter()
                        .map(|(name, val)| {
                            // Mirrors `box_wrap_if_needed` (used for `Variant`/`Tuple`
                            // construction) for a record field: if this field's own declared type
                            // was promoted to `RecBox` (a self/mutually-recursive reference closing
                            // a cycle through this record - see `CodeGen::lift_uvar`), the
                            // constructed value must be `Box::new(..)`-wrapped to match, which also
                            // rules out the field-init shorthand (`{ name }`) below. A field of
                            // type `Option<RecBox<..>>` gets `.map(Box::new)` instead: the value
                            // it is built from (e.g. a `LiftedOption` local) has the unboxed type
                            // `Option<T>`, as `RecBox` is only inserted on the declared field type.
                            let field_ty = field_types.and_then(|fts| {
                                fts.iter().find(|(lbl, _)| lbl == name).map(|(_, ty)| ty)
                            });
                            let embedded = embed_expr_nat(val);
                            let embedded = match field_ty {
                                Some(RustType::Atom(AtomType::Comp(CompType::RecBox(_)))) => {
                                    embedded.wrap_box()
                                }
                                Some(RustType::Atom(AtomType::Comp(CompType::Option(inner))))
                                    if matches!(
                                        inner.as_ref(),
                                        RustType::Atom(AtomType::Comp(CompType::RecBox(_)))
                                    ) =>
                                {
                                    embedded.map_box()
                                }
                                _ => embedded,
                            };
                            let value = match embedded {
                                RustExpr::Entity(RustEntity::Local(ref v)) if v == name => None,
                                other => Some(other),
                            };
                            (name.clone(), value)
                        })
                        .collect(),
                ),
            )
        }
        TypedExpr::Variant(gt, vname, inner) => {
            match gt {
                GenType::Def((_ix, tname), def) => {
                    match &def.def {
                        RustTypeDef::Enum(vars) => {
                            // NOTE - `this` is the definition-level layout of the variant whose name matches `vname` in the enum-declaration found in `gt`
                            let Some(this) = vars.iter().find(|var| var.get_label() == vname)
                            else {
                                unreachable!("Variant not found: {:?}::{:?}", tname, vname)
                            };
                            let constr = Constructor::Compound(tname.clone(), vname.clone());
                            match this {
                                RustVariant::Unit(_vname) => {
                                    // NOTE - the variant we are ultimately constructing (`this`) is found to be a Unit variant, so `inner` does not produce a final value (or implicitly produces `()`).
                                    // REVIEW - determine whether there are any cases where `();` statements end up persisting in the output
                                    RustExpr::BlockScope(
                                        // REVIEW - EmbedCloned would be necessary in the rare case that the block `{ .. } : ()` contains variable references that might be subject to use-after-move issues
                                        vec![RustStmt::Expr(embed_expr_nat(inner))],
                                        Box::new(RustExpr::Struct(constr, StructExpr::Empty)),
                                    )
                                }
                                RustVariant::Tuple(_vname, _elts) => {
                                    // REVIEW - we have no strategy to avoid embedding a value of an N-tuple type as the member of a 1-tuple variant, but this is mostly a cosmetic concern and not a critical flaw
                                    RustExpr::Struct(
                                        constr,
                                        StructExpr::Tuple(vec![embed_expr_nat(inner)]),
                                    )
                                }
                            }
                        }
                        RustTypeDef::Struct(_) => {
                            unreachable!("Variant has non-enum type information")
                        }
                    }
                }
                other => unreachable!(
                    "Cannot embed variant expression with inlined (abstract) GenType: {other:?}"
                ),
            }
        }
        TypedExpr::Destructure(_t, bound_value, pattern, inner) => {
            // NOTE - registration (`Pattern::is_irrefutable_for`) has already rejected any
            // refutable `Destructure`, so only the precision of this layer's judgement varies.
            match destructure_refutability(pattern) {
                // `Indeterminate` arises where this layer cannot confirm irrefutability (e.g. a
                // variant of an inline `LocalDef` type, whose definition is not available here);
                // the registration-time guarantee is trusted, and rustc rejects a plain `let`
                // should the emitted type nonetheless admit other values. Under the
                // `embed_destructure_always_fallback` feature, such a `let` instead carries an
                // `else { unreachable!() }` fallback.
                //
                // NOTE - `embed_pattern` cannot yet lower a variant pattern of inline `LocalDef`
                // type (it requires `GenType::Def` to determine the variant's shape), so the
                // `Indeterminate` case is presently unreachable in practice.
                ck @ (Refutability::Irrefutable | Refutability::Indeterminate) => {
                    // REVIEW - confirm ExprInfo pragmatics of these choices
                    let value = embed_expr(bound_value, info);
                    let pattern = embed_pattern(pattern);
                    let inner = embed_expr(inner, info);

                    let fallback = cfg_select! {
                        feature = "embed_destructure_always_fallback" => {
                            (ck == Refutability::Indeterminate).then(|| {
                                Box::new(RustStmt::Expr(
                                    RustExpr::macro_fn("unreachable").call_with([]),
                                ))
                            })
                        }
                        _ => {{
                            let _ = ck;
                            None
                        }}
                    };
                    inner.prepend_stmt(RustStmt::LetPattern(pattern, value, fallback))
                }
                Refutability::Refutable => panic!(
                    "Destructure pattern judged refutable by codegen but admitted at registration (by `Pattern::is_irrefutable_for`): {pattern:?}"
                ),
            }
        }
        TypedExpr::Match(t, scrutinee, cases) => {
            embed_match_expr(expr, t, scrutinee.as_ref(), cases, info)
        }
        TypedExpr::Tuple(_t, tup) => {
            RustExpr::Tuple(tup.iter().map(|x| embed_expr(x, info)).collect())
        }
        TypedExpr::TupleProj(_, expr_tup, ix) => embed_expr(expr_tup, info).at_pos(*ix),
        TypedExpr::SeqIx(_, expr_seq, ix) => {
            // REVIEW - there is needless cruft generated in the case of `Expr::SeqIx(Expr::EnumFromTo(..))`, but there is a low likelihood of this construction ending up in any practical format
            let ix_expr = RustExpr::Operation(RustOp::AsCast(
                Box::new(embed_expr_nat(ix)),
                PrimType::Usize.into(),
            ));
            embed_expr(expr_seq, info).index(ix_expr)
        }
        TypedExpr::RecordProj(_, expr_rec, fld) => embed_expr(expr_rec, info).field(fld.clone()),
        TypedExpr::Seq(_, elts) => {
            RustExpr::ArrayLit(elts.iter().map(|x| embed_expr(x, info)).collect())
                .call_method("to_vec")
        }
        TypedExpr::Arith(_gt, arith, lhs, rhs) => {
            // NOTE - because arith only deals with Copy types, we oughtn't need any embedded clones
            let mut alt = None;
            let x = embed_expr_nat(lhs);
            let y = embed_expr_nat(rhs);
            let op = match arith {
                Arith::BitAnd => InfixOperator::BitAnd,
                Arith::BitOr => InfixOperator::BitOr,
                Arith::BoolAnd => InfixOperator::BoolAnd,
                Arith::BoolOr => InfixOperator::BoolOr,
                Arith::Add => InfixOperator::Add,
                Arith::Sub => {
                    alt.replace(RustExpr::macro_fn("try_sub").call_with([
                        x.clone(),
                        y.clone(),
                        RustExpr::u64lit(get_trace(&())),
                    ]));
                    InfixOperator::Sub
                }
                Arith::Mul => InfixOperator::Mul,
                Arith::Div => {
                    // TODO - implement try_div! to avoid panic on divide-by-zero
                    InfixOperator::Div
                }
                Arith::Rem => {
                    // TODO - implement try_rem! to avoid panic on remainder-by-zero
                    InfixOperator::Rem
                }
                Arith::Shl => InfixOperator::Shl,
                Arith::Shr => InfixOperator::Shr,
            };
            match alt {
                Some(alt) => alt,
                None => RustExpr::infix(x, op, y),
            }
        }
        TypedExpr::EnumFromTo(_, from, to) => {
            let start = embed_expr_nat(from);
            let stop = embed_expr_nat(to);
            RustExpr::RangeExclusive(Box::new(start), Box::new(stop))
        }
        TypedExpr::IntRel(_, rel, lhs, rhs) => {
            // NOTE - because IntRel only deals with Copy types, we oughtn't need any embedded clones
            let x = embed_expr_nat(lhs);
            let y = embed_expr_nat(rhs);
            let op = match rel {
                IntRel::Eq => InfixOperator::Eq,
                IntRel::Ne => InfixOperator::Neq,
                IntRel::Lt => InfixOperator::Lt,
                IntRel::Gt => InfixOperator::Gt,
                IntRel::Lte => InfixOperator::Lte,
                IntRel::Gte => InfixOperator::Gte,
            };
            RustExpr::infix(x, op, y)
        }
        TypedExpr::Unary(_, op, inner) => {
            // NOTE - because Unary only deals with Copy types, we oughtn't need any embedded clones
            let x = embed_expr_nat(inner);
            match op {
                UnaryOp::BoolNot => {
                    let op = PrefixOperator::BoolNot;
                    RustExpr::Operation(RustOp::PrefixOp(op, Box::new(x)))
                }
                UnaryOp::IntPred => {
                    RustExpr::FunctionCall(Box::new(RustExpr::local("pred")), vec![x])
                }
                UnaryOp::IntSucc => {
                    RustExpr::FunctionCall(Box::new(RustExpr::local("succ")), vec![x])
                }
            }
        }
        TypedExpr::AsU8(x) => embed_as_cast(x, PrimType::U8),
        TypedExpr::AsU16(x) => embed_as_cast(x, PrimType::U16),
        TypedExpr::AsU32(x) => embed_as_cast(x, PrimType::U32),
        TypedExpr::AsU64(x) => embed_as_cast(x, PrimType::U64),
        TypedExpr::U16Be(be_bytes) => {
            RustExpr::local("u16be").call_with([embed_expr_nat(be_bytes)])
        }
        TypedExpr::U16Le(le_bytes) => {
            RustExpr::local("u16le").call_with([embed_expr_nat(le_bytes)])
        }
        TypedExpr::U32Be(be_bytes) => {
            RustExpr::local("u32be").call_with([embed_expr_nat(be_bytes)])
        }
        TypedExpr::U32Le(le_bytes) => {
            RustExpr::local("u32le").call_with([embed_expr_nat(le_bytes)])
        }
        TypedExpr::U64Be(be_bytes) => {
            RustExpr::local("u64be").call_with([embed_expr_nat(be_bytes)])
        }
        TypedExpr::U64Le(le_bytes) => {
            RustExpr::local("u64le").call_with([embed_expr_nat(le_bytes)])
        }
        TypedExpr::AsChar(codepoint) => RustExpr::scoped(["char"], "from_u32")
            .call_with([embed_expr_nat(codepoint)])
            .call_method("unwrap"),
        TypedExpr::SeqLength(gt, seq) => {
            // NOTE - the natural `.len(): _ -> usize` is cast to whichever unsigned type the TypeChecker resolved for this node
            RustExpr::Operation(RustOp::AsCast(
                Box::new(embed_expr_nat(seq).vec_len()),
                gt.to_rust_type(),
            ))
        }
        TypedExpr::Append(_, seq0, seq1) => {
            let lhs = embed_expr(seq0, info);
            let rhs = embed_expr(seq1, info);
            RustExpr::FunctionCall(Box::new(RustExpr::local("seq_append")), vec![lhs, rhs])
        }
        TypedExpr::SubSeq(_, seq, ix, len) => {
            let start_expr = embed_expr_nat(ix);
            let bind_ix = RustStmt::assign(
                "ix",
                RustExpr::Operation(RustOp::AsCast(Box::new(start_expr), PrimType::Usize.into())),
            );
            let end_expr = RustExpr::infix(
                RustExpr::local("ix"),
                InfixOperator::Add,
                RustExpr::Operation(RustOp::AsCast(
                    Box::new(embed_expr_nat(len)),
                    PrimType::Usize.into(),
                )),
            );
            RustExpr::BlockScope(
                vec![bind_ix],
                Box::new(
                    // REVIEW - in some cases, we might be able to get away with slice-typed expressions, but in practice it is easier to vec everything for now and worry about performance later
                    RustExpr::scoped(["Vec"], "from").call_with([RustExpr::Borrow(Box::new(
                        RustExpr::Slice(
                            Box::new(embed_expr_nat(seq)),
                            Box::new(RustExpr::local("ix")),
                            Box::new(end_expr),
                        ),
                    ))]),
                ),
            )
        }
        TypedExpr::SubSeqInflate(_, seq, ix, len) => {
            let start_expr = embed_expr_nat(ix);

            let bind_ix = RustStmt::assign(
                "ix",
                RustExpr::Operation(RustOp::AsCast(Box::new(start_expr), PrimType::Usize.into())),
            );
            let end_expr = RustExpr::infix(
                RustExpr::local("ix"),
                InfixOperator::Add,
                RustExpr::Operation(RustOp::AsCast(
                    Box::new(embed_expr_nat(len)),
                    PrimType::Usize.into(),
                )),
            );

            let range =
                RustExpr::RangeExclusive(Box::new(RustExpr::local("ix")), Box::new(end_expr));

            RustExpr::BlockScope(
                vec![bind_ix],
                Box::new(
                    RustExpr::local("slice_ext")
                        .call_with(vec![embed_expr_nat(seq), range])
                        .call_method("to_vec"),
                ),
            )
        }
        TypedExpr::FlatMap(_, f, seq) => RustExpr::local("try_flat_map_vec")
            .call_with([
                embed_expr_nat(seq)
                    .call_method("iter")
                    .call_method("cloned"),
                embed_lambda(f, ClosureKind::Transform, true, ExprInfo::EmbedOwned),
            ])
            .wrap_try(),
        TypedExpr::FlatMapAccum(_, f, acc_init, _acc_type, seq) => {
            RustExpr::local("try_fold_map_curried")
                .call_with([
                    embed_expr_nat(seq)
                        .call_method("iter")
                        .call_method("cloned"),
                    embed_expr(acc_init, info /* ExprInfo::EmbedCloned */),
                    embed_lambda(f, ClosureKind::Transform, true, ExprInfo::EmbedOwned),
                ])
                .wrap_try()
        }
        TypedExpr::LeftFold(_, f, acc_init, _acc_type, seq) => {
            RustExpr::local("try_fold_left_curried")
                .call_with([
                    embed_expr_nat(seq)
                        .call_method("iter")
                        .call_method("cloned"),
                    embed_expr(acc_init, info /* ExprInfo::EmbedCloned */),
                    embed_lambda(f, ClosureKind::Transform, true, ExprInfo::EmbedOwned),
                ])
                .wrap_try()
        }
        TypedExpr::FlatMapList(_, f, _ret_type, seq) => RustExpr::local("try_flat_map_append_vec")
            .call_with([
                embed_expr_nat(seq)
                    .call_method("iter")
                    .call_method("cloned"),
                embed_lambda_dft(f, ClosureKind::PairBorrowOwned, true),
            ])
            .wrap_try(),
        TypedExpr::FindByKey(ty, mode, f, query, seq) => {
            // A byte-string key is borrowed as a slice (by the key closure, and for the query), and
            // any other key, an unsigned integer, is copied
            let is_bytes = query
                .get_type()
                .is_some_and(|t| t.to_rust_type().is_seq_or_slice());
            // identifier-string for the correct prelude-function to call, based on the search mode and key type
            let which_fn = match (mode, is_bytes) {
                (KeySearch::Sorted, false) => "find_by_key_sorted",
                (KeySearch::First, false) => "find_by_key_first",
                (KeySearch::Last, false) => "find_by_key_last",
                (KeySearch::Sorted, true) => "find_by_bytes_key_sorted",
                (KeySearch::First, true) => "find_by_bytes_key_first",
                (KeySearch::Last, true) => "find_by_bytes_key_last",
            };
            let (key_kind, query) = if is_bytes {
                (
                    ClosureKind::ExtractKeyRef,
                    embed_expr(query, ExprInfo::Natural).vec_as_slice(),
                )
            } else {
                (
                    ClosureKind::ExtractKey,
                    embed_expr(query, ExprInfo::Natural),
                )
            };
            let seq = embed_expr_nat(seq).vec_as_slice();
            // The prelude searches a slice. A `Vec`-typed sequence may be an owned `Vec` (e.g.
            // decoded locally) or a slice (a decoder argument), and `vec_as_slice` suits both.
            let f_extract_key = embed_lambda_dft(f, key_kind, false);
            RustExpr::local(which_fn)
                .call_with([f_extract_key, query, seq])
                .owned_opt_ref(ty.to_rust_type())
        }
        TypedExpr::Dup(_, n, expr) => {
            // NOTE - the dup count should be simple, but the duplicated expression must be move-safe
            let count = RustExpr::Operation(RustOp::AsCast(
                Box::new(embed_expr_nat(n)),
                PrimType::Usize.into(),
            ));
            RustExpr::local("dup_n").call_with([count, embed_expr_owned(expr)])
        }
        TypedExpr::Var(t, vname) => {
            // TODO[epic=soundness] - implement proper checks for proper scoping and variable-name sanitization; review the set of identifiers that are generated by codegen itself, and ensure that they do not shadow format-level variables
            let loc = RustExpr::local(vname.clone());
            let expr_type = t.to_rust_type();
            match info {
                ExprInfo::EmbedOwned => RustExpr::owned(loc, expr_type),
                ExprInfo::Natural => loc,
            }
        }
        TypedExpr::Bool(b) => RustExpr::bool_lit(*b),
        TypedExpr::U8(n) => RustExpr::u8lit(*n),
        TypedExpr::U16(n) => RustExpr::u16lit(*n),
        TypedExpr::U32(n) => RustExpr::u32lit(*n),
        TypedExpr::U64(n) => RustExpr::u64lit(*n),
        TypedExpr::Lambda(_, _, _) => unreachable!(
            "TypedExpr::Lambda unsupported as first-class embed (requires embed_lambda with proper ClosureKind argument)"
        ),
        // TODO - determine if we need to type-annotate the Some call based on the gt we are currently ignoring
        TypedExpr::LiftOption(_, Some(x)) => embed_expr(x, info).wrap_some(),
        TypedExpr::LiftOption(_, None) => RustExpr::option_none(),
    }
}

/// Constructs the appropriate `RustExpr` for an embedded (typed) numeric-subtree expression.
fn embed_numeric_expr(num: &TypedNumExpr<GenType>) -> RustExpr {
    use crate::numeric::codegen::synthesize;
    synthesize(num)
}

/// Embeds a `match` expression, given the scrutinee and its type, and the set of patterns and their corresponding branch-values.
fn embed_match_expr(
    expr: &GTExpr,
    expr_type: &GenType,
    scrutinee: &GTExpr,
    cases: &Vec<(GTPattern, GTExpr)>,
    info: ExprInfo,
) -> RustExpr {
    let head = match scrutinee
        .get_type()
        .as_deref()
        .and_then(GenType::as_vec_type)
    {
        // if the scrutinee is a `Vec`, we need to ensure that it is not moved into the match, so we borrow such scrutinees as a slice
        Some(..) => embed_expr_nat(scrutinee).vec_as_slice(),
        None => embed_expr_nat(scrutinee),
    };

    if matches!(
        expr_type,
        GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::Bool)))
    ) {
        if let Some(positive_patterns) = try_as_matches_macro_cases(cases, true) {
            return RustExpr::Macro(RustMacro::Matches(Box::new(head), positive_patterns));
        }
        if let Some(negative_patterns) = try_as_matches_macro_cases(cases, false) {
            return RustExpr::Macro(RustMacro::Matches(Box::new(head), negative_patterns)).negate();
        }
    }

    let ck = refutability_check(
        &scrutinee
            .get_type()
            .expect("unexpected lambda in match-scrutinee position"),
        cases,
    );

    let rust_cases = cases
        .iter()
        .map(|(pat, rhs)| {
            (
                MatchCaseLHS::Pattern(embed_pattern(pat)),
                vec![RustStmt::Return(
                    ReturnKind::Implicit,
                    embed_expr(rhs, info),
                )],
            )
        })
        .collect::<Vec<RustMatchCase>>();
    let rust_body = match ck {
        Refutability::Refutable | Refutability::Indeterminate => RustMatchBody::Refutable(
            rust_cases,
            RustCatchAll::ReturnErrorValue {
                value: Box::new(RustExpr::err(
                    RustExpr::scoped(["ParseError"], "ExcludedBranch")
                        .call_with([RustExpr::u64lit(get_trace(&expr))]),
                )),
            },
        ),
        Refutability::Irrefutable => RustMatchBody::Irrefutable(rust_cases),
    };
    RustExpr::Control(Box::new(RustControl::Match(Box::new(head), rust_body)))
}

/// Speculatively collects the RustPatterns corresponding to the match-set of a `matches!`-like `match` expression,
/// given a set of patterns and their corresponding branch-values.
///
/// Collects the set as a positive-match if `branch_sel` is `true` (for `matches!(x, positive)`)
/// and as a negated-match if `branch_sel` is `false` (for `!matches!(x, negative)`)
fn try_as_matches_macro_cases(
    cases: &[(GTPattern, GTExpr)],
    branch_sel: bool,
) -> Option<Vec<RustPattern>> {
    let mut accum = Vec::new();
    for (pat, branch_val) in cases {
        match branch_val {
            TypedExpr::Bool(bval) => {
                if *bval == branch_sel {
                    if matches!(pat, TypedPattern::Wildcard(..)) && cases.len() > 1 {
                        return None;
                    }
                    accum.push(embed_pattern(pat));
                } else if !matches!(pat, TypedPattern::Wildcard(..)) {
                    return None;
                }
            }
            _other => return None,
        }
    }
    Some(accum)
}

/// Shorthand for embedding an expression with `ExprInfo::Natural`
pub(crate) fn embed_expr_nat(expr: &TypedExpr<GenType>) -> RustExpr {
    embed_expr(expr, ExprInfo::Natural)
}

/// Embeds an explicit `AsU*` cast of `x` to `target`.
///
/// If the `GenType` of `x` is already exactly `target`, the cast would be a no-op, so `x` is embedded as-is
/// (e.g. `AsU32(SeqLength(..))` emits `(x.len()) as u32` rather than `((x.len()) as u32) as u32`).
fn embed_as_cast(x: &TypedExpr<GenType>, target: PrimType) -> RustExpr {
    let inner = embed_expr_nat(x);
    if x.get_type().as_deref() == Some(&GenType::from(target)) {
        inner
    } else {
        RustExpr::Operation(RustOp::AsCast(Box::new(inner), target.into()))
    }
}

/// Shorthand for embedding an expression with `ExprInfo::EmbedOwned`
pub(crate) fn embed_expr_owned(x: &TypedExpr<GenType>) -> RustExpr {
    embed_expr(x, ExprInfo::EmbedOwned)
}

mod __impls {
    use super::*;

    impl From<&ByteSet> for ByteCriterion {
        fn from(value: &ByteSet) -> Self {
            if value.is_full() {
                ByteCriterion::Any
            } else {
                match value.len() {
                    1 => {
                        let elt = value.min_elem().expect("len == 1 but no min_elem");
                        ByteCriterion::MustBe(elt)
                    }
                    255 => {
                        let elt = (!value)
                            .min_elem()
                            .expect("len == 255 but no min_elem (on negation)");
                        ByteCriterion::OtherThan(elt)
                    }
                    2..=254 => ByteCriterion::WithinSet(*value),
                    other => unreachable!("unexpected byteset len in catch-all: {other}"),
                }
            }
        }
    }
}

#[cfg(test)]
mod embed_expr_tests {
    use super::*;

    #[test]
    /// Regression test for the unoptimized case of `Expr::SeqIx(Expr::EnumFromTo(a, b), c)`
    ///
    /// Current behavior results in `(a..b)[c]`, which isn't even valid Rust-code. Because there are
    /// no compiler warnings to this effect, we can be sure that this case isn't happening in practice.
    ///
    /// Properly speaking, the outcome should be `a + c`, or a panic if `c >= b - a`.
    fn test_regression_unoptimized_seqix_of_enum_from_to() {
        let range = {
            let min = GTExpr::U32(0);
            let max = GTExpr::U32(100);
            let seq_type = GenType::from(RustType::Atom(AtomType::Comp(CompType::Vec(Box::new(
                RustType::from(MachineUint::U32),
            )))));
            GTExpr::EnumFromTo(seq_type, Box::new(min), Box::new(max))
        };
        let ix = GTExpr::U32(42);
        let expr = GTExpr::SeqIx(
            GenType::from(RustType::from(MachineUint::U32)),
            Box::new(range),
            Box::new(ix),
        );
        let actual = embed_expr_nat(&expr);
        if let RustExpr::Index(lhs, rhs) = &actual
            && let (
                RustExpr::RangeExclusive(start, stop),
                RustExpr::Operation(RustOp::AsCast(
                    ix,
                    RustType::Atom(AtomType::Prim(PrimType::Usize)),
                )),
            ) = (lhs.as_ref(), rhs.as_ref())
            && let (
                RustExpr::PrimitiveLit(RustPrimLit::Numeric(RustNumLit::U32(a))),
                RustExpr::PrimitiveLit(RustPrimLit::Numeric(RustNumLit::U32(b))),
                RustExpr::PrimitiveLit(RustPrimLit::Numeric(RustNumLit::U32(c))),
            ) = (start.as_ref(), stop.as_ref(), ix.as_ref())
            && *a == 0
            && *b == 100
            && *c == 42
        {
            ()
        } else {
            panic!("assertion failed! {actual:?} does not match expected shape")
        }
    }
}
