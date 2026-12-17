use crate::byte_set::ByteSet;
use crate::helper::{chain, compute, u8, u16be, var};
use crate::{Arith, TypeHint};

use super::*;

fn adhoc_union(iter: impl IntoIterator<Item = (&'static str, Format)>) -> Format {
    let tmp = iter
        .into_iter()
        .map(|(str, fmt)| Format::Variant(Label::from(str), Box::new(fmt)))
        .collect();
    Format::Union(tmp)
}

#[test]
fn test_union() -> TCResult<()> {
    let mut tc = TypeChecker::new();
    let format = adhoc_union([
        ("A", Format::Byte(ByteSet::full())),
        ("B", Format::EndOfInput),
    ]);
    let mut module = FormatModule::new();
    module.define_format("foo", format.clone());
    let scope = UScope::new();
    let ut = tc.infer_utype_format(&format, Ctxt::new(&module, &scope))?;
    println!("ut: {ut:?}");
    println!("tc: {tc:?}");
    let output = tc
        .reify(ut)
        .unwrap_or_else(|| panic!("reify returned None"));
    let expected = AugValueType::Union(BTreeMap::from([
        ("A".into(), AugValueType::from(BaseType::U8)),
        ("B".into(), AugValueType::Tuple(vec![])),
    ]));
    assert_eq!(output, expected);
    Ok(())
}

#[test]
fn test_non_union_complex() -> TCResult<()> {
    let mut tc = TypeChecker::new();
    let format = Format::record(vec![
        ("number", Format::Byte(ByteSet::full())),
        (
            "isEven",
            compute(Expr::Match(
                Box::new(Expr::Arith(
                    Arith::Rem,
                    Box::new(Expr::Var("number".into())),
                    Box::new(Expr::U8(2)),
                )),
                vec![
                    (Pattern::U8(0), Expr::Bool(true)),
                    (Pattern::Wildcard, Expr::Bool(false)),
                ],
            )),
        ),
    ]);
    let mut module = FormatModule::new();
    module.define_format("foo", format.clone());
    let scope = UScope::new();
    let ut = tc.infer_utype_format(&format, Ctxt::new(&module, &scope))?;
    println!("ut: {ut:?}");
    println!("tc: {tc:?}");
    let output = tc
        .reify(ut)
        .unwrap_or_else(|| panic!("reify returned None"));
    let expected = AugValueType::Record(vec![
        ("number".into(), AugValueType::from(BaseType::U8)),
        ("isEven".into(), AugValueType::from(BaseType::Bool)),
    ]);
    assert_eq!(output, expected);
    Ok(())
}

/// Each field of an `Expr::Record` is evaluated in the scope enclosing the record, so a field that refers
/// to `a` means the outer `a`, even when an earlier field is labeled `a`.
#[test]
fn expr_record_labels_do_not_bind() -> TCResult<()> {
    // labels and binders are crossed: field `a` holds the U8 bound to `b`, and vice versa
    let format = chain(
        u8(),
        "b",
        chain(
            u16be(),
            "a",
            compute(Expr::Record(vec![
                ("a".into(), var("b")),
                ("b".into(), var("a")),
            ])),
        ),
    );
    let mut module = FormatModule::new();
    module.define_format("foo", format.clone());

    let mut tc = TypeChecker::new();
    let scope = UScope::new();
    let ut = tc.infer_utype_format(&format, Ctxt::new(&module, &scope))?;
    let output = tc
        .reify(ut)
        .unwrap_or_else(|| panic!("reify returned None"));
    let expected = AugValueType::Record(vec![
        ("a".into(), AugValueType::from(BaseType::U8)),
        ("b".into(), AugValueType::from(BaseType::U16)),
    ]);
    assert_eq!(output, expected);
    Ok(())
}

#[test]
fn test_union_complex() -> TCResult<()> {
    let mut tc = TypeChecker::new();
    let format = Format::record(vec![
        ("number", Format::Byte(ByteSet::full())),
        (
            "parity",
            compute(Expr::Match(
                Box::new(Expr::Arith(
                    Arith::Rem,
                    Box::new(Expr::Var("number".into())),
                    Box::new(Expr::U8(2)),
                )),
                vec![
                    (
                        Pattern::U8(0),
                        Expr::Variant("Even".into(), Box::new(Expr::UNIT)),
                    ),
                    (
                        Pattern::Wildcard,
                        Expr::Variant("Odd".into(), Box::new(Expr::UNIT)),
                    ),
                ],
            )),
        ),
    ]);
    let mut module = FormatModule::new();
    module.define_format("foo", format.clone());
    let scope = UScope::new();
    let ut = tc.infer_utype_format(&format, Ctxt::new(&module, &scope))?;
    println!("ut: {ut:?}");
    println!("tc: {tc:?}");
    let output = tc
        .reify(ut)
        .unwrap_or_else(|| panic!("reify returned None"));
    let expected = AugValueType::Record(vec![
        ("number".into(), AugValueType::from(BaseType::U8)),
        (
            "parity".into(),
            AugValueType::Union(BTreeMap::from([
                ("Even".into(), AugValueType::UNIT),
                ("Odd".into(), AugValueType::UNIT),
            ])),
        ),
    ]);
    assert_eq!(output, expected);
    Ok(())
}

fn mk_format_u32() -> Format {
    Format::Map(
        Box::new(Format::Tuple(vec![Format::Byte(ByteSet::full()); 4])),
        Box::new(Expr::Lambda(
            "x".into(),
            Box::new(Expr::U32Be(Box::new(Expr::Var("x".into())))),
        )),
    )
}

#[test]
fn test_lambda_accum() -> TCResult<()> {
    let mut tc = TypeChecker::new();
    let format = Format::Map(
        Box::new(Format::Repeat(Box::new(mk_format_u32()))),
        Box::new(Expr::Lambda(
            "xs".into(),
            Box::new(Expr::FlatMapAccum(
                Box::new(Expr::Lambda(
                    "acc_x".into(),
                    Box::new(Expr::Tuple(vec![
                        Expr::Arith(
                            Arith::Mul,
                            Box::new(Expr::TupleProj(Box::new(Expr::Var("acc_x".into())), 0)),
                            Box::new(Expr::TupleProj(Box::new(Expr::Var("acc_x".into())), 1)),
                        ),
                        Expr::Seq(vec![Expr::Arith(
                            Arith::Add,
                            Box::new(Expr::U32(1)),
                            Box::new(Expr::Arith(
                                Arith::Mul,
                                Box::new(Expr::TupleProj(Box::new(Expr::Var("acc_x".into())), 0)),
                                Box::new(Expr::TupleProj(Box::new(Expr::Var("acc_x".into())), 1)),
                            )),
                        )]),
                    ])),
                )),
                Box::new(Expr::U32(1)),
                TypeHint::from(ValueType::Base(BaseType::U32)),
                Box::new(Expr::Var("xs".into())),
            )),
        )),
    );
    let module = FormatModule::new();
    // module.define_format("prod32", format.clone());
    let scope = UScope::new();
    let ut = tc.infer_utype_format(&format, Ctxt::new(&module, &scope))?;
    let _trace = format!("ut: {ut:?}\ntc: {tc:?}");
    let output = tc
        .reify(ut)
        .unwrap_or_else(|| panic!("reify returned None"));
    let expected = AugValueType::Seq(
        Box::new(AugValueType::from(BaseType::U32)),
        SeqBorrowHint::Constructed,
    );
    assert_eq!(output, expected);
    Ok(())
}

/// Standalone test that checks that even when a given node is ascribed auto with no default
/// resolution, if a variable bound to that node is later used in a context that is only soundly typed
/// for a specific Rep, the inference will succeed and the unique solution will be back-patched into
/// the original node being referenced-by-variable.
#[test]
fn test_standalone_auto_arith_inference() -> TCResult<()> {
    use crate::helper::{add, compute, poly_zero, record, var};

    let mut tc = TypeChecker::new();
    let f: Format = record([
        ("x", compute(poly_zero())),
        ("y", compute(add(var("x"), Expr::U32(1)))),
    ]);
    let module = FormatModule::new();
    let scope = UScope::new();
    let ut = tc.infer_utype_format(&f, Ctxt::new(&module, &scope))?;
    let output = tc
        .reify(ut)
        .unwrap_or_else(|| panic!("reify returned None"));
    let expected = AugValueType::Record(vec![
        ("x".into(), AugValueType::from(BaseType::U32)),
        ("y".into(), AugValueType::from(BaseType::U32)),
    ]);
    assert_eq!(output, expected);
    Ok(())
}

/// Unifies `OrdKey` with the constraint `other` builds, in both orders on fresh `TypeChecker`s,
/// checks that the two agree, and returns the result (with the `TypeChecker` and the variable
/// `other` was given, if any).
fn meet_ordkey(
    other: impl Fn(&mut TypeChecker, UVar) -> Constraint,
) -> TCResult<(TypeChecker, UVar, Constraint)> {
    let mut results = Vec::new();
    for ordkey_first in [true, false] {
        let mut tc = TypeChecker::new();
        let v = tc.get_new_uvar();
        let inner = tc.get_new_uvar();
        let c = other(&mut tc, inner);
        let order = if ordkey_first {
            [Constraint::OrdKey, c]
        } else {
            [c, Constraint::OrdKey]
        };
        let mut out = None;
        for c in order {
            out = Some(tc.unify_var_constraint(v, c));
        }
        results.push((tc, inner, out.unwrap()));
    }
    let (tc2, _, r2) = results.pop().unwrap();
    let (tc1, inner, r1) = results.pop().unwrap();
    match (r1, r2) {
        (Ok(c1), Ok(c2)) => {
            assert_eq!(c1, c2, "order-dependent result");
            let resolved = |tc: &TypeChecker| tc.substitute_uvar_vtype(inner).ok().flatten();
            assert_eq!(
                resolved(&tc1),
                resolved(&tc2),
                "order-dependent inner variable"
            );
            Ok((tc1, inner, c1))
        }
        (Err(e), Err(_)) => Err(e),
        (r1, r2) => panic!("order-dependent outcome: {r1:?} vs {r2:?}"),
    }
}

fn is_u8(tc: &TypeChecker, v: UVar) -> bool {
    match &tc.constraints[tc.get_canonical_uvar(v).0] {
        Constraints::Invariant(c) => {
            c.clone().normalize() == Constraint::Elem(BaseSet::Single(BaseType::U8))
        }
        _ => false,
    }
}

/// `OrdKey` meets every other kind of constraint as `unify_ordkey` specifies, with the same
/// outcome in either order.
#[test]
fn ordkey_collapses_by_partner() -> TCResult<()> {
    let u = |b| Rc::new(UType::Base(b));
    // the integer case
    let (_, _, c) = meet_ordkey(|_, _| Constraint::Elem(BaseSet::Single(BaseType::U16)))?;
    assert_eq!(
        c.normalize(),
        Constraint::Elem(BaseSet::Single(BaseType::U16))
    );
    let (_, _, c) = meet_ordkey(|_, _| Constraint::Equiv(u(BaseType::U32)))?;
    assert_eq!(
        c.normalize(),
        Constraint::Elem(BaseSet::Single(BaseType::U32))
    );
    let (_, _, c) = meet_ordkey(|_, _| Constraint::NumTree(IntSet::ZAny))?;
    assert!(
        matches!(c, Constraint::Elem(_) | Constraint::NumTree(_)),
        "{c:?}"
    );
    assert!(meet_ordkey(|_, _| Constraint::Elem(BaseSet::Single(BaseType::Bool))).is_err());
    assert!(meet_ordkey(|_, _| Constraint::Equiv(u(BaseType::Char))).is_err());
    // the byte-string case: the element becomes `U8`, and the shape is kept
    let (tc, e, c) = meet_ordkey(|_, e| {
        Constraint::Equiv(Rc::new(UType::Seq(
            Rc::new(UType::Var(e)),
            Default::default(),
        )))
    })?;
    assert!(matches!(c, Constraint::Equiv(_)) && is_u8(&tc, e), "{c:?}");
    let (tc, e, c) = meet_ordkey(|_, e| Constraint::Proj(ProjShape::SeqOf(e)))?;
    assert_eq!(c, Constraint::Proj(ProjShape::SeqOf(e)));
    assert!(is_u8(&tc, e));
    assert!(
        meet_ordkey(|_, _| Constraint::Equiv(Rc::new(UType::Seq(
            u(BaseType::U16),
            Default::default()
        ))))
        .is_err()
    );
    // neither case
    assert!(meet_ordkey(|_, p| Constraint::Proj(ProjShape::OptOf(p))).is_err());
    assert!(meet_ordkey(|_, _| Constraint::Equiv(Rc::new(UType::Tuple(vec![])))).is_err());
    // vacuous, so undecided
    let (_, _, c) = meet_ordkey(|_, _| Constraint::Equiv(Rc::new(UType::Empty)))?;
    assert_eq!(c, Constraint::OrdKey);
    // through a variable, which is then decided
    let (tc, e, _) = meet_ordkey(|_, e| Constraint::Equiv(Rc::new(UType::Var(e))))?;
    assert!(matches!(
        tc.substitute_uvar_vtype(e),
        Ok(Some(VType::Base(BaseSet::UAny)))
    ));
    Ok(())
}

/// Once one case of `OrdKey` is decided, the other is excluded.
#[test]
fn ordkey_decided_excludes_other_case() {
    let mut tc = TypeChecker::new();
    let v = tc.get_new_uvar();
    let e = tc.get_new_uvar();
    tc.unify_var_constraint(v, Constraint::OrdKey).unwrap();
    tc.unify_var_proj_elem(v, e).unwrap();
    assert!(is_u8(&tc, e));
    assert!(
        tc.unify_var_constraint(v, Constraint::Elem(BaseSet::UAny))
            .is_err()
    );

    let mut tc = TypeChecker::new();
    let v = tc.get_new_uvar();
    let e = tc.get_new_uvar();
    tc.unify_var_constraint(v, Constraint::OrdKey).unwrap();
    tc.unify_var_constraint(v, Constraint::Elem(BaseSet::UAny))
        .unwrap();
    assert!(
        tc.unify_var_constraint(v, Constraint::Proj(ProjShape::SeqOf(e)))
            .is_err()
    );
}

/// A projection other than a sequence element's is an error on an undecided key, not a panic.
#[test]
fn ordkey_rejects_other_projections() {
    let mut tc = TypeChecker::new();
    let v = tc.get_new_uvar();
    let w = tc.get_new_uvar();
    tc.unify_var_constraint(v, Constraint::OrdKey).unwrap();
    assert!(tc.unify_var_proj_param(v, w).is_err());
    assert!(tc.unify_var_proj_index(v, 0, w).is_err());
    assert!(tc.unify_var_proj_field(v, Label::Borrowed("k"), w).is_err());
}

/// `FindByKey` keys: a byte string whose element type nothing else gives is `U8` (here every key
/// is empty), an integer key takes its type from the other side, and anything else is rejected.
#[test]
fn find_by_key_key_types() {
    use crate::KeySearch;
    use crate::helper::{find_by_key, poly_zero, record, tuple_proj, var};
    let infer = |entries: Expr, query: Expr| {
        let f: Format = record([
            ("entries", compute(entries)),
            (
                "found",
                compute(find_by_key(
                    KeySearch::Last,
                    |e| tuple_proj(e, 0),
                    query,
                    var("entries"),
                )),
            ),
        ]);
        let mut tc = TypeChecker::new();
        let module = FormatModule::new();
        let scope = UScope::new();
        let ut = tc.infer_utype_format(&f, Ctxt::new(&module, &scope))?;
        tc.check_unique_solutions()?;
        Ok::<_, TCError>(tc.reify(ut).expect("reify returned None"))
    };
    let entry = |k: Expr| Expr::Tuple(vec![k, Expr::U8(0)]);
    // the key type of the `found` entry
    let key_type = |t: AugValueType| match t {
        AugValueType::Record(fields) => match &fields[1].1 {
            AugValueType::Option(entry) => match entry.as_ref() {
                AugValueType::Tuple(ts) => ts[0].clone(),
                other => panic!("unexpected entry {other:?}"),
            },
            other => panic!("unexpected found {other:?}"),
        },
        other => panic!("unexpected record {other:?}"),
    };
    let empty = || Expr::Seq(vec![]);
    let k = key_type(infer(Expr::Seq(vec![entry(empty())]), empty()).unwrap());
    assert!(
        matches!(&k, AugValueType::Seq(e, _) if **e == AugValueType::from(BaseType::U8)),
        "{k:?}"
    );
    let k = key_type(infer(Expr::Seq(vec![entry(Expr::U16(1))]), poly_zero()).unwrap());
    assert_eq!(k, AugValueType::from(BaseType::U16));
    // not a key
    assert!(infer(Expr::Seq(vec![entry(Expr::Bool(true))]), Expr::Bool(true)).is_err());
    assert!(infer(Expr::Seq(vec![entry(Expr::UNIT)]), Expr::UNIT).is_err());
    let u16s = Expr::Seq(vec![Expr::U16(1)]);
    assert!(infer(Expr::Seq(vec![entry(u16s.clone())]), u16s).is_err());
    // an integer and a byte string
    assert!(infer(Expr::Seq(vec![entry(empty())]), Expr::U8(1)).is_err());
}

/// Checks that an auto-ascribed node that is never pinned to a specific Rep causes `infer_module`
/// to return an error, rather than succeeding and leaving elaboration to panic.
#[test]
fn test_unpinned_auto_is_tc_error() {
    use crate::helper::{compute, poly_zero};

    let f: Format = compute(poly_zero());
    let module = FormatModule::new();
    match TypeChecker::infer_module(&module, &f) {
        Ok(_) => panic!("unexpected success for unpinned auto"),
        Err(e) => assert!(
            matches!(
                e.err.as_ref(),
                TCErrorKind::MultipleSolutions(..) | TCErrorKind::MultipleIntSolutions(..)
            ),
            "unexpected error: {e}"
        ),
    }
}

/// Failing any context-hints about what type an `Auto`-rep numeric (or other variable with no tiebreak default)
/// should have, an `Expr::AsU32` cast (or similar for other integer widths) forces the type which makes the
/// cast a no-op, via its cast-hint (see `CastHints`).
///
/// E.g. `AsU32(<Auto const>)` should unify without any ambiguity.
#[test]
fn expr_as_cast_over_uany_forces_type() -> TCResult<()> {
    use crate::helper::{as_u32, chain, compute, poly_zero, var};
    let f = chain(
        // NOTE - an Auto const has no rank-default, so without the cast-hint `x` is ambiguous;
        // a source with a default (e.g. SeqLength's `UAny32`) would resolve by rank alone and not test the hint
        compute(poly_zero()),
        "x",
        compute(as_u32(var("x"))),
    );
    let module = FormatModule::new();
    let uscope = UScope::new();
    let ctxt = Ctxt::new(&module, &uscope);
    let mut tc = TypeChecker::new();
    let f_var = tc.infer_var_format(&f, ctxt)?;
    tc.check_unique_solutions()?;
    match tc.expand_var(f_var) {
        Expansion::Base(BaseType::U32) => Ok(()),
        other => unreachable!("unexpected expansion {other:?}"),
    }
}

mod is_empty {
    use super::*;
    // assertion helper for testing `is_empty_var` in concert with `edge_case_is_empty_var_false_negative_on_union`
    fn assert_is_empty(f: Format) -> TCResult<()> {
        let mut module = FormatModule::new();

        // capture `f` as a string before ownership is moved into `module`
        let _f = format!("{f:?}");

        let fref = module.define_format("f", f);
        let tc = TypeChecker::infer_module(&module, &fref.call())?;

        let Some(var) = tc.lookup_level_var(fref.0) else {
            panic!("missing level for `f` ({})", fref.0)
        };
        let whnf = WHNFSolution::Var(var);
        assert!(
            tc.is_empty_var(whnf),
            "metavariable bound to assumptive void-constructing format `{_f}` judged non-empty: {whnf:?}"
        );
        assert_tables_agree(&tc);
        Ok(())
    }

    // cross-checks `compute_void_table` against the memoized `is_empty_var` over every meta-variable
    pub(super) fn assert_tables_agree(tc: &TypeChecker) {
        let table = tc.compute_void_table();
        for (ix, &is_void) in table.iter().enumerate() {
            let whnf = WHNFSolution::Var(UVar(ix));
            assert_eq!(
                tc.is_empty_var(whnf),
                is_void,
                "is_empty_var and compute_void_table disagree on {whnf:?}"
            );
        }
    }

    #[test]
    fn bare_fail_is_empty() -> TCResult<()> {
        let f = Format::Fail;
        assert_is_empty(f)
    }

    #[test]
    fn one_tuple_around_fail_is_empty() -> TCResult<()> {
        let f = crate::helper::tuple([Format::Fail]);
        assert_is_empty(f)
    }

    #[test]
    fn seq_around_fail_is_empty() -> TCResult<()> {
        let f = crate::helper::seq([Format::Fail]);
        assert_is_empty(f)
    }

    #[test]
    fn record_around_fail_is_empty() -> TCResult<()> {
        let f = crate::helper::record([("fail", Format::Fail)]);
        assert_is_empty(f)
    }

    #[test]
    fn union_over_fail_is_empty() -> TCResult<()> {
        use crate::helper::{alts_nondet, seq, tuple};
        let f = alts_nondet([
            ("every", Format::Fail),
            ("branch", tuple([Format::Fail])),
            ("fails", seq([Format::Fail])),
        ]);
        assert_is_empty(f)
    }
}

/// Reproducibility test for an edge-case in `TypeChecker::is_empty_var` where ADT-bound variables
/// will never report they are empty, even when every branch in the union has an unskippable Fail
#[test]
fn edge_case_is_empty_var_false_negative_on_union() -> TCResult<()> {
    use crate::helper::{alts_nondet, seq, tuple};

    // Step 0: build an unconditionally-failing union to see how Expansion handles it
    let fail_union = alts_nondet([
        ("every", Format::Fail),
        ("branch", tuple([Format::Fail])),
        ("fails", seq([Format::Fail])),
    ]);
    let mut tc = TypeChecker::new();
    let module = FormatModule::new();
    let uscope = UScope::new();
    let ctxt = Ctxt::new(&module, &uscope);
    let fail_var = tc.infer_var_format(&fail_union, ctxt)?;
    let exp = tc.expand_var(fail_var);
    eprintln!("{exp:?}");
    std::mem::drop(tc);

    // Step 1: build a module to include fail-union and a union that constructs a variant around a `.call()` to it, and see what happens there.
    let mut module = FormatModule::new();
    let fail_level = module.define_format("test.fail-union", fail_union);
    let wrapper_adt_level = module.define_format(
        "test.wrapper-adt",
        alts_nondet([("Void", fail_level.call()), ("Singleton", Format::ANY_BYTE)]),
    );
    let tc = TypeChecker::infer_module(&module, &wrapper_adt_level.call())?;

    // metavariable bound to the level for fail_union
    let Some(fail_var) = tc.lookup_level_var(fail_level.0) else {
        panic!("missing level for fail-union")
    };
    let Some(wrapper_var) = tc.lookup_level_var(wrapper_adt_level.0) else {
        panic!("missing level for wrapper-adt")
    };

    let reified_fail = tc
        .reify(Rc::new(fail_var.into()))
        .expect("unable to reify fail-union");

    match reified_fail {
        AugValueType::Union(map) => assert!(
            map.is_empty(),
            "inexhaustive judgment logic for empty-variant analysis over always-fail union: {map:?}"
        ),
        other => panic!("unexpected fail-union reification {other:?}"),
    }

    let reified_adt = tc
        .reify(Rc::new(wrapper_var.into()))
        .expect("unable to reify wrapper-adt");

    match reified_adt {
        AugValueType::Union(map) => match map.len() {
            0 => unreachable!("empty union found, expecting at least one member"),
            1 => {
                eprintln!("{map:?}");
                return Ok(());
            }
            2 => {
                eprintln!("{map:?}");
                panic!("variant `Void` should be pruned due to vacuity, but it was left in")
            }
            _ => unreachable!(),
        },
        other => panic!("unexpected wrapper-adt reification {other:?}"),
    }
}

/// Regression test: `lookup_level_var` used to hard-code level 0 to `UVar(0)`, which is wrong whenever the
/// top-level format passed to `infer_module` is not itself the level-0 format.
#[test]
fn lookup_level_var_level_zero_not_top() -> TCResult<()> {
    let mut module = FormatModule::new();
    let first = module.define_format("test.first", Format::Fail);
    let second = module.define_format("test.second", Format::ANY_BYTE);
    let tc = TypeChecker::infer_module(&module, &second.call())?;

    let first_var = tc.lookup_level_var(first.0).expect("missing level 0");
    let second_var = tc.lookup_level_var(second.0).expect("missing level 1");
    assert_ne!(
        tc.get_canonical_uvar(first_var),
        tc.get_canonical_uvar(second_var)
    );
    assert!(matches!(tc.expand_var(first_var), Expansion::Empty));
    assert!(matches!(
        tc.expand_var(second_var),
        Expansion::Base(BaseType::U8)
    ));
    Ok(())
}

#[test]
fn void_tables_agree_on_wrapper_adt() -> TCResult<()> {
    use crate::helper::{alts_nondet, record, seq, tuple};

    let mut module = FormatModule::new();
    let fail_level = module.define_format(
        "test.fail-union",
        alts_nondet([
            ("every", Format::Fail),
            ("branch", tuple([Format::Fail])),
            ("fails", seq([Format::Fail])),
        ]),
    );
    let wrapper_adt_level = module.define_format(
        "test.wrapper-adt",
        alts_nondet([
            ("Void", fail_level.call()),
            (
                "Nested",
                record([("x", Format::ANY_BYTE), ("v", fail_level.call())]),
            ),
            ("Singleton", Format::ANY_BYTE),
        ]),
    );
    let tc = TypeChecker::infer_module(&module, &wrapper_adt_level.call())?;
    is_empty::assert_tables_agree(&tc);
    Ok(())
}

/// `Expr::IntRel` accepts signed operands (its operands are constrained to `IntSet::ZAny`),
/// but the two operands must still have the same type, so mixed-sign comparisons are rejected.
#[test]
fn test_intrel_on_signed() {
    use crate::helper::*;
    use crate::numeric::core::TypedConst;
    use crate::numeric::helper as num;

    let i16_zero = || numeric(num::expr_const(TypedConst::from_i16(0)));

    let mut tc = TypeChecker::new();
    let same_sign = expr_eq(i16_zero(), poly_zero());
    if let Err(e) = tc.infer_var_expr(&same_sign, &UScope::new()) {
        panic!("signed IntRel should be accepted: {e}");
    }

    let mut tc = TypeChecker::new();
    let mixed_sign = expr_eq(i16_zero(), Expr::U8(0));
    assert!(
        tc.infer_var_expr(&mixed_sign, &UScope::new()).is_err(),
        "mixed-sign IntRel should be rejected"
    );
}

// --- Phase 2: `occurs`/`occurs_in`/`occurs_in_constraints`'s indirection generalization,
// exercised directly at the TypeChecker/UType level (mirroring doodle-rec's own occurs-check
// tests) rather than through a `Format` - `occurs` isn't run automatically by
// `unify_var_utype`/`unify_var_pair` in this engine (unlike doodle-rec's), so each test installs
// a constraint via `unify_var_constraint` (or `add_uvar_variant` for the union case) and then
// calls `occurs` itself, mirroring the real production call pattern.

#[test]
fn direct_self_alias_with_no_indirection_is_rejected() {
    let mut tc = TypeChecker::new();
    let v = tc.get_new_uvar();
    tc.unify_var_constraint(v, Constraint::Equiv(Rc::new(UType::Var(v))))
        .expect("installing the constraint itself should succeed");
    let err = tc
        .occurs(v)
        .expect_err("a bare self-alias with no Record/variant indirection must be rejected");
    assert!(
        matches!(*err.err, TCErrorKind::InfiniteType(..)),
        "unexpected error: {err}"
    );
}

#[test]
fn self_reference_behind_only_anonymous_types_is_rejected() {
    // `(Option<Self>,)` / `Vec<Self>`: no nominal type on the cycle to close it through.
    let shapes: [fn(Rc<UType>) -> UType; 2] = [
        |v| UType::Tuple(vec![Rc::new(UType::Option(v))]),
        |v| UType::Seq(v, SeqBorrowHint::Constructed),
    ];
    for shape in shapes {
        let mut tc = TypeChecker::new();
        let v = tc.get_new_uvar();
        tc.unify_var_constraint(v, Constraint::Equiv(Rc::new(shape(Rc::new(UType::Var(v))))))
            .expect("installing the constraint itself should succeed");
        let err = tc
            .occurs(v)
            .expect_err("a self-reference behind only Tuple/Seq/Option must be rejected");
        assert!(
            matches!(*err.err, TCErrorKind::InfiniteType(..)),
            "unexpected error: {err}"
        );
    }
}

#[test]
fn self_reference_behind_a_record_is_accepted() {
    let mut tc = TypeChecker::new();
    let v = tc.get_new_uvar();
    tc.unify_var_constraint(
        v,
        Constraint::Equiv(Rc::new(UType::Record(vec![(
            Label::from("next"),
            Rc::new(UType::Option(Rc::new(UType::Var(v)))),
        )]))),
    )
    .expect("installing the constraint itself should succeed");
    tc.occurs(v)
        .expect("a self-reference indirected through a Record must be accepted");
}

#[test]
fn self_reference_behind_a_union_variant_is_accepted() {
    // Real doodle has no `UType::Union` variant - sum-type-ness lives in `Constraints::Variant`
    // (a VarMap of labeled arms), not in `UType`'s own shape, so this is the analog of
    // doodle-rec's `self_reference_behind_a_union_variant_is_accepted`.
    let mut tc = TypeChecker::new();
    let v = tc.get_new_uvar();
    tc.add_uvar_variant(v, Label::from("S"), Rc::new(UType::Var(v)))
        .expect("adding the variant itself should succeed");
    tc.occurs(v)
        .expect("a self-reference indirected through a union variant must be accepted");
}

#[test]
fn an_unrelated_pre_existing_cycle_does_not_hang_occurs_check() {
    // w1 <-> w2 form their own legitimate, indirected cycle (through w1's Record), unrelated
    // to `target`. Checking whether `target` (which merely refers to w1, behind a Tuple of its
    // own) occurs must terminate by way of `visited`, not loop forever chasing the w1/w2 cycle.
    let mut tc = TypeChecker::new();
    let w1 = tc.get_new_uvar();
    let w2 = tc.get_new_uvar();
    tc.unify_var_constraint(
        w1,
        Constraint::Equiv(Rc::new(UType::Record(vec![(
            Label::from("w2"),
            Rc::new(UType::Var(w2)),
        )]))),
    )
    .unwrap();
    tc.unify_var_constraint(
        w2,
        Constraint::Equiv(Rc::new(UType::Tuple(vec![Rc::new(UType::Var(w1))]))),
    )
    .unwrap();
    tc.occurs(w1)
        .expect("w1/w2's own legitimate, indirected cycle must not error on itself");

    let target = tc.get_new_uvar();
    tc.unify_var_constraint(
        target,
        Constraint::Equiv(Rc::new(UType::Tuple(vec![Rc::new(UType::Var(w1))]))),
    )
    .unwrap();
    tc.occurs(target)
        .expect("target is unrelated to the w1/w2 cycle and checking it should terminate cleanly");
}

/// The actual unblock, end-to-end: a genuinely self-recursive format (built via Phase 1.5's
/// `FormatModule::define_batch_recvar`, indirected through a union arm exactly as
/// `self_reference_behind_a_union_variant_is_accepted` tests in isolation) now typechecks through the
/// real production entry point, `TypeChecker::infer_module` - not just the raw `UType`-level
/// `occurs` check above. Before this phase, this format could be registered (Phase 1.5) and
/// interpreted (Phase 1), but not typechecked for codegen purposes at all.
#[test]
fn peano_shaped_self_recursion_typechecks_via_infer_module() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let peano_body = Format::Union(vec![
        Format::Variant(Label::from("Z"), Box::new(is_byte(b'Z'))),
        Format::Variant(
            Label::from("S"),
            Box::new(Format::Tuple(vec![is_byte(b'S'), Format::RecVar(0)])),
        ),
    ]);
    let refs = module.define_batch_recvar(vec![("test.peano", peano_body)]);
    let peano_ref = refs[0];

    TypeChecker::infer_module(&module, &peano_ref.call())
        .expect("a self-recursive format indirected through a union arm must typecheck");
}

