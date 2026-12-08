use super::*;
use crate::codegen::*;

/// Marker-type for different syntactic categories of closure, with respect to what type of
/// capture they perform (i.e. move or borrow)
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum ClosureKind {
    /// Category for closures that take a single borrowed argument, most commonly for predicates: `|_: &T| -> bool`, or `|_: &T| -> _` in general
    Predicate,
    /// Category for closures that take a single owned argument and return another owned value: `|_: T| -> T`, `|_: T| -> U`
    Transform,
    /// Hybrid category for closures taking a 2-tuple (pair) whose first element is borrowed: `|(x, y): (&T, U)| -> _`
    PairBorrowOwned,
    /// Hybrid category for closures taking an pair-argument, the first element of which is owned and the second of which is borrowed
    PairOwnedBorrow,
    /// Category for closures that 'extract' a `Copy`able key-element from a borrowed complex type, most commonly for `Expr::FindByKey`: `|_: &T| -> K`
    ///
    /// Operationally similar to [`ClosureKind::Predicate`], but specialized for `Expr::FindByKey`. In general, if the returned value is a `Copy`-typed
    /// data-member of the argument, e.g. a field or positional argument thereof, `FindByKey` is preferred over `Predicate`. For boolean predicates or
    /// general computations that don't uniquely identify the argument, `Predicate` is preferred.
    ExtractKey,
    /// Category for closures that extract a byte-string key from a borrowed complex type, for
    /// `Expr::FindByKey` on `Seq(U8)` keys: `|_: &T| -> Cow<[u8]>`. A key stored in the element is
    /// borrowed as a slice rather than copied out; one the closure builds is returned owned.
    ExtractKeyRef,
}

impl ClosureKind {
    /// Shapes the embedded body (`body`, embedded from `src`) of a closure of this kind.
    ///
    /// An `ExtractKeyRef` body becomes a `Cow<[u8]>`. When `src` is a place (a variable, or a
    /// field or tuple member of one), it is borrowed as a slice, which is valid whether it is a
    /// `Vec<u8>` or already a slice. Otherwise its value is a temporary that a borrow would not
    /// outlive, so it is converted as-is (`Cow::from` takes a `Vec<u8>` or a slice).
    fn shape_body(self, src: &GTExpr, body: RustExpr) -> RustExpr {
        match self {
            ClosureKind::ExtractKeyRef => {
                let key = if is_place_expr(src) {
                    body.vec_as_slice()
                } else {
                    body
                };
                RustExpr::scoped(["std", "borrow", "Cow"], "from").call_with([key])
            }
            _ => body,
        }
    }
}

/// Whether `expr` is embedded as a place expression (a variable, or a field or tuple member of
/// one), which a closure may return a borrow of.
fn is_place_expr(expr: &GTExpr) -> bool {
    match expr {
        TypedExpr::Var(..) => true,
        TypedExpr::RecordProj(_, inner, _) | TypedExpr::TupleProj(_, inner, _) => {
            is_place_expr(inner)
        }
        _ => false,
    }
}