/// The value of `Format::Fail` (`UType::Empty`) is used as `kind` requires: an arithmetic
/// operand (`Constraint::Elem`) or a comparison operand (`Constraint::NumTree`). `Empty` is
/// bottom, so each must typecheck. (Using it directly as a sequence is rejected earlier, by
/// registration's own inference; `fail_branch_of_flattened_sequence_typechecks` covers the
/// `ProjShape::SeqOf` case.)
fn typecheck_use_of_fail_value(kind: &str) -> TCResult<()> {
    use crate::helper::{add, chain, expr_eq, var};

    let body = match kind {
        "arith" => compute(add(var("v"), Expr::U8(1))),
        "intrel" => compute(expr_eq(var("v"), Expr::U8(1))),
        _ => unreachable!(),
    };
    let mut module = FormatModule::new();
    let f = module.define_format("test.fail_value", chain(Format::Fail, "v", body));
    TypeChecker::infer_module(&module, &f.call()).map(|_| ())
}

#[test]
fn fail_value_unifies_with_arith_operand() {
    typecheck_use_of_fail_value("arith").expect("Empty is bottom");
}

#[test]
fn fail_value_unifies_with_intrel_operand() {
    typecheck_use_of_fail_value("intrel").expect("Empty is bottom");
}

/// The shape that found the `SeqOf` case: a `Fail` branch of an `if_then_else` whose
/// sequence-valued result is appended to and flattened (from the PDF prototype's
/// `string_in_parens`/`string_chars`).
#[test]
fn fail_branch_of_flattened_sequence_typechecks() {
    use crate::helper::{
        byte_in, cons, expr_eq, flat_map, if_then_else, is_byte, lambda, map, repeat, snoc, var,
    };

    let lim = || vec![(Label::from("lim"), ValueType::Base(BaseType::U64))];
    let mut module = FormatModule::new();
    let inner = module.define_format_args(
        "test.inner",
        lim(),
        if_then_else(
            expr_eq(var("lim"), Expr::U64(0)),
            Format::Fail,
            cons(
                is_byte(b'('),
                snoc(repeat(byte_in(b'a'..=b'z')), is_byte(b')')),
            ),
        ),
    );
    let chars = module.define_format_args(
        "test.chars",
        lim(),
        map(
            repeat(inner.call_args(vec![var("lim")])),
            lambda("xs", flat_map(lambda("x", var("x")), var("xs"))),
        ),
    );
    TypeChecker::infer_module(&module, &chars.call_args(vec![Expr::U64(2)]))
        .expect("a Fail branch is bottom");
}

/// A member of a recursive batch can keep the value of `Format::Fail` in its result and also
/// project from it, which leaves that value's type as a projection of nothing in particular.
#[test]
fn batch_member_projects_from_fail_value() {
    use crate::helper::{is_byte, record, record_proj, tuple_proj, var};

    for (what, proj) in [
        ("tuple", tuple_proj(var("v"), 0)),
        ("record", record_proj(var("v"), "field")),
    ] {
        let mut module = FormatModule::new();
        let dead = record([("v", Format::Fail), ("x", compute(proj))]);
        let body = Format::Union(vec![
            Format::Variant("leaf".into(), Box::new(is_byte(b'L'))),
            Format::Variant(
                "node".into(),
                Box::new(Format::Tuple(vec![is_byte(b'N'), Format::RecVar(0)])),
            ),
            Format::Variant(
                "dead".into(),
                Box::new(Format::Tuple(vec![is_byte(b'D'), dead])),
            ),
        ]);
        let refs = module.define_batch_recvar(vec![("test.rec", body)]);
        let ValueType::Union(branches) = module.get_format_type(refs[0].get_level()) else {
            panic!("{what}: not a union");
        };
        assert_eq!(branches["leaf"], ValueType::U8, "{what}");

        let program = crate::decoder::Compiler::compile_program(&module, &refs[0].call()).unwrap();
        let decodes = |input: &[u8]| program.run(crate::read::ReadCtxt::new(input)).is_ok();
        assert!(decodes(b"NNL"), "{what}");
        assert!(!decodes(b"ND"), "{what}");
    }
}