/// Transcribes `GTExpr::Lambda` instances into RustExpr values.
///
/// When `kind` is `ClosureKind::Predicate` or `ClosureKind::ExtractKey`,
/// the resulting RustExpr will be a closure that operates on a **reference** to its associated argument-type.
///
/// When `kind` is `ClosureKind::Transform`, the resulting RustExpr will be a closure that operates on an **owned** value of its associated argument-type.
///
/// For hybrid `kind`s `PairBorrowOwned` and `PairOwnedBorrow`, the closure in question operates on a 2-tuple with one member borrowed and one member owned.
///
/// The `needs_ok` argument controls whether the overall body of the closure expression will be wrapped in `Ok` or not, which depends on whether
/// there are any short-circuiting code-paths within the embedded lambda body. If `true`, an `Ok(...)` will be produced. Otherwise, the body will be
/// transcribed as-is.
///
/// Additionally takes an argument `info` that dictates how the body is to be transcribed, according to the
/// implied `ExprInfo`-dependent semantics used in [`embed_expr`].
pub(super) fn embed_lambda(
    expr: &GTExpr,
    kind: ClosureKind,
    needs_ok: bool,
    info: ExprInfo,
) -> RustExpr {
    match expr {
        TypedExpr::Lambda((head_t, _), head, body) => match kind {
            ClosureKind::Predicate | ClosureKind::ExtractKey | ClosureKind::ExtractKeyRef => {
                let expansion = kind.shape_body(body, embed_expr(body, info));
                // NOTE - despite the name, `new_predicate` also applies for ExtractKey-style closures
                RustExpr::Closure(RustClosure::new_predicate(
                    head.clone(),
                    Some(head_t.clone().to_rust_type()),
                    if needs_ok {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
            ClosureKind::Transform => {
                let expansion = embed_expr(body, info);
                RustExpr::Closure(RustClosure::new_transform(
                    head.clone(),
                    Some(head_t.clone().to_rust_type()),
                    if needs_ok {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
            ClosureKind::PairBorrowOwned => {
                let RustType::AnonTuple(args) = head_t.clone().to_rust_type() else {
                    panic!("type {head_t:?} does not look like a tuple...")
                };
                let point_t = {
                    let (fst, snd) = extract_pair(args);
                    RustType::AnonTuple(vec![fst.borrow_immutable_elided(), snd])
                };
                let expansion = embed_expr(body, info);
                RustExpr::Closure(RustClosure::new_transform(
                    head.clone(),
                    Some(point_t),
                    if needs_ok {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
            ClosureKind::PairOwnedBorrow => {
                let RustType::AnonTuple(args) = head_t.clone().to_rust_type() else {
                    panic!("type {head_t:?} does not look like a tuple...")
                };
                let point_t = {
                    let (fst, snd) = extract_pair(args);
                    RustType::AnonTuple(vec![fst, snd.borrow_immutable_elided()])
                };
                let expansion = embed_expr(body, info);
                RustExpr::Closure(RustClosure::new_transform(
                    head.clone(),
                    Some(point_t),
                    if needs_ok {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
        },
        _other => unreachable!("embed_lambda_t expects a lambda, found {_other:?}"),
    }
}

/// Version of [`embed_lambda`] that uses the implied-default `ExprInfo` argument.
pub(super) fn embed_lambda_dft(expr: &GTExpr, kind: ClosureKind, needs_ok: bool) -> RustExpr {
    embed_lambda(expr, kind, needs_ok, ExprInfo::Natural)
}

#[derive(Debug, Clone)]
pub(crate) struct TypedLambda<TypeRep> {
    head: Label,
    pub(super) head_type: TypeRep,
    kind: ClosureKind,
    // REVIEW - we might be able to deprecate this field and use is_short_circuiting instead
    body: Rc<TypedExpr<TypeRep>>,
    __beta_reducible: OnceCell<bool>,
    __needs_ok: OnceCell<bool>,
}

/// REVIEW - consider how GenLambda and GenBlock interoperate (or, possibly, fail to)
pub(crate) type GenLambda = TypedLambda<GenType>;

impl GenLambda {
    pub fn get_head_var(&self) -> &Label {
        &self.head
    }

    /// Fallibly constructs a `GenLambda` from a `TypedExpr<GenType>`, panicking if it is not a Lambda variant.
    ///
    /// Additionally takes in the `kind` and `needs_ok` parameters that would normally be
    /// passed to [`GenLambda::new`] or [`embed_lambda_dft`].
    pub fn from_expr(expr: GTExpr, kind: ClosureKind) -> Self {
        let TypedExpr::Lambda((head_type, _), head, body) = expr else {
            unreachable!("GenLambda::from_expr expects a lambda, found {expr:?}")
        };
        let body = Rc::new(*body);
        Self::new(head, head_type, kind, body)
    }

    fn new(head: Label, head_type: GenType, kind: ClosureKind, body: Rc<GTExpr>) -> Self {
        Self {
            head,
            head_type,
            kind,
            body,
            __beta_reducible: OnceCell::new(),
            __needs_ok: OnceCell::new(),
        }
    }

    fn try_alpha_convert(&self, new_head: &Label) -> Option<Self> {
        assert_ne!(&self.head, new_head, "alpha conversion would be no-op");
        let _trial_conv = self.clone();
        // TOOD - implement alpha conversion
        None
    }

    pub(super) fn beta_reduce(&self, param: RustExpr, body_info: ExprInfo) -> RustExpr {
        match param.as_local() {
            Some(outer) => {
                if **outer == *self.head {
                    self.kind
                        .shape_body(&self.body, embed_expr(&self.body, body_info))
                } else if let Some(rebound) = self.try_alpha_convert(outer) {
                    self.kind
                        .shape_body(&rebound.body, embed_expr(&rebound.body, body_info))
                } else {
                    let bind_param_and_head = match self.kind {
                        ClosureKind::Predicate
                        | ClosureKind::ExtractKey
                        | ClosureKind::ExtractKeyRef => {
                            let bind_param_to_head =
                                RustStmt::assign(self.head.clone(), RustExpr::borrow_of(param));
                            vec![bind_param_to_head]
                        }
                        ClosureKind::Transform => {
                            let bind_param_to_head = RustStmt::assign(self.head.clone(), param);
                            vec![bind_param_to_head]
                        }
                        ClosureKind::PairBorrowOwned => {
                            use rust_ast::CaptureSemantics::*;
                            // REVIEW - This may lead to redundancy if the body itself de-structures the pair
                            const PAIR_BIND: [&str; 2] = ["fst", "snd"];
                            const SEMANTICS: [CaptureSemantics; 2] = [Ref, Owned];
                            let bind_param_to_tuple = RustStmt::destructure(
                                RustPattern::tuple_capture(PAIR_BIND, SEMANTICS),
                                param,
                            );
                            let bind_tuple_to_head = RustStmt::assign(
                                self.head.clone(),
                                RustExpr::local_tuple(PAIR_BIND),
                            );
                            vec![bind_param_to_tuple, bind_tuple_to_head]
                        }
                        ClosureKind::PairOwnedBorrow => {
                            use rust_ast::CaptureSemantics::*;
                            // REVIEW - This may lead to redundancy if the body itself de-structures the pair
                            const PAIR_BIND: [&str; 2] = ["fst", "snd"];
                            const SEMANTICS: [CaptureSemantics; 2] = [Owned, Ref];
                            let bind_param_to_tuple = RustStmt::destructure(
                                RustPattern::tuple_capture(PAIR_BIND, SEMANTICS),
                                param,
                            );
                            let bind_tuple_to_head = RustStmt::assign(
                                self.head.clone(),
                                RustExpr::local_tuple(PAIR_BIND),
                            );
                            vec![bind_param_to_tuple, bind_tuple_to_head]
                        }
                    };
                    let expansion = self
                        .kind
                        .shape_body(&self.body, embed_expr(&self.body, body_info));
                    RustExpr::BlockScope(bind_param_and_head, Box::new(expansion))
                }
            }
            None => {
                let head_bind = RustStmt::assign(self.head.clone(), param);
                let expansion = embed_expr(&self.body, body_info);
                RustExpr::BlockScope(vec![head_bind], Box::new(expansion))
            }
        }
    }

    /// Internal driver for [`Self::apply_pair`] after the beta-reduction criterion has been settled,
    /// which takes the final form of `param0` and `param1` without any further modifications.
    ///
    /// Specifically, this method expands the body of `self` and performs a deep traversal that
    /// appropriately substitutes the parameter-pair wherever the head variable is referenced.
    fn __apply_pair(&self, param0: RustExpr, param1: RustExpr, body_info: ExprInfo) -> RustExpr {
        let raw_expansion = embed_expr(&self.body, body_info);
        match raw_expansion {
            RustExpr::BlockScope(stmts, tail) => match stmts.as_slice() {
                // NOTE - if we are producing a RustExpr::BlockScope with an empty block, the code-generation engine is broken somehow and so we are willing to panic
                [] => unreachable!("empty RustStmt-array in RustExpr::BlockScope"),
                // NOTE - based on the `crate::helper::lambda_tuple` helper, we assume and specialize for pair-lambdas that immediately de-structure the pair (as the first statement)
                [first, rest @ ..] => match first {
                    RustStmt::LetPattern(pat, rhs, None) if rhs.as_local() == Some(&self.head) => {
                        match pat {
                            RustPattern::TupleLiteral(pair) => match &pair[..] {
                                [RustPattern::CatchAll(fst), RustPattern::CatchAll(snd)] => {
                                    let mut out_stmts = Vec::new();
                                    if let Some(fst_lbl) = fst {
                                        if rest.contains_var_ref(fst_lbl)
                                            || tail.contains_var_ref(fst_lbl)
                                        {
                                            let fst_bind =
                                                RustStmt::assign(fst_lbl.clone(), param0);
                                            out_stmts.push(fst_bind);
                                        }
                                    }
                                    if let Some(snd_lbl) = snd {
                                        if rest.contains_var_ref(snd_lbl)
                                            || tail.contains_var_ref(snd_lbl)
                                        {
                                            let snd_bind =
                                                RustStmt::assign(snd_lbl.clone(), param1);
                                            out_stmts.push(snd_bind);
                                        }
                                    }
                                    out_stmts.extend_from_slice(rest.as_ref());
                                    RustExpr::BlockScope(out_stmts, tail)
                                }
                                // NOTE - the only case of LetPattern we ever expect to see at the start of a pair-lambda body is `let (<ident0>, <ident1>) = <head-var>`. We don't mind panicking for the time being to reduce the amount of edge-case support we would otherwise have to write.
                                other => unreachable!(
                                    "expected pair-var capture pattern in lhs, found {other:?}"
                                ),
                            },
                            // NOTE - because we are presumptively a Pair-lambda, anything besides a tuple in a LetPattern statement is a sign we are calling this in the wrong place, or else earlier code-generation steps are broken
                            other => unreachable!(
                                "expected pair-var capture pattern in lhs, found {other:?}"
                            ),
                        }
                    }
                    _ => {
                        // NOTE - if we do not immediately capture the pair using a destructuring pattern, we have no reason to beta-reduce it and so we fall-back to calling our lambda with a pair argument without any specialization.
                        let arg = RustExpr::Tuple(vec![param0, param1]);
                        self.apply(arg, body_info)
                    }
                },
            },
            RustExpr::Control(ctrl) => match ctrl.as_ref() {
                // NOTE - Match is the only case where destructuring can
                RustControl::Match(scrutinee, match_body) => {
                    // NOTE - the panic within this block are mostly watermarks for exotic cases we haven't had to encounter yet, and we will drop any panic if it turns out there is a legitimate case where said branch should be handled gracefully
                    if scrutinee.as_local() != Some(&self.head) {
                        unreachable!(
                            "unexpected outer scrutinee in expansion of pair-lambda (head: {head}): {scrutinee:?}",
                            head = &self.head
                        );
                    }
                    match match_body {
                        RustMatchBody::Irrefutable(cases) => match &cases[..] {
                            [(lhs, rhs)] => match lhs {
                                MatchCaseLHS::Pattern(RustPattern::TupleLiteral(pair)) => {
                                    match &pair[..] {
                                        [fst, snd] => match (fst, snd) {
                                            (
                                                RustPattern::CatchAll(Some(fst_lbl)),
                                                RustPattern::CatchAll(Some(snd_lbl)),
                                            ) => {
                                                let fst_bind =
                                                    RustStmt::assign(fst_lbl.clone(), param0);
                                                let snd_bind =
                                                    RustStmt::assign(snd_lbl.clone(), param1);
                                                match stmts_to_block(Cow::Borrowed(rhs)) {
                                                    Some((block, ret)) => {
                                                        let all_stmts = [fst_bind, snd_bind]
                                                            .into_iter()
                                                            .chain(block.iter().cloned())
                                                            .collect();
                                                        RustExpr::BlockScope(
                                                            all_stmts,
                                                            Box::new(ret.into_owned()),
                                                        )
                                                    }
                                                    None => unreachable!(
                                                        "unexpected short-circuit: {rhs:?}"
                                                    ),
                                                }
                                            }
                                            other => unreachable!(
                                                "expected pair-var capture pattern in lhs, found {other:?}"
                                            ),
                                        },
                                        other => unreachable!("expected 2-tuple, found {other:?}"),
                                    }
                                }
                                other => unreachable!(
                                    "unexpected if-guarded or non-tuple MatchCaseLHS {other:?}"
                                ),
                            },
                            [] => unreachable!("unexpected empty match-block"),
                            other => unreachable!(
                                "unexpected multi-branch RustMatchBody in pair-lambda expansion: {other:?}"
                            ),
                        },
                        other => unreachable!(
                            "unexpected non-irrefutable RustMatchBody in pair-lambda expansion: {other:?}"
                        ),
                    }
                }
                _ => {
                    // NOTE - because this function is intended to specialize pair-lambdas that pair-destructure their head-variable, we fall-bcak to standard `apply` if this expectation is not fulfilled
                    let arg = RustExpr::Tuple(vec![param0, param1]);
                    self.apply(arg, body_info)
                }
            },
            _ => {
                // NOTE - because this function is intended to specialize pair-lambdas that pair-destructure their head-variable, we fall-bcak to standard `apply` if this expectation is not fulfilled
                let arg = RustExpr::Tuple(vec![param0, param1]);
                self.apply(arg, body_info)
            }
        }
    }

    /// Produces a new expression equivalent to the application of a pair-lambda to `(param0, param1)`, using
    /// the specified `body_info` to determine how locally-referenced variables in the lambda body are embedded.
    ///
    /// Produces the expected call `(|..| ..)((param0, param1))` if `self` is determined to be ineligible
    /// for beta-reduction.
    ///
    /// Otherwise, performs beta-reduction to return the raw body of `self` with `(param0, param1)` substituted
    /// in for the (single) head-variable, with specialization for destructuring expressions in the body.
    ///
    /// Infers the correct borrow-or-move strategy for each parameter based on the stored `ClosureKind`.
    ///
    /// # Panics
    ///
    /// Will panic if called on a [`GenLambda`] that is not a pair-lambda.
    pub(super) fn apply_pair(
        &self,
        param0: RustExpr,
        param1: RustExpr,
        body_info: ExprInfo,
    ) -> RustExpr {
        let beta_reducible = self.is_beta_reducible();
        match (self.kind, beta_reducible) {
            (_, false) => {
                let arg = RustExpr::Tuple(vec![param0, param1]);
                self.embed(body_info).call_with([arg])
            }
            (ClosureKind::Transform, true) => self.__apply_pair(param0, param1, body_info),
            (ClosureKind::Predicate, true) => self.__apply_pair(
                RustExpr::borrow_of(param0),
                RustExpr::borrow_of(param1),
                body_info,
            ),
            (ClosureKind::PairBorrowOwned, true) => {
                self.__apply_pair(RustExpr::borrow_of(param0), param1, body_info)
            }
            (ClosureKind::PairOwnedBorrow, true) => {
                self.__apply_pair(param0, RustExpr::borrow_of(param1), body_info)
            }
            (other @ (ClosureKind::ExtractKey | ClosureKind::ExtractKeyRef), true) => {
                unreachable!("unexpected ClosureKind for apply_pair: {other:?}")
            }
        }
    }

    /// Abstraction layer that allows for conditional selection of embed-closure-then-call
    /// and beta-reduction strategies.
    pub(super) fn apply(&self, param: RustExpr, body_info: ExprInfo) -> RustExpr {
        if self.should_beta_reduce(&param) {
            self.beta_reduce(param, body_info)
        } else {
            let raw = self.embed(body_info).call_with([param]);
            // REVIEW - double-check this is the right predicate to apply
            if self.needs_ok() { raw.wrap_try() } else { raw }
        }
    }

    /// Internal heuristic that returns `true` if the application of `self` to `arg` should be handled
    /// via beta-reduction rather than embed-and-call.
    fn should_beta_reduce(&self, _arg: &RustExpr) -> bool {
        // REVIEW - decide on what heuristics, if any, to replace this with
        self.is_beta_reducible()
    }

    pub fn is_beta_reducible(&self) -> bool {
        let __body = self.body.clone();
        *self
            .__beta_reducible
            .get_or_init(move || !embed_expr_nat(__body.as_ref()).has_short_circuit(true))
    }

    /// Indicates whether the body, if it is found to have short-circuiting, needs to be wrapped in `Ok(..)`.
    ///
    /// May return true even when the body does not itself short-circuit, in which case the output should not
    /// mean the caller must wrap the body in `Ok`.
    pub fn needs_ok(&self) -> bool {
        let __body = self.body.clone();
        *self
            .__needs_ok
            .get_or_init(move || embed_expr_nat(__body.as_ref()).needs_ok())
    }

    fn embed(&self, info: ExprInfo) -> RustExpr {
        match self.kind {
            ClosureKind::Predicate | ClosureKind::ExtractKey | ClosureKind::ExtractKeyRef => {
                let expansion = self
                    .kind
                    .shape_body(&self.body, embed_expr(&self.body, info));
                RustExpr::Closure(RustClosure::new_predicate(
                    self.head.clone(),
                    Some(self.head_type.clone().to_rust_type()),
                    if self.needs_ok() {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
            ClosureKind::Transform => {
                let expansion = embed_expr(&self.body, info);
                RustExpr::Closure(RustClosure::new_transform(
                    self.head.clone(),
                    Some(self.head_type.clone().to_rust_type()),
                    if self.needs_ok() {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
            ClosureKind::PairBorrowOwned => {
                let RustType::AnonTuple(args) = self.head_type.clone().to_rust_type() else {
                    panic!("type {:?} does not look like a tuple...", &self.head_type)
                };
                let point_t = {
                    let (fst, snd) = extract_pair(args);
                    RustType::AnonTuple(vec![fst.borrow_immutable_elided(), snd])
                };
                let expansion = embed_expr(&self.body, info);
                RustExpr::Closure(RustClosure::new_transform(
                    self.head.clone(),
                    Some(point_t),
                    if self.needs_ok() {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
            ClosureKind::PairOwnedBorrow => {
                let RustType::AnonTuple(args) = self.head_type.clone().to_rust_type() else {
                    panic!("type {:?} does not look like a tuple...", &self.head_type)
                };
                let point_t = {
                    let (fst, snd) = extract_pair(args);
                    RustType::AnonTuple(vec![fst, snd.borrow_immutable_elided()])
                };
                let expansion = embed_expr(&self.body, info);
                RustExpr::Closure(RustClosure::new_transform(
                    self.head.clone(),
                    Some(point_t),
                    if self.needs_ok() {
                        expansion.wrap_ok(Some("PResult"))
                    } else {
                        expansion
                    },
                ))
            }
        }
    }
}

#[cfg(test)]
mod genlambda_tests {
    use super::*;

    #[test]
    fn test_lambda_sanity() {
        const TU16: RustType = RustType::Atom(AtomType::Prim(PrimType::U16));
        const TU8: GenType = GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::U8)));
        const GEN_BOOL: GenType = GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::Bool)));
        let lambda = {
            let names = ["totlen", "seq"];
            let body = {
                let x = TypedExpr::Var(GenType::Inline(TU16), "totlen".into());
                let y = TypedExpr::AsU16(Box::new(TypedExpr::Var(
                    TU8,
                    Label::Borrowed("point_count"),
                )));
                TypedExpr::IntRel(GEN_BOOL, IntRel::Gte, Box::new(x), Box::new(y))
            };
            const HEAD_VAR: &str = "tuple_var";
            {
                let types = &[TU16, RustType::vec_of(TU16)];
                let head_type = GenType::from(RustType::AnonTuple(types.to_vec()));
                let body = {
                    let head = TypedExpr::Var(head_type.clone(), Label::Borrowed(HEAD_VAR));
                    let branches = [(
                        TypedPattern::Tuple(
                            head_type.clone(),
                            Iterator::zip(names.into_iter(), types.into_iter())
                                .map(|(pat, typ)| {
                                    TypedPattern::Binding(
                                        GenType::Inline(typ.clone()),
                                        Label::Borrowed(pat),
                                    )
                                })
                                .collect(),
                        ),
                        body,
                    )];
                    TypedExpr::Match(GEN_BOOL, Box::new(head), Vec::from_iter(branches))
                };

                GenLambda::new(
                    Label::Borrowed(HEAD_VAR),
                    head_type,
                    ClosureKind::PairOwnedBorrow,
                    Rc::new(body),
                )
            }
        };

        assert!(lambda.is_beta_reducible());
        assert!(lambda.needs_ok());

        assert_eq!(
            format!(
                "{}",
                lambda
                    .apply_pair(
                        RustExpr::Owned(OwnedRustExpr {
                            expr: Box::new(RustExpr::local("acc")),
                            kind: OwnedKind::Cloned
                        }),
                        RustExpr::local("seq"),
                        ExprInfo::default()
                    )
                    .to_fragment()
            ),
            "{\nlet totlen = acc.clone();\nlet seq = &seq;\ntotlen >= (point_count as u16)\n}"
        );
    }
}
