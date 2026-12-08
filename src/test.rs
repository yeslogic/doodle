use std::collections::BTreeMap;
use std::rc::Rc;

use anyhow::Result as AResult;

use crate::analysis::match_tree::{CycleGuard, MatchTreeError, MatchTreeStep, lookahead_analyses};
use crate::helper::compute;
use decoder::Value;
use read::ReadCtxt;

use super::*;

fn registration(f: &Format) -> AResult<ValueType> {
    FormatModule::new().infer_format_type(&TypeScope::new(), f)
}

/// Registration rejects signed operands to native arithmetic/casts/counts/lengths but accepts Auto (`NumericHole`);
/// `RepeatBetween` bounds are well-formed; and pattern/type mismatches are reported as errors rather than panics.
#[test]
fn registration_numeric_acceptance() {
    use crate::byte_set::ByteSet;
    use crate::helper::{add, poly_zero};
    use crate::numeric::core::TypedConst;
    use crate::numeric::helper as num;

    let i16_one = || Expr::Numeric(Box::new(num::expr_const(TypedConst::from_i16(1))));
    let byte = || Box::new(Format::Byte(ByteSet::full()));

    // R1
    assert!(registration(&compute(add(i16_one(), i16_one()))).is_err());
    assert!(registration(&compute(add(poly_zero(), Expr::U8(1)))).is_ok());
    assert!(registration(&compute(Expr::AsChar(Box::new(i16_one())))).is_err());
    assert!(
        registration(&compute(Expr::AsChar(Box::new(Expr::AsU32(Box::new(
            i16_one()
        ))))))
        .is_ok()
    );
    assert!(registration(&Format::RepeatCount(Box::new(poly_zero()), byte())).is_ok());
    assert!(registration(&Format::RepeatCount(Box::new(i16_one()), byte())).is_err());

    // R4 - non-constant bounds are unrepresentable, and `min > max` is rejected by `RepeatRange::new`
    assert!(RepeatRange::new(2, 1).is_none());
    assert!(
        registration(&Format::RepeatBetween(
            RepeatRange::new(1, 2).unwrap(),
            byte()
        ))
        .is_ok()
    );

    // R5
    assert!(registration(&Format::Slice(Box::new(Expr::U32(1)), byte())).is_ok());
    assert!(registration(&Format::Slice(Box::new(poly_zero()), byte())).is_ok());
    assert!(registration(&Format::Slice(Box::new(Expr::U64(1)), byte())).is_ok());
    assert!(registration(&Format::Slice(Box::new(Expr::Bool(true)), byte())).is_err());

    // R3
    let match_u8 = |head| {
        Format::Match(
            Box::new(head),
            vec![
                (Pattern::U8(0), (*byte()).clone()),
                (Pattern::Wildcard, (*byte()).clone()),
            ],
        )
    };
    assert!(registration(&match_u8(poly_zero())).is_ok());
    assert!(registration(&match_u8(Expr::Bool(true))).is_err());
}

#[test]
fn format_let_eval_precedence() {
    let fmt = Format::Let(
        Label::Borrowed("y"),
        Box::new(Expr::U8(10)),
        Box::new(Format::Let(
            Label::Borrowed("x"),
            Box::new(Expr::Var(Label::Borrowed("y"))),
            Box::new(Format::record(vec![
                (Label::Borrowed("y"), compute(Expr::U8(5))),
                (
                    Label::Borrowed("z"),
                    compute(Expr::Var(Label::Borrowed("x"))),
                ),
            ])),
        )),
    );
    let mut module = FormatModule::new();
    let ref_fmt = module.define_format("test", fmt);
    let prog = super::decoder::Compiler::compile_program(&module, &ref_fmt.call()).unwrap();
    let buf = ReadCtxt::new(&[]);
    let (ret, _) = prog.run(buf).unwrap();
    let expected = Value::Record(vec![
        (Label::Borrowed("y"), Value::U8(5)),
        (Label::Borrowed("z"), Value::U8(10)),
    ]);
    assert_eq!(expected, ret);
}

#[test]
fn format_phantom_rec_registers_and_decodes() {
    use crate::helper::*;

    let mut module = FormatModule::new();
    let self_ref = module.define_format_phantom_rec(
        "test.recursive",
        |phantom_field| {
            Format::record(vec![
                (Label::Borrowed("tag"), u8()),
                (Label::Borrowed("child"), phantom_field),
            ])
        },
        |rec_ref| rec_ref.call(),
    );

    // Registration must have replaced the `ValueType::Any` placeholder with a real type.
    let level = self_ref.get_level();
    assert!(!matches!(module.get_format_type(level), ValueType::Any));

    let prog = super::decoder::Compiler::compile_program(&module, &self_ref.call()).unwrap();
    let buf = ReadCtxt::new(&[42u8]);
    let (ret, _) = prog.run(buf).unwrap();
    match ret {
        Value::Record(fields) => {
            assert_eq!(fields[0], (Label::Borrowed("tag"), Value::U8(42)));
        }
        other => panic!("expected a record, found {other:?}"),
    }
}

fn assert_bounds<B>(e: Expr, expected: B)
where
    Bounds: From<B>,
{
    let bounds = e.bounds();
    assert_eq!(Bounds::from(expected), bounds);
}

#[test]
fn test_expr_bounds() {
    use crate::helper::*;
    use crate::numeric::helper as n;

    // monic const expression
    assert_bounds(Expr::U8(42), 42u8);

    // arithmetic operations in doodle grammar
    assert_bounds(add(Expr::U8(1), Expr::U8(2)), 3u8);
    assert_bounds(mul(Expr::U8(1), Expr::U8(2)), 2u8);
    assert_bounds(div(Expr::U8(8), Expr::U8(2)), 4u8);
    assert_bounds(sub(Expr::U8(8), Expr::U8(2)), 6u8);

    // rem works only when both bounds are exact, but const expressions should always have exact-bounds
    assert_bounds(rem(Expr::U8(5), Expr::U8(2)), 1u8);

    // embedded numeric subtrees
    assert_bounds(numeric(n::lift_const(5000u32)), 5000u32);
    assert_bounds(
        numeric(n::binop_auto(
            numeric::BasicBinOp::Add,
            n::lift_const(1u32),
            n::auto_const(2u32),
        )),
        3u32,
    )

    // STUB - add more cases to test
}

/// Reserves a slot for a self-referential (non-`Phantom`) format at a known level, without
/// going through `define_format`'s type-checked registration - which cannot yet express such
/// a self-reference at all (see `define_format_phantom_rec_args_views`'s own doc comment: the
/// only self-reference it permits is one confined under `Format::Phantom`). These tests only
/// exercise `MatchTreeStep`/`MatchTree` construction directly, not the full
/// typecheck/codegen pipeline, so bypassing that registration path here is sufficient and
/// keeps the test focused on the cycle guard itself.
fn reserve_recursive_level(module: &mut FormatModule) -> usize {
    let level = module.names.len();
    module.names.push(Label::Borrowed("test.recursive"));
    module.args.push(Vec::new());
    module.views.push(Vec::new());
    module.formats.push(Format::EMPTY);
    module.format_types.push(ValueType::Any);
    level
}

/// Guarded (byte-first) self-recursion - `peano := 'Z' | 'S' ~ peano` - must terminate
/// `MatchTreeStep::from_format` and disambiguate correctly, without ever tripping the
/// left-recursion guard: the `ItemVar` self-reference is reached only after the `'S'` byte
/// has already been consumed, which defers it into a `Next::Sequence` continuation rather
/// than re-entering `Format::ItemVar` within this same eager descent.
#[test]
fn matchtree_guarded_self_reference_terminates_and_disambiguates() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let level = reserve_recursive_level(&mut module);
    let peano = Format::Union(vec![
        Format::Variant(Label::Borrowed("Z"), Box::new(is_byte(b'Z'))),
        Format::Variant(
            Label::Borrowed("S"),
            Box::new(Format::Tuple(vec![
                is_byte(b'S'),
                Format::ItemVar(level, Vec::new(), Vec::new()),
            ])),
        ),
    ]);
    module.formats[level] = peano.clone();

    let mut guard = CycleGuard::new();
    let step = MatchTreeStep::from_format(&module, &peano, Rc::new(Next::Empty), &mut guard);
    assert!(
        !guard.has_cycle,
        "guarded (byte-first) recursion must not be misclassified as left recursion"
    );
    assert!(!step.accept, "peano itself never accepts zero bytes");
    assert_eq!(
        step.branches.len(),
        2,
        "expected exactly one branch each for the 'Z' and 'S' prefixes, got {:?}",
        step.branches
    );
}

/// A genuinely left-recursive format - `bad := bad | 'Z'` - recurses into its own `ItemVar`
/// with zero bytes consumed in between, which `MatchTreeStep::from_format`'s guard must
/// detect (`guard.has_cycle`) instead of looping/overflowing the stack.
#[test]
fn matchtree_zero_progress_self_reference_is_detected_as_left_recursion() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let level = reserve_recursive_level(&mut module);
    let bad = Format::Union(vec![
        Format::ItemVar(level, Vec::new(), Vec::new()),
        is_byte(b'Z'),
    ]);
    module.formats[level] = bad.clone();

    let mut guard = CycleGuard::new();
    let _ = MatchTreeStep::from_format(&module, &bad, Rc::new(Next::Empty), &mut guard);
    assert!(
        guard.has_cycle,
        "an unconditional (zero-progress) self-reference must be flagged as a cycle"
    );
}

/// The same genuine left recursion as above, but reached through `MatchTree::build` (the
/// actual entry point every real `Union`/`RepeatBetween` compile site uses): the whole build
/// must fail outright (`None`, matching the existing "cannot build match tree" convention
/// used for undisambiguable unions) rather than silently treating the cyclic branch as though
/// it simply contributed no further disambiguating information.
#[test]
fn matchtree_build_fails_outright_on_genuine_left_recursion() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let level = reserve_recursive_level(&mut module);
    let bad = Format::Union(vec![
        Format::ItemVar(level, Vec::new(), Vec::new()),
        is_byte(b'Z'),
    ]);
    module.formats[level] = bad;

    let branches = vec![
        Format::Tuple(vec![
            Format::ItemVar(level, Vec::new(), Vec::new()),
            is_byte(b'A'),
        ]),
        is_byte(b'B'),
    ];
    let tree = MatchTree::build(&module, &branches, Rc::new(Next::Empty));
    assert!(
        tree.is_none(),
        "MatchTree::build must fail outright (None) on a genuinely left-recursive format, \
             not silently drop the offending branch"
    );
}

/// `MatchTree::try_build` reports which level closed a genuine zero-progress cycle.
#[test]
fn matchtree_try_build_reports_cycle_level() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let level = reserve_recursive_level(&mut module);
    module.formats[level] = Format::Union(vec![
        Format::ItemVar(level, Vec::new(), Vec::new()),
        is_byte(b'Z'),
    ]);
    let branches = vec![
        Format::ItemVar(level, Vec::new(), Vec::new()),
        is_byte(b'B'),
    ];
    let res = MatchTree::try_build(&module, &branches, Rc::new(Next::Empty));
    assert_eq!(res.err(), Some(MatchTreeError::Cycle { level }));
}

/// Two branches that both accept after the same input can never be told apart.
#[test]
fn matchtree_try_build_reports_ambiguous_accept() {
    use crate::helper::is_byte;

    let module = FormatModule::new();
    let branches = vec![is_byte(b'a'), is_byte(b'a')];
    let res = MatchTree::try_build(&module, &branches, Rc::new(Next::Empty));
    assert_eq!(
        res.err(),
        Some(MatchTreeError::Ambiguous {
            accepted: 0,
            conflicting: 1
        })
    );
}

/// `'a'* ~ 'b'` versus `'a'* ~ 'c'` can only be decided after an unbounded run of `'a'`s,
/// which exceeds any fixed lookahead depth.
#[test]
fn matchtree_try_build_reports_depth_exhausted() {
    use crate::helper::is_byte;

    let module = FormatModule::new();
    let a_star = || Format::Repeat(Box::new(is_byte(b'a')));
    let branches = vec![
        Format::Tuple(vec![a_star(), is_byte(b'b')]),
        Format::Tuple(vec![a_star(), is_byte(b'c')]),
    ];
    let res = MatchTree::try_build(&module, &branches, Rc::new(Next::Empty));
    assert_eq!(res.err(), Some(MatchTreeError::DepthExhausted));
}

/// Closing a level on leaving its body must not hide real left recursion through a nullable
/// prefix: `A := B ~ A | 'z'` with zero-width `B` is `A := A | 'z'` in disguise. Leaving `B`
/// closes only `B`; `A`'s continuation is different, so `A` is still open when it is reached.
#[test]
fn matchtree_left_recursion_through_nullable_prefix_is_a_cycle() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let b = module.define_format("test.zero", Format::Compute(Box::new(Expr::U8(0))));
    let a = reserve_recursive_level(&mut module);
    module.formats[a] = Format::Union(vec![
        Format::Tuple(vec![b.call(), Format::ItemVar(a, Vec::new(), Vec::new())]),
        is_byte(b'z'),
    ]);
    let branches = vec![Format::ItemVar(a, Vec::new(), Vec::new()), is_byte(b'y')];
    let res = MatchTree::try_build(&module, &branches, Rc::new(Next::Empty));
    assert_eq!(res.err(), Some(MatchTreeError::Cycle { level: a }));
}

/// A failure must be attributed to the right cause.
///
/// `branch0 := B ~ B ~ 'x'` with `B := ' '*` is not recursive, but it is ambiguous: an input
/// with `N` spaces before the `'x'` has `N + 1` ways to split them between the two `B`s. So
/// compilation failing is correct, but it must fail at `B`'s own `Repeat`, whose match tree
/// cannot decide when to stop. The union `[branch0, 'y']` itself is decidable (`' '`/`'x'`
/// versus `'y'`), as it is when `B` is inlined: the first `B` can match zero bytes, but the
/// walk only reaches the second `B` through the first one's exit, where the `CycleGuard` has
/// already closed it, so it is not mistaken for a zero-progress cycle.
#[test]
fn matchtree_ambiguous_repeated_nullable_item_not_reported_as_cycle() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let spaces = module.define_format("test.spaces", Format::Repeat(Box::new(is_byte(b' '))));
    let branch0 = Format::Tuple(vec![spaces.call(), spaces.call(), is_byte(b'x')]);
    let branches = vec![branch0.clone(), is_byte(b'y')];
    let res = MatchTree::try_build(&module, &branches, Rc::new(Next::Empty));
    assert!(
        res.is_ok(),
        "the union itself is decidable and must not be reported as a cycle: {:?}",
        res.err()
    );

    let union = module.define_format(
        "test.union",
        Format::Union(vec![
            Format::Variant(Label::Borrowed("X"), Box::new(branch0)),
            Format::Variant(Label::Borrowed("Y"), Box::new(is_byte(b'y'))),
        ]),
    );
    let err = super::decoder::Compiler::compile_program(&module, &union.call())
        .err()
        .expect("an ambiguous format must not compile")
        .to_string();
    assert!(
        err.starts_with("cannot build match tree for Repeat("),
        "compilation must fail at `B`'s ambiguous `Repeat`, got: {err}"
    );
}

/// Builds `Union([F: top, Z: 'z'])` as a named format and checks that it compiles, and that each
/// `(input, ok)` pair decodes (or fails to) as expected. Building it through
/// `MatchTree::build` (via `compile_program`) puts the `ItemVar`s inside `top` on the
/// `CycleGuard`'s path, which a single top-level `Tuple` never would.
/// `SkipTo(f)` decodes as `f` does at the first offset where `f` matches, paired with that
/// offset (the number of bytes skipped), or fails if there is none. `f` here needs unbounded lookahead (`Repeat1` of digits), which a
/// `PeekNot`-guarded skip cannot compile, and one input skips more bytes than the default
/// recursion limit, which a recursive `UnionNondet[f, ANY_BYTE ~ S]` cannot get past.
#[test]
fn skip_to_decodes_as_format_at_first_match() {
    use crate::helper::{byte_in, is_bytes, monad_seq, repeat1};
    use crate::loc_decoder as loc;

    let f = || monad_seq(is_bytes(b"%PDF-"), repeat1(byte_in(b'0'..=b'9')));
    let mut module = FormatModule::new();
    let skip = module.define_format("test.skip_to", Format::SkipTo(Box::new(f())));
    let direct = module.define_format("test.direct", f());
    let prog_skip =
        decoder::Compiler::compile_program(&module, &skip.call()).expect("SkipTo must compile");
    let prog_direct = decoder::Compiler::compile_program(&module, &direct.call())
        .expect("direct format must compile");

    let long = [vec![b'x'; 1000], b"%PDF-12".to_vec()].concat();
    // (input, offset of the first match, if any)
    let cases: &[(&[u8], Option<usize>)] = &[
        (b"%PDF-17", Some(0)),
        (b"junk\n%PDF-4 trailing", Some(5)),
        (b"%PDF%PDF-2", Some(4)),
        (b"%PDF-x%PDF-3%PDF-9", Some(6)),
        (&long, Some(1000)),
        (b"%PDF-", None),
        (b"no header here", None),
        (b"", None),
    ];
    for (input, start) in cases {
        let what = String::from_utf8_lossy(&input[..input.len().min(40)]);
        let skipped = prog_skip.run(ReadCtxt::new(input));
        let skipped_loc = prog_skip.run_with_loc(ReadCtxt::new(input));
        match start {
            None => {
                assert!(skipped.is_err(), "decoding {what:?}");
                assert!(skipped_loc.is_err(), "decoding {what:?} with locations");
            }
            Some(start) => {
                let (v_skip, rest_skip) = skipped.unwrap_or_else(|e| panic!("{what:?}: {e:?}"));
                let (v_direct, rest_direct) = prog_direct
                    .run(ReadCtxt::new(&input[*start..]))
                    .expect("f must match at the expected offset");
                let Value::Tuple(parts) = v_skip else {
                    panic!("SkipTo must yield a (count, value) tuple, found {v_skip:?}");
                };
                let (count, v_match) = decoder::extract_pair(parts);
                assert_eq!(
                    count.try_as_usize().unwrap(),
                    *start,
                    "count decoding {what:?}"
                );
                assert_eq!(v_match, v_direct, "value decoding {what:?}");
                assert_eq!(rest_skip.offset, rest_direct.offset + start, "{what:?}");
                let (pv_loc, rest_loc) =
                    skipped_loc.unwrap_or_else(|e| panic!("{what:?} with locations: {e:?}"));
                assert_eq!(rest_loc.offset, rest_skip.offset, "{what:?} with locations");
                // the pair spans everything consumed, and its count spans the skipped bytes
                let loc::ParsedValue::Tuple(pair) = &pv_loc else {
                    panic!("SkipTo with locations must yield a tuple, found {pv_loc:?}");
                };
                let in_buffer = |offset, length| loc::ParseLoc::InBuffer { offset, length };
                assert_eq!(
                    pair.loc,
                    in_buffer(0, rest_skip.offset),
                    "{what:?} pair span"
                );
                assert_eq!(
                    pair.inner[0].get_loc(),
                    in_buffer(0, *start),
                    "{what:?} count span"
                );
            }
        }
    }
}

/// A `MatchTree` models `SkipTo(f)` as any bytes followed by `f`: choosing between branches
/// headed by `SkipTo(f)` builds the same tree as with `Repeat(ANY_BYTE) ~ f` in its place,
/// and a branch that starts with distinguishing bytes before its `SkipTo` is still chosen
/// by them.
#[test]
fn skip_to_in_matchtree() {
    use crate::helper::{is_byte, is_bytes, monad_seq, repeat};

    let module = FormatModule::new();
    let z = || Format::Variant(Label::Borrowed("Z"), Box::new(is_bytes(b"zq")));
    for f in [is_byte(b'a'), is_bytes(b"zq"), is_bytes(b"zzz")] {
        let skip = [Format::SkipTo(Box::new(f.clone())), z()];
        let modelled = [monad_seq(repeat(Format::ANY_BYTE), f.clone()), z()];
        let tree = |branches: &[Format]| {
            MatchTree::build_for(&module, branches, Rc::new(Next::Empty), String::new)
                .map_err(|e| e.to_string())
        };
        assert_eq!(tree(&skip), tree(&modelled), "SkipTo({f:?}) vs Z");
    }

    let mut module = FormatModule::new();
    check_union_with_z(
        &mut module,
        Format::Tuple(vec![is_byte(b'a'), Format::SkipTo(Box::new(is_byte(b'b')))]),
        &[
            (b"ab", true),
            (b"axxb", true),
            (b"z", true),
            (b"azb", true),
            (b"axx", false),
        ],
    );
}

fn check_union_with_z(module: &mut FormatModule, top: Format, cases: &[(&[u8], bool)]) {
    use crate::helper::is_byte;

    let union = module.define_format(
        "test.union_with_z",
        Format::Union(vec![
            Format::Variant(Label::Borrowed("F"), Box::new(top)),
            Format::Variant(Label::Borrowed("Z"), Box::new(is_byte(b'z'))),
        ]),
    );
    let prog = super::decoder::Compiler::compile_program(module, &union.call())
        .expect("well-formed non-recursive format must compile");
    for (input, ok) in cases {
        assert_eq!(
            prog.run(ReadCtxt::new(input)).is_ok(),
            *ok,
            "decoding {:?}",
            String::from_utf8_lossy(input)
        );
    }
}

/// A named zero-width format referenced twice in a row - `F := B ~ B ~ 'x'` with
/// `B := compute(0)` - is unambiguous, so it must compile named as well as inlined. The walk
/// reaches the second `B` with zero bytes consumed, but only through the first `B`'s exit,
/// where the `CycleGuard` closes it, so the second reference is not a re-entry.
#[test]
fn matchtree_repeated_zero_width_item_is_not_a_cycle() {
    use crate::helper::is_byte;

    let zero = || Format::Compute(Box::new(Expr::U8(0)));
    let cases: &[(&[u8], bool)] = &[(b"x", true), (b"z", true), (b"y", false)];

    let mut module = FormatModule::new();
    check_union_with_z(
        &mut module,
        Format::Tuple(vec![zero(), zero(), is_byte(b'x')]),
        cases,
    );

    let mut module = FormatModule::new();
    let b = module.define_format("test.zero", zero());
    check_union_with_z(
        &mut module,
        Format::Tuple(vec![b.call(), b.call(), is_byte(b'x')]),
        cases,
    );
}

/// A nullable named format that can also match bytes, referenced twice with a separator whose
/// empty case is guarded by lookahead: `F := B ~ C ~ B ~ ('x' | 'c')`, with `B := 'a'?` and
/// `C := 'b' | Peek('c')`. `C` can only match empty right before a `'c'`, which neither `B`
/// can consume, so every input splits only one way, and it must compile named as well as
/// inlined. As in the zero-width case above, the zero-byte route `B ~ C ~ B` reaches the
/// second `B` only after leaving the first.
#[test]
fn matchtree_lookahead_separated_nullable_item_is_not_a_cycle() {
    use crate::helper::is_byte;

    let opt_a = || {
        Format::Union(vec![
            Format::Variant(Label::Borrowed("Some"), Box::new(is_byte(b'a'))),
            Format::Variant(Label::Borrowed("None"), Box::new(Format::EMPTY)),
        ])
    };
    let sep = || {
        Format::Union(vec![
            Format::Variant(Label::Borrowed("B"), Box::new(is_byte(b'b'))),
            Format::Variant(
                Label::Borrowed("P"),
                Box::new(Format::Peek(Box::new(is_byte(b'c')))),
            ),
        ])
    };
    let tail = || Format::Byte(ByteSet::from([b'x', b'c']));
    let cases: &[(&[u8], bool)] = &[
        (b"ac", true),
        (b"abax", true),
        (b"bx", true),
        (b"c", true),
        (b"z", true),
        (b"x", false),
    ];

    let mut module = FormatModule::new();
    check_union_with_z(
        &mut module,
        Format::Tuple(vec![opt_a(), sep(), opt_a(), tail()]),
        cases,
    );

    let mut module = FormatModule::new();
    let b = module.define_format("test.opt_a", opt_a());
    check_union_with_z(
        &mut module,
        Format::Tuple(vec![b.call(), sep(), b.call(), tail()]),
        cases,
    );
}

/// In `A | B` with `A := RepeatUntilLast(until 'x', any byte)` and `B := "ab"`, where `A`
/// stops is decided by the bytes' values, which a `MatchTree` cannot model. `"ax"` matches
/// only `A`, so it must either decode (as `A`), or the format must be rejected up front as
/// undecidable; choosing `B` and then failing to decode is wrong either way.
#[test]
fn matchtree_accept_stub_does_not_lose_to_byte_reading_branch() {
    use crate::helper::{alts, expr_eq, is_byte, lambda, tuple, var};
    use decoder::Value;

    let until_x = Format::RepeatUntilLast(
        Box::new(lambda("b", expr_eq(var("b"), Expr::U8(b'x')))),
        Box::new(Format::Byte(ByteSet::full())),
    );
    let mut module = FormatModule::new();
    let top = module.define_format(
        "test.accept_stub",
        alts([("A", until_x), ("B", tuple([is_byte(b'a'), is_byte(b'b')]))]),
    );
    let Ok(prog) = super::decoder::Compiler::compile_program(&module, &top.call()) else {
        return; // rejected up front
    };
    let res = prog.run(ReadCtxt::new(b"ax"));
    assert!(
        matches!(res, Ok((Value::Branch(0, _), _))),
        "\"ax\" matches only the `RepeatUntilLast` branch, got {res:?}"
    );
}

/// A format that consumes nothing where it is parsed (`Phantom`, `WithRelativeOffset`) must not
/// hide what follows it from a `MatchTree`: in `A | B` with `A := (z, 'a', 'x')` and
/// `B := ('a', 'b')`, the second byte decides.
#[test]
fn zero_width_format_leading_a_branch_does_not_hide_what_follows() {
    use crate::helper::{alts, is_byte, tuple};
    use decoder::Value;

    let any_byte = || Box::new(Format::Byte(ByteSet::full()));
    for (name, zero_width) in [
        ("Phantom", Format::Phantom(any_byte())),
        (
            "WithRelativeOffset",
            Format::WithRelativeOffset(Box::new(Expr::U32(0)), Box::new(Expr::U32(0)), any_byte()),
        ),
    ] {
        let mut module = FormatModule::new();
        let top = module.define_format(
            "test.zero_width_lead",
            alts([
                ("A", tuple([zero_width, is_byte(b'a'), is_byte(b'x')])),
                ("B", tuple([is_byte(b'a'), is_byte(b'b')])),
            ]),
        );
        let prog = super::decoder::Compiler::compile_program(&module, &top.call())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        for (input, branch) in [(&b"ax"[..], 0), (b"ab", 1)] {
            let res = prog.run(ReadCtxt::new(input));
            assert!(
                matches!(res, Ok((Value::Branch(b, _), _)) if b == branch),
                "{name}: {input:?} should decode as branch {branch}, got {res:?}"
            );
        }
    }
}

/// `Next::cat` must not drop a zero-width continuation that still *constrains* lookahead.
///
/// `MonadSeq(('a' | 'a' ~ 'c'), Peek('c'))` on input `"ac"`: only branch 0 (consume `'a'`, then
/// peek the `'c'`) can succeed, and the union's `MatchTree` can only see that if it is built
/// against the `Peek('c')` continuation. If the `Peek` is skipped as "nonproductive" (its
/// `match_bounds` is exactly 0), the tree prefers branch 1 on seeing `'c'`, which consumes the
/// whole input and then fails the `Peek`.
#[test]
fn zero_width_peek_continuation_constrains_union() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let top = module.define_format(
        "test.peek_after_union",
        Format::MonadSeq(
            Box::new(Format::Union(vec![
                Format::Variant(Label::Borrowed("A"), Box::new(is_byte(b'a'))),
                Format::Variant(
                    Label::Borrowed("AC"),
                    Box::new(Format::Tuple(vec![is_byte(b'a'), is_byte(b'c')])),
                ),
            ])),
            Box::new(Format::Peek(Box::new(is_byte(b'c')))),
        ),
    );
    let prog = super::decoder::Compiler::compile_program(&module, &top.call()).unwrap();
    assert!(
        prog.run(ReadCtxt::new(b"acc")).is_ok(),
        "branch 1 followed by a peeked 'c' must decode"
    );
    assert!(
        prog.run(ReadCtxt::new(b"ac")).is_ok(),
        "the union must pick branch 0 so that the trailing Peek('c') can succeed"
    );
}

/// `Next::sequence` must not cut a continuation short at a `Phantom`, which consumes nothing
/// and so leaves what follows it visible to lookahead.
///
/// `('a' | 'a' ~ 'c', Phantom(_), 'c')` on input `"ac"`: only branch 0 can succeed, and the
/// union's `MatchTree` can only see that if it is built against the trailing `'c'`. If the
/// `Phantom` ends the continuation, the tree prefers branch 1 on seeing `'c'`, which consumes
/// the whole input and then fails the trailing `'c'`.
#[test]
fn phantom_continuation_does_not_hide_what_follows() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let top = module.define_format(
        "test.phantom_after_union",
        Format::Tuple(vec![
            Format::Union(vec![
                Format::Variant(Label::Borrowed("A"), Box::new(is_byte(b'a'))),
                Format::Variant(
                    Label::Borrowed("AC"),
                    Box::new(Format::Tuple(vec![is_byte(b'a'), is_byte(b'c')])),
                ),
            ]),
            Format::Phantom(Box::new(Format::Byte(ByteSet::full()))),
            is_byte(b'c'),
        ]),
    );
    let prog = super::decoder::Compiler::compile_program(&module, &top.call()).unwrap();
    assert!(
        prog.run(ReadCtxt::new(b"acc")).is_ok(),
        "branch 1 followed by the trailing 'c' must decode"
    );
    assert!(
        prog.run(ReadCtxt::new(b"ac")).is_ok(),
        "the union must pick branch 0 so that the trailing 'c' can be read"
    );
}

/// End-to-end test of `FormatModule::define_batch_recvar` for a self-recursive format,
/// through the *real* public registration API (unlike the hand-poked-field tests above) and
/// the actual interpreter, at real recursion depth >= 2 - proving `Format::RecVar`'s
/// construction-time rewrite, `infer_format_type`'s registration-time type inference, and the
/// Phase 1 `MatchTree` cycle guard all compose correctly for a format nobody could have built
/// through the public API before this.
#[test]
fn define_batch_recvar_self_recursive_peano_decodes() {
    use crate::helper::is_byte;
    use decoder::Value;

    let mut module = FormatModule::new();
    let peano_body = Format::Union(vec![
        Format::Variant(Label::Borrowed("Z"), Box::new(is_byte(b'Z'))),
        Format::Variant(
            Label::Borrowed("S"),
            Box::new(Format::Tuple(vec![is_byte(b'S'), Format::RecVar(0)])),
        ),
    ]);
    let refs = module.define_batch_recvar(vec![("test.peano", peano_body)]);
    let peano_ref = refs[0];

    let prog = super::decoder::Compiler::compile_program(&module, &peano_ref.call()).unwrap();
    let buf = ReadCtxt::new(b"SSZ");
    let (ret, _) = prog.run(buf).unwrap();

    // Each layer is wrapped in `Value::Branch(index, ..)` recording which `Union` arm (Z=0,
    // S=1) matched, on top of the `Value::Variant` labeling it - both added by the decoder,
    // not spelled out in `peano_body` itself.
    let expected = Value::Branch(
        1,
        Box::new(Value::Variant(
            Label::Borrowed("S"),
            Box::new(Value::Tuple(vec![
                Value::U8(b'S'),
                Value::Branch(
                    1,
                    Box::new(Value::Variant(
                        Label::Borrowed("S"),
                        Box::new(Value::Tuple(vec![
                            Value::U8(b'S'),
                            Value::Branch(
                                0,
                                Box::new(Value::Variant(
                                    Label::Borrowed("Z"),
                                    Box::new(Value::U8(b'Z')),
                                )),
                            ),
                        ])),
                    )),
                ),
            ])),
        )),
    );
    assert_eq!(
        expected, ret,
        "peano-shaped self-recursion decoded incorrectly"
    );
}

/// Phase 5's capstone (see `experiments/doodle-rec/PLAN.md`) explicitly calls for a
/// malformed-input rejection case through the interpreter, not just the build-time
/// left-recursion rejection `define_batch_recvar_left_recursion_still_rejected_at_compile_time`
/// already covers - this proves a *well-formed* recursive grammar's `MatchTree`/decoder still
/// correctly rejects bad bytes deep inside a real recursive descent, not just at the top level.
#[test]
fn define_batch_recvar_self_recursive_peano_rejects_malformed_input() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let peano_body = Format::Union(vec![
        Format::Variant(Label::Borrowed("Z"), Box::new(is_byte(b'Z'))),
        Format::Variant(
            Label::Borrowed("S"),
            Box::new(Format::Tuple(vec![is_byte(b'S'), Format::RecVar(0)])),
        ),
    ]);
    let refs = module.define_batch_recvar(vec![("test.peano", peano_body)]);
    let peano_ref = refs[0];

    let prog = super::decoder::Compiler::compile_program(&module, &peano_ref.call()).unwrap();
    // Two valid 'S' layers deep, then a byte that is neither 'S' nor 'Z' - must be rejected
    // from *within* the recursive descent, not just at the top-level call.
    let buf = ReadCtxt::new(b"SSX");
    assert!(
        prog.run(buf).is_err(),
        "a byte that is neither 'Z' nor 'S', reached mid-recursion, must be rejected"
    );
}

/// Same as above, but for genuine *mutual* recursion (two distinct batch members referencing
/// each other, not just themselves) - the shape doodle-rec's own port-planning found exercises
/// different code paths than self-recursion alone (e.g. Box-placement ordering across distinct
/// types, relevant to a later phase). Decodes real input alternating between both members at
/// depth >= 2.
#[test]
fn define_batch_recvar_mutual_recursion_ping_pong_decodes() {
    use crate::helper::is_byte;
    use decoder::Value;

    let mut module = FormatModule::new();
    // ping (batch index 0) refers to pong (index 1); pong refers back to ping (index 0).
    let ping_body = Format::Union(vec![
        Format::Variant(Label::Borrowed("Stop"), Box::new(is_byte(b'X'))),
        Format::Variant(
            Label::Borrowed("ToPong"),
            Box::new(Format::Tuple(vec![is_byte(b'p'), Format::RecVar(1)])),
        ),
    ]);
    let pong_body = Format::Union(vec![
        Format::Variant(Label::Borrowed("Stop"), Box::new(is_byte(b'Y'))),
        Format::Variant(
            Label::Borrowed("ToPing"),
            Box::new(Format::Tuple(vec![is_byte(b'q'), Format::RecVar(0)])),
        ),
    ]);
    let refs = module.define_batch_recvar(vec![("test.ping", ping_body), ("test.pong", pong_body)]);
    let ping_ref = refs[0];

    let prog = super::decoder::Compiler::compile_program(&module, &ping_ref.call()).unwrap();
    let buf = ReadCtxt::new(b"pqX");
    let (ret, _) = prog.run(buf).unwrap();

    // See the peano test above for why each layer is wrapped in `Value::Branch(index, ..)`
    // (Stop=0, ToPong/ToPing=1 in both ping's and pong's own Union) on top of `Value::Variant`.
    let expected = Value::Branch(
        1,
        Box::new(Value::Variant(
            Label::Borrowed("ToPong"),
            Box::new(Value::Tuple(vec![
                Value::U8(b'p'),
                Value::Branch(
                    1,
                    Box::new(Value::Variant(
                        Label::Borrowed("ToPing"),
                        Box::new(Value::Tuple(vec![
                            Value::U8(b'q'),
                            Value::Branch(
                                0,
                                Box::new(Value::Variant(
                                    Label::Borrowed("Stop"),
                                    Box::new(Value::U8(b'X')),
                                )),
                            ),
                        ])),
                    )),
                ),
            ])),
        )),
    );
    assert_eq!(
        expected, ret,
        "ping/pong mutual recursion decoded incorrectly"
    );
}

/// Same mutual recursion as above, but with each variant's payload built via
/// [`crate::helper::record`] (the "1-tuple variant convention real doodle productions end up
/// with") rather than a raw `Tuple`. This is the exact shape that surfaced Phase 4's "Finding
/// B" (see `experiments/doodle-rec/PLAN.md`): `Format::record`'s desugaring to nested
/// `LetFormat`s ending in a zero-width `Compute(Record(...))` step wrapped `next` in a
/// `Next::Cat` for the recursive last field, even though that wrapper adds no real lookahead
/// information - giving the self-referential field a structurally different `next` than its
/// own top-level entry used, missing `decoder_map`'s `(level, next)` cache and (in
/// `codegen::typed_decoder`) compiling into a dead always-failing decoder. Here we exercise
/// `decoder::Compiler`'s identically-shaped bug in the plain interpreter path: before the
/// `LetFormat`/`MonadSeq` fix, `pong`'s `next` field failed to build a `MatchTree` for its
/// duplicate compile of `ping`, surfacing as an `anyhow!` error from `compile_program` rather
/// than a decode.
#[test]
fn define_batch_recvar_mutual_recursion_ping_pong_record_variant_decodes() {
    use crate::helper::{is_byte, record};
    use decoder::Value;

    let mut module = FormatModule::new();
    let ping_body = Format::Union(vec![
        Format::Variant(Label::Borrowed("Stop"), Box::new(is_byte(b'X'))),
        Format::Variant(
            Label::Borrowed("ToPong"),
            Box::new(record([
                ("tag", is_byte(b'p')),
                ("next", Format::RecVar(1)),
            ])),
        ),
    ]);
    let pong_body = Format::Union(vec![
        Format::Variant(Label::Borrowed("Stop"), Box::new(is_byte(b'Y'))),
        Format::Variant(
            Label::Borrowed("ToPing"),
            Box::new(record([
                ("tag", is_byte(b'q')),
                ("next", Format::RecVar(0)),
            ])),
        ),
    ]);
    let refs = module.define_batch_recvar(vec![
        ("test.ping_rec", ping_body),
        ("test.pong_rec", pong_body),
    ]);
    let ping_ref = refs[0];

    let prog = super::decoder::Compiler::compile_program(&module, &ping_ref.call()).unwrap();
    let buf = ReadCtxt::new(b"pqX");
    let (ret, _) = prog.run(buf).unwrap();

    // Same `Value::Branch`/`Value::Variant` wrapping as the raw-`Tuple` version above; the
    // variant payload itself is now a `Value::Record` (tag, next) rather than a `Value::Tuple`.
    let expected = Value::Branch(
        1,
        Box::new(Value::Variant(
            Label::Borrowed("ToPong"),
            Box::new(Value::Record(vec![
                (Label::Borrowed("tag"), Value::U8(b'p')),
                (
                    Label::Borrowed("next"),
                    Value::Branch(
                        1,
                        Box::new(Value::Variant(
                            Label::Borrowed("ToPing"),
                            Box::new(Value::Record(vec![
                                (Label::Borrowed("tag"), Value::U8(b'q')),
                                (
                                    Label::Borrowed("next"),
                                    Value::Branch(
                                        0,
                                        Box::new(Value::Variant(
                                            Label::Borrowed("Stop"),
                                            Box::new(Value::U8(b'X')),
                                        )),
                                    ),
                                ),
                            ])),
                        )),
                    ),
                ),
            ])),
        )),
    );
    assert_eq!(
        expected, ret,
        "ping/pong mutual recursion through Format::record decoded incorrectly"
    );
}

/// A batch member registered via the real public API can still be genuinely left-recursive
/// (`define_batch_recvar` itself never checks for progress - `infer_format_type` has no
/// occurs-check at all, see its own doc comment on `Format::RecVar`) - proving Phase 1's guard
/// still catches it at `MatchTree`-build time, reached this time via the ordinary
/// `decoder::Compiler::compile_program` entry point rather than calling `MatchTree::build`
/// directly, and that registration itself does not hang or panic.
#[test]
fn define_batch_recvar_left_recursion_still_rejected_at_compile_time() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    // bad := bad | 'Z' -- zero-progress self-reference in the first branch.
    let bad_body = Format::Union(vec![Format::RecVar(0), is_byte(b'Z')]);
    let refs = module.define_batch_recvar(vec![("test.bad", bad_body)]);
    let bad_ref = refs[0];

    let result = super::decoder::Compiler::compile_program(&module, &bad_ref.call());
    assert!(
        result.is_err(),
        "compiling a genuinely left-recursive format must fail cleanly, not panic or hang"
    );
}

/// A compile error for an undecidable choice says why the `MatchTree` could not be built.
#[test]
fn match_tree_compile_errors_report_the_reason() {
    use crate::helper::{alts, is_byte, tuple};

    let error_for = |module: &FormatModule, f: &Format| {
        super::decoder::Compiler::compile_program(module, f)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    };
    let a_star = || Format::Repeat(Box::new(is_byte(b'a')));

    let module = FormatModule::new();
    let ambiguous = alts([("A", is_byte(b'a')), ("B", is_byte(b'a'))]);
    assert!(error_for(&module, &ambiguous).contains("both accept the same input"));
    let too_deep = alts([
        ("B", tuple([a_star(), is_byte(b'b')])),
        ("C", tuple([a_star(), is_byte(b'c')])),
    ]);
    assert!(error_for(&module, &too_deep).contains("bytes of lookahead"));

    let mut module = FormatModule::new();
    let bad_body = Format::Union(vec![Format::RecVar(0), is_byte(b'Z')]);
    let bad = module.define_batch_recvar(vec![("test.bad", bad_body)])[0];
    assert!(
        error_for(&module, &bad.call())
            .contains("zero-progress recursive cycle through `test.bad`")
    );
}

/// A `RecVar` index past the end of its batch must be rejected at registration, rather than
/// becoming an `ItemVar` that indexes out of bounds or silently aliases whatever format is
/// registered at that level later.
#[test]
#[should_panic(expected = "Format::RecVar(1) is out of range for a recursive batch of 1 member(s)")]
fn define_batch_recvar_rejects_out_of_range_rec_var() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let body = Format::Union(vec![
        Format::Variant(Label::Borrowed("Z"), Box::new(is_byte(b'Z'))),
        Format::Variant(
            Label::Borrowed("S"),
            Box::new(Format::Tuple(vec![is_byte(b'S'), Format::RecVar(1)])),
        ),
    ]);
    let _ = module.define_batch_recvar(vec![("test.typo", body)]);
}

/// A `RecVar` passed to `define_format` (outside any batch) is a usage error, and the panic
/// must say so.
#[test]
#[should_panic(expected = "is only valid in the body of a `define_batch_recvar` member")]
fn define_format_rejects_rec_var() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let _ = module.define_format(
        "test.stray",
        Format::Union(vec![is_byte(b'Z'), Format::RecVar(0)]),
    );
}

/// Same as above, for a `RecVar` returned from a `define_batch_with` builder, which must
/// use its `FormatRef`s instead.
#[test]
#[should_panic(expected = "is only valid in the body of a `define_batch_recvar` member")]
fn define_batch_with_rejects_rec_var() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let _ = module.define_batch_with(
        ["test.stray"],
        [Box::new(|_refs: &[FormatRef; 1]| {
            Format::Union(vec![
                Format::Variant(Label::Borrowed("Z"), Box::new(is_byte(b'Z'))),
                Format::Variant(
                    Label::Borrowed("S"),
                    Box::new(Format::Tuple(vec![is_byte(b'S'), Format::RecVar(0)])),
                ),
            ])
        })],
    );
}

/// `down(n) := 'a'{n} ~ ('Z' | 'S' ~ down(n + 1))`: each level reads one more `'a'` than the
/// last, so whether an input decodes depends on the argument each recursive call passes.
/// The parameterized member is batch index 0, never reached through a call while the batch
/// is type-checked.
fn define_down(module: &mut FormatModule) -> FormatRef {
    use crate::helper::{add, is_byte, repeat_count, tuple, var};

    let [down] = module.define_batch_with_args(
        [("test.down", vec![(Label::Borrowed("n"), ValueType::U8)])],
        [Box::new(|&[down]: &[FormatRef; 1]| {
            tuple([
                repeat_count(var("n"), is_byte(b'a')),
                Format::Union(vec![
                    Format::Variant(Label::Borrowed("Z"), Box::new(is_byte(b'Z'))),
                    Format::Variant(
                        Label::Borrowed("S"),
                        Box::new(tuple([
                            is_byte(b'S'),
                            down.call_args(vec![add(var("n"), Expr::U8(1))]),
                        ])),
                    ),
                ]),
            ])
        })],
    );
    down
}

/// A type annotation that names a recursive batch member's type (which contains
/// `ValueType::Rec`) is accepted by the `TypeChecker`, in a later batch and in whole-module
/// inference, whether or not the annotated level has been reached when the annotation is
/// met (the deferred path, `TypeChecker::resolve_pending_recs`).
#[test]
fn rec_type_annotation_in_later_batch() {
    use crate::helper::{chain, compute, expr_none, expr_some, lambda_tuple, left_fold, var};

    let mut module = FormatModule::new();
    let down = define_down(&mut module);
    let down_type = module.get_format_type(down.get_level()).clone();
    assert!(
        format!("{down_type:?}").contains("Rec("),
        "test.down's type should refer back to itself: {down_type:?}"
    );
    // Keeps the last element of `seq`, with an accumulator typed `Option(test.down)`
    let keep_last = move |seq: Expr| {
        left_fold(
            lambda_tuple(["acc", "x"], expr_some(var("x"))),
            expr_none(),
            ValueType::Option(Box::new(down_type.clone())),
            seq,
        )
    };
    let keep_last_ = keep_last.clone();
    // `test.down` is reached (through the call) before the annotation is
    let [reached] = module.define_batch_with_args(
        [("test.reached", vec![])],
        [Box::new(move |_: &[FormatRef; 1]| {
            chain(
                down.call_args(vec![Expr::U8(0)]),
                "d",
                compute(keep_last_(Expr::Seq(vec![var("d")]))),
            )
        })],
    );
    // `test.down` is never reached, only named by the annotation
    let [_unreached] = module.define_batch_with_args(
        [("test.unreached", vec![])],
        [Box::new(move |_: &[FormatRef; 1]| {
            compute(keep_last(Expr::Seq(vec![])))
        })],
    );

    typecheck::TypeChecker::infer_module(&module, &reached.call())
        .expect("whole-module inference accepts the annotation");
    let prog = super::decoder::Compiler::compile_program(&module, &reached.call()).unwrap();
    // `test.down(0)`: no `a`, then `S` and `test.down(1)`, which is one `a`, then `Z`
    assert!(prog.run(ReadCtxt::new(b"SaZ")).is_ok());
}

/// In a recursive batch, the result of a member's call to itself (typed `Any` in
/// registration's first pass) can be used like any other value: unwrapped by a match whose
/// fallback is `Fail` (`Any` against `Empty`), projected, decoded from, measured and folded
/// over. The batch's real type comes from the `TypeChecker` afterwards.
#[test]
fn batch_member_uses_own_call_result() {
    use crate::helper::{
        add, alts, as_u64, bind, chain, compute, decode_bytes, fmt_match, is_byte, lambda_tuple,
        left_fold, monad_seq, record_auto, record_proj, repeat_count, seq_length, var,
    };
    let mut module = FormatModule::new();
    // `L` then two bytes is a `leaf`; `N` then a `leaf` is a `node` describing its bytes
    let [f] = module.define_batch_with_args(
        [("test.use_self", vec![])],
        [Box::new(|&[f]: &[FormatRef; 1]| {
            let bytes = || record_proj(var("l"), "bytes");
            let unwrap_leaf = fmt_match(
                var("r"),
                [
                    (
                        Pattern::Variant("leaf".into(), Box::new(bind("l"))),
                        compute(var("l")),
                    ),
                    (Pattern::Wildcard, Format::Fail),
                ],
            );
            let sum = left_fold(
                lambda_tuple(["acc", "b"], add(var("acc"), as_u64(var("b")))),
                Expr::U64(0),
                ValueType::Base(BaseType::U64),
                bytes(),
            );
            alts([
                (
                    "leaf",
                    monad_seq(
                        is_byte(b'L'),
                        record_auto([("bytes", repeat_count(Expr::U8(2), Format::ANY_BYTE))]),
                    ),
                ),
                (
                    "node",
                    monad_seq(
                        is_byte(b'N'),
                        chain(
                            f.call(),
                            "r",
                            chain(
                                unwrap_leaf,
                                "l",
                                record_auto([
                                    ("first", decode_bytes(bytes(), Format::ANY_BYTE)),
                                    ("len", compute(as_u64(seq_length(bytes())))),
                                    ("sum", compute(sum)),
                                ]),
                            ),
                        ),
                    ),
                ),
            ])
        })],
    );
    let u64t = || ValueType::Base(BaseType::U64);
    assert_eq!(
        module.get_format_type(f.get_level()),
        &ValueType::Union(std::collections::BTreeMap::from([
            (
                Label::Borrowed("leaf"),
                ValueType::Record(vec![(
                    Label::Borrowed("bytes"),
                    ValueType::Seq(Box::new(ValueType::Base(BaseType::U8)))
                )])
            ),
            (
                Label::Borrowed("node"),
                ValueType::Record(vec![
                    (Label::Borrowed("first"), ValueType::Base(BaseType::U8)),
                    (Label::Borrowed("len"), u64t()),
                    (Label::Borrowed("sum"), u64t()),
                ])
            ),
        ]))
    );
    let prog = super::decoder::Compiler::compile_program(&module, &f.call()).unwrap();
    assert!(prog.run(ReadCtxt::new(b"NLab")).is_ok());
    assert!(prog.run(ReadCtxt::new(b"NNLab")).is_err());
}

/// A byte-level cast of bytes that come from a later member of the same batch, which are typed
/// `Any` in registration's first pass, is accepted if those are bytes, and as many as the cast
/// takes.
#[test]
fn byte_cast_of_later_batch_member() {
    use crate::helper::{chain, compute, u16be, var};

    type Cast = fn(Box<Expr>) -> Expr;
    // Defines a batch whose first member casts `n` values, all but one of them from the
    // second member, `elem`
    let define = |cast: Cast, n: usize, elem: fn() -> Format| {
        let mut module = FormatModule::new();
        let [top, _] = module.define_batch_with(
            ["test.cast", "test.elem"],
            [
                Box::new(move |&[_, elem]: &[FormatRef; 2]| {
                    let names: Vec<Label> = (0..n).map(|i| format!("b{i}").into()).collect();
                    let args = names.iter().map(|b| var(b.clone())).collect();
                    let init = compute(cast(Box::new(Expr::Tuple(args))));
                    names.into_iter().enumerate().rfold(init, |f, (i, b)| {
                        let byte = if i == 0 {
                            Format::ANY_BYTE
                        } else {
                            elem.call()
                        };
                        chain(byte, b, f)
                    })
                }),
                Box::new(move |_: &[FormatRef; 2]| elem()),
            ],
        );
        (module, top)
    };
    let rejects = |cast, n, elem| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| define(cast, n, elem))).is_err()
    };

    let input = [1, 2, 3, 4, 5, 6, 7, 8];
    let cases: [(Cast, usize, ValueType, decoder::Value); 6] = [
        (Expr::U16Be, 2, ValueType::U16, decoder::Value::U16(0x0102)),
        (Expr::U16Le, 2, ValueType::U16, decoder::Value::U16(0x0201)),
        (
            Expr::U32Be,
            4,
            ValueType::U32,
            decoder::Value::U32(0x0102_0304),
        ),
        (
            Expr::U32Le,
            4,
            ValueType::U32,
            decoder::Value::U32(0x0403_0201),
        ),
        (
            Expr::U64Be,
            8,
            ValueType::U64,
            decoder::Value::U64(0x0102_0304_0506_0708),
        ),
        (
            Expr::U64Le,
            8,
            ValueType::U64,
            decoder::Value::U64(0x0807_0605_0403_0201),
        ),
    ];
    for (cast, n, cast_type, value) in cases {
        let (module, top) = define(cast, n, || Format::ANY_BYTE);
        assert_eq!(module.get_format_type(top.get_level()), &cast_type);
        let prog = super::decoder::Compiler::compile_program(&module, &top.call()).unwrap();
        assert_eq!(prog.run(ReadCtxt::new(&input)).unwrap().0, value);

        assert!(rejects(cast, n, u16be), "{cast_type:?} of non-bytes");
        assert!(
            rejects(cast, n + 1, || Format::ANY_BYTE),
            "{cast_type:?} of too many"
        );
    }
}

/// A recursive-batch member can pattern-match the result of its own call, whose type is
/// still registration's `Any` placeholder in the first pass (`Pattern::build_scope`), and
/// gets the batch's real type from the `TypeChecker` afterwards.
#[test]
fn batch_member_matches_own_call_result() {
    use crate::helper::{alts, bind, chain, compute, fmt_match, is_byte, monad_seq, var};
    let mut module = FormatModule::new();
    // `L` is `leaf('L')`; `N` then a `leaf(x)` is `node(x)`, and `N` then a `node` fails
    let [f] = module.define_batch_with_args(
        [("test.unwrap_self", vec![])],
        [Box::new(|&[f]: &[FormatRef; 1]| {
            alts([
                ("leaf", is_byte(b'L')),
                (
                    "node",
                    monad_seq(
                        is_byte(b'N'),
                        chain(
                            f.call(),
                            "r",
                            fmt_match(
                                var("r"),
                                [
                                    (
                                        Pattern::Variant("leaf".into(), Box::new(bind("x"))),
                                        compute(var("x")),
                                    ),
                                    (Pattern::Wildcard, Format::Fail),
                                ],
                            ),
                        ),
                    ),
                ),
            ])
        })],
    );
    assert_eq!(
        module.get_format_type(f.get_level()),
        &ValueType::Union(std::collections::BTreeMap::from([
            (Label::Borrowed("leaf"), ValueType::Base(BaseType::U8)),
            (Label::Borrowed("node"), ValueType::Base(BaseType::U8)),
        ]))
    );
    let prog = super::decoder::Compiler::compile_program(&module, &f.call()).unwrap();
    assert!(prog.run(ReadCtxt::new(b"NL")).is_ok());
    assert!(prog.run(ReadCtxt::new(b"NNL")).is_err());
}

/// A pattern matches a value of type `Empty` vacuously (`Pattern::build_scope`). Here it is
/// a batch member's own call result, passed through a format-level match with a `Fail` arm:
/// registration's first pass types the call as the `Any` placeholder, and `compute(Any)`
/// meets `Fail : Empty` at `Empty`, which is then matched.
#[test]
fn batch_member_matches_placeholder_joined_with_fail() {
    use crate::helper::{alts, bind, chain, compute, fmt_match, is_byte, monad_seq, var};
    let leaf = |p: Pattern| Pattern::Variant("leaf".into(), Box::new(p));
    let mut module = FormatModule::new();
    // As `test.unwrap_self` in `batch_member_matches_own_call_result`, through a match
    let [f] = module.define_batch_with_args(
        [("test.unwrap_self_fail", vec![])],
        [Box::new(move |&[f]: &[FormatRef; 1]| {
            let only_leaf = fmt_match(
                var("r"),
                [
                    (leaf(Pattern::Wildcard), compute(var("r"))),
                    (Pattern::Wildcard, Format::Fail),
                ],
            );
            let unwrap_leaf = fmt_match(
                var("o"),
                [
                    (leaf(bind("x")), compute(var("x"))),
                    (Pattern::Wildcard, Format::Fail),
                ],
            );
            alts([
                ("leaf", is_byte(b'L')),
                (
                    "node",
                    monad_seq(
                        is_byte(b'N'),
                        chain(f.call(), "r", chain(only_leaf, "o", unwrap_leaf)),
                    ),
                ),
            ])
        })],
    );
    assert_eq!(
        module.get_format_type(f.get_level()),
        &ValueType::Union(std::collections::BTreeMap::from([
            (Label::Borrowed("leaf"), ValueType::Base(BaseType::U8)),
            (Label::Borrowed("node"), ValueType::Base(BaseType::U8)),
        ]))
    );
    let prog = super::decoder::Compiler::compile_program(&module, &f.call()).unwrap();
    assert!(prog.run(ReadCtxt::new(b"NL")).is_ok());
    assert!(prog.run(ReadCtxt::new(b"NNL")).is_err());
}

/// A pattern matches the value of a `Format::Fail`, of type `Empty`, vacuously.
#[test]
fn pattern_matches_empty() {
    use crate::helper::{bind, chain, compute, fmt_match, var};
    let f = chain(
        Format::Fail,
        "r",
        fmt_match(
            var("r"),
            [(
                Pattern::Variant("a".into(), Box::new(bind("x"))),
                compute(var("x")),
            )],
        ),
    );
    let mut module = FormatModule::new();
    let top = module.define_format("test.match_fail", f);
    let prog = super::decoder::Compiler::compile_program(&module, &top.call()).unwrap();
    assert!(prog.run(ReadCtxt::new(b"")).is_err());
}

/// A `Fail` unified with a union-typed format keeps the union: `Fail`'s type, `Empty`, is
/// bottom also where it meets a union's variable (`TypeChecker::transfer_constraints`),
/// rather than leaving the combined variable `Empty`. Here the `Fail` branch comes first, so
/// the canonical variable starts out `Empty`.
#[test]
fn fail_branch_keeps_union_type() {
    use crate::helper::{alts, expr_not, if_then_else, is_byte, var};
    let union = || {
        ValueType::Union(std::collections::BTreeMap::from([
            (Label::Borrowed("a"), ValueType::Base(BaseType::U8)),
            (Label::Borrowed("b"), ValueType::Base(BaseType::U8)),
        ]))
    };
    for fail_first in [true, false] {
        let mut module = FormatModule::new();
        let [f] = module.define_batch_with_args(
            [(
                "test.guarded_union",
                vec![(Label::Borrowed("ok"), ValueType::Base(BaseType::Bool))],
            )],
            [Box::new(move |_: &[FormatRef; 1]| {
                let branches = alts([("a", is_byte(b'a')), ("b", is_byte(b'b'))]);
                if fail_first {
                    if_then_else(expr_not(var("ok")), Format::Fail, branches)
                } else {
                    if_then_else(var("ok"), branches, Format::Fail)
                }
            })],
        );
        assert_eq!(
            module.get_format_type(f.get_level()),
            &union(),
            "fail_first: {fail_first}"
        );
    }
}

/// A numeric cast whose operand's type is not yet known when the cast is inferred (a lambda
/// or pattern variable) leaves the operand's type to the rest of inference, rather than
/// giving it the cast's (`u8` here, not `u16`); and an operand nothing else determines (an
/// `Auto` constant) still takes the cast's (`TypeChecker::apply_cast_defaults`).
#[test]
fn cast_operand_type_comes_from_its_binding() {
    use crate::helper::{
        bind, chain, compute, expr_match, lambda_tuple, left_fold, numeric, repeat, var,
    };
    use crate::numeric::core::{CastOp, Expr as NExpr};
    use crate::numeric::{MachineRep, TypedConst};

    let into_u16 = |name: &'static str| {
        numeric(NExpr::Cast(
            CastOp::arith(MachineRep::U16),
            Box::new(NExpr::NumVar(Label::Borrowed(name))),
        ))
    };
    let u16_type = ValueType::Base(BaseType::U16);
    let bodies: [(&str, Format, ValueType); 3] = [
        (
            "test.lambda_bound",
            chain(
                repeat(Format::ANY_BYTE),
                "bs",
                compute(left_fold(
                    lambda_tuple(["v", "b"], into_u16("b")),
                    Expr::U16(0),
                    u16_type.clone(),
                    var("bs"),
                )),
            ),
            u16_type.clone(),
        ),
        (
            "test.pattern_bound",
            chain(
                Format::ANY_BYTE,
                "x",
                compute(expr_match(var("x"), [(bind("b"), into_u16("b"))])),
            ),
            u16_type.clone(),
        ),
        (
            "test.auto_const",
            compute(numeric(NExpr::Cast(
                CastOp::arith(MachineRep::U8),
                Box::new(NExpr::Const(TypedConst::new_auto(7))),
            ))),
            ValueType::Base(BaseType::U8),
        ),
    ];
    for (name, body, expected) in bodies {
        let mut module = FormatModule::new();
        let [f] = module.define_batch_with_args(
            [(name, vec![])],
            [Box::new(move |_: &[FormatRef; 1]| body.clone())],
        );
        assert_eq!(module.get_format_type(f.get_level()), &expected, "{name}");
        typecheck::TypeChecker::infer_module(&module, &f.call())
            .unwrap_or_else(|e| panic!("{name}: whole-module inference fails: {e:?}"));
    }
}

/// A tuple or record type annotation that contains a union is unified as the whole type,
/// so it is solved even when nothing else constrains the value: here the fold's element
/// type is known only through the accumulator's annotation, since the sequence is empty.
#[test]
fn tuple_record_annotation_with_union_is_solved() {
    use crate::helper::{compute, expr_none, expr_some, lambda_tuple, left_fold, var};
    let union = ValueType::Union(std::collections::BTreeMap::from([(
        Label::Borrowed("A"),
        ValueType::U8,
    )]));
    let annotations = [
        ValueType::Tuple(vec![ValueType::U8, union.clone()]),
        ValueType::Record(vec![
            (Label::Borrowed("a"), ValueType::U8),
            (Label::Borrowed("b"), union),
        ]),
    ];
    for vt in annotations {
        let acc_type = ValueType::Option(Box::new(vt));
        let expected = acc_type.clone();
        let mut module = FormatModule::new();
        let [annotated] = module.define_batch_with_args(
            [("test.annotated", vec![])],
            [Box::new(move |_: &[FormatRef; 1]| {
                compute(left_fold(
                    lambda_tuple(["acc", "x"], expr_some(var("x"))),
                    expr_none(),
                    acc_type,
                    Expr::Seq(vec![]),
                ))
            })],
        );
        assert_eq!(module.get_format_type(annotated.get_level()), &expected);
    }
}

#[test]
fn define_batch_with_args_self_recursive_decodes() {
    let mut module = FormatModule::new();
    let down = define_down(&mut module);

    let prog =
        super::decoder::Compiler::compile_program(&module, &down.call_args(vec![Expr::U8(0)]))
            .unwrap();
    assert!(prog.run(ReadCtxt::new(b"SaSaaZ")).is_ok());
    // Same shape, but the innermost level reads one `'a'` where `n = 2` requires two.
    assert!(prog.run(ReadCtxt::new(b"SaSaZ")).is_err());
}

/// Mutual recursion where only one member takes an argument: `ping` (no parameters) passes
/// `pong` how many `'b'`s to read. `pong` comes first in the batch, so it is not reached
/// through a call while the batch is type-checked.
#[test]
fn define_batch_with_args_mutual_recursion_decodes() {
    use crate::helper::{is_byte, repeat_count, tuple, var};

    let mut module = FormatModule::new();
    let [_pong, ping] = module.define_batch_with_args(
        [
            ("test.pong", vec![(Label::Borrowed("k"), ValueType::U8)]),
            ("test.ping", vec![]),
        ],
        [
            Box::new(|&[_pong, ping]: &[FormatRef; 2]| {
                tuple([repeat_count(var("k"), is_byte(b'b')), ping.call()])
            }),
            Box::new(|&[pong, _ping]: &[FormatRef; 2]| {
                Format::Union(vec![
                    Format::Variant(Label::Borrowed("Z"), Box::new(is_byte(b'Z'))),
                    Format::Variant(
                        Label::Borrowed("A"),
                        Box::new(tuple([is_byte(b'A'), pong.call_args(vec![Expr::U8(2)])])),
                    ),
                ])
            }),
        ],
    );

    let prog = super::decoder::Compiler::compile_program(&module, &ping.call()).unwrap();
    assert!(prog.run(ReadCtxt::new(b"AbbAbbZ")).is_ok());
    assert!(prog.run(ReadCtxt::new(b"AbbAbZ")).is_err());
}

/// A batch member calling itself with an argument of the wrong type is rejected at
/// registration.
#[test]
#[should_panic(expected = "Failed to solve type for test.bad_arg")]
fn define_batch_with_args_rejects_ill_typed_self_call_argument() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let _ = module.define_batch_with_args(
        [("test.bad_arg", vec![(Label::Borrowed("n"), ValueType::U8)])],
        [Box::new(|&[bad]: &[FormatRef; 1]| {
            Format::Union(vec![
                Format::Variant(Label::Borrowed("Z"), Box::new(is_byte(b'Z'))),
                Format::Variant(
                    Label::Borrowed("S"),
                    Box::new(Format::Tuple(vec![
                        is_byte(b'S'),
                        bad.call_args(vec![Expr::Tuple(vec![])]),
                    ])),
                ),
            ])
        })],
    );
}

/// A batch whose first member destructures a value read through a call to a later sibling,
/// whose type registration's first pass does not know yet (`Any`). `pattern` is applied to
/// the sibling's `(u8, u8)` result.
fn define_destructure_of_later_sibling(module: &mut FormatModule, pattern: Pattern) -> FormatRef {
    use crate::helper::{chain, compute, expr_destruct, tuple, var};

    let [first, _pair] = module.define_batch_with(
        ["test.destructure_first", "test.pair"],
        [
            Box::new(move |&[_first, pair]: &[FormatRef; 2]| {
                chain(
                    pair.call(),
                    "p",
                    compute(expr_destruct(var("p"), pattern, var("x"))),
                )
            }),
            Box::new(|_: &[FormatRef; 2]| tuple([Format::ANY_BYTE, Format::ANY_BYTE])),
        ],
    );
    first
}

/// An irrefutable pattern on a value whose type is not known yet on registration's first pass
/// is accepted.
#[test]
fn destructure_of_not_yet_inferred_value_is_accepted() {
    use crate::helper::bind;

    let mut module = FormatModule::new();
    let first = define_destructure_of_later_sibling(
        &mut module,
        Pattern::Tuple(vec![bind("x"), Pattern::Wildcard]),
    );
    assert_eq!(module.get_format_type(first.get_level()), &ValueType::U8);
    let prog = super::decoder::Compiler::compile_program(&module, &first.call()).unwrap();
    assert!(prog.run(ReadCtxt::new(b"ab")).is_ok());
}

/// A refutable pattern on such a value is still rejected at registration, once the batch's
/// types are solved.
#[test]
#[should_panic(expected = "is refutable")]
fn refutable_destructure_of_not_yet_inferred_value_is_rejected() {
    use crate::helper::bind;

    let mut module = FormatModule::new();
    let _ = define_destructure_of_later_sibling(
        &mut module,
        Pattern::Tuple(vec![bind("x"), Pattern::U8(0)]),
    );
}

/// A `FlatMapAccum` body that never returns (typed `Empty`, as a value bound from a `Fail` is)
/// is accepted, as a body typed `Any` is: `Empty` is a bottom type, so it fits the
/// `(accum, [elem])` pair the body must yield.
#[test]
fn flat_map_accum_with_empty_body_is_accepted() {
    use crate::helper::{compute, flat_map_accum, lambda, var};

    let body = flat_map_accum(
        lambda("p", var("dead")),
        Expr::U8(0),
        ValueType::U8,
        Expr::Seq(vec![Expr::U8(1)]),
    );
    let mut module = FormatModule::new();
    module.define_format(
        "test.flat_map_accum_empty_body",
        Format::LetFormat(
            Box::new(Format::Fail),
            Label::Borrowed("dead"),
            Box::new(compute(body)),
        ),
    );
}

/// A `Bits` directly inside another `Bits` is rejected at registration (the interpreter
/// cannot enter bit mode while already in it).
#[test]
#[should_panic(expected = "nested `Bits`")]
fn nested_bits_is_rejected() {
    let mut module = FormatModule::new();
    let inner = Format::Bits(Box::new(Format::ANY_BYTE));
    module.define_format("test.nested_bits", Format::Bits(Box::new(inner)));
}

/// `Compiler::compile_one` skips registration, so it rejects a nested `Bits` itself rather than
/// leaving the interpreter to panic on entering bit mode a second time.
#[test]
fn nested_bits_is_rejected_by_compile_one() {
    let inner = Format::Bits(Box::new(Format::ANY_BYTE));
    let err = super::decoder::Compiler::compile_one(&Format::Bits(Box::new(inner)))
        .expect_err("nested `Bits` should not compile");
    assert!(err.to_string().contains("nested `Bits`"), "{err}");
}

/// As above, where the inner `Bits` is in a level the outer `Bits` calls.
#[test]
#[should_panic(expected = "nested `Bits`")]
fn nested_bits_through_call_is_rejected() {
    let mut module = FormatModule::new();
    let inner = module.define_format("test.inner_bits", Format::Bits(Box::new(Format::ANY_BYTE)));
    module.define_format("test.outer_bits", Format::Bits(Box::new(inner.call())));
}

/// As above, where the inner `Bits` is in a sibling of the same recursive batch, not yet
/// inferred when the outer one is reached.
#[test]
#[should_panic(expected = "nested `Bits`")]
fn nested_bits_through_batch_sibling_is_rejected() {
    let mut module = FormatModule::new();
    let _ = module.define_batch_with(
        ["test.outer_bits", "test.inner_bits"],
        [
            Box::new(|&[_outer, inner]: &[FormatRef; 2]| Format::Bits(Box::new(inner.call()))),
            Box::new(|_: &[FormatRef; 2]| Format::Bits(Box::new(Format::ANY_BYTE))),
        ],
    );
}

/// `DecodeBytes` parses a fresh byte stream, so a `Bits` under it inside another `Bits` is
/// not nested, and decodes.
#[test]
fn bits_under_decode_bytes_inside_bits_is_accepted() {
    use crate::helper::{chain, decode_bytes, repeat_count, var};

    let mut module = FormatModule::new();
    let inner = Format::Bits(Box::new(Format::ANY_BYTE));
    let f = module.define_format(
        "test.bits_decode_bits",
        Format::Bits(Box::new(chain(
            repeat_count(Expr::U8(8), Format::ANY_BYTE),
            "bs",
            decode_bytes(var("bs"), inner),
        ))),
    );
    let prog = super::decoder::Compiler::compile_program(&module, &f.call()).unwrap();
    assert!(prog.run(ReadCtxt::new(&[0xFF])).is_ok());
}

/// A view bound inside a `Bits` is in bit mode, so a `Bits` parsed from it under
/// `ParseFromView` is nested, and is rejected at registration.
#[test]
#[should_panic(expected = "nested `Bits`")]
fn bits_under_parse_from_view_inside_bits_is_rejected() {
    let mut module = FormatModule::new();
    module.define_format(
        "test.bits_view_bits",
        Format::Bits(Box::new(Format::LetView(
            Label::Borrowed("v"),
            Box::new(Format::ParseFromView(
                ViewExpr::var("v"),
                Box::new(Format::Bits(Box::new(Format::ANY_BYTE))),
            )),
        ))),
    );
}

/// Which mode a view is in is not tracked, so a `Bits` under `ParseFromView` inside a `Bits` is
/// rejected even when the view was taken in byte mode, outside the outer `Bits`, and so would
/// parse. This pins that limitation (see `Format::reaches_bits`).
#[test]
#[should_panic(expected = "nested `Bits`")]
fn bits_under_parse_from_byte_view_inside_bits_is_rejected() {
    let mut module = FormatModule::new();
    module.define_format(
        "test.byte_view_bits",
        Format::LetView(
            Label::Borrowed("v"),
            Box::new(Format::Bits(Box::new(Format::ParseFromView(
                ViewExpr::var("v"),
                Box::new(Format::Bits(Box::new(Format::ANY_BYTE))),
            )))),
        ),
    );
}

/// Huffman's lengths and values pass `Empty`, both as the whole type and as the element type,
/// like every other check in registration's type inference: a value of type `Empty` is never
/// produced, so the check holds vacuously.
#[test]
fn huffman_accepts_empty_lengths_and_values() {
    use crate::helper::{repeat_count, var};

    let mut module = FormatModule::new();
    let dead = |label: &'static str, body: Format| {
        Format::LetFormat(
            Box::new(Format::Fail),
            Label::Borrowed(label),
            Box::new(body),
        )
    };
    let dead_seq = |label: &'static str, body: Format| {
        Format::LetFormat(
            Box::new(repeat_count(Expr::U8(1), Format::Fail)),
            Label::Borrowed(label),
            Box::new(body),
        )
    };
    // lengths of type `Empty`, values of type `Seq(Empty)`
    let f = dead(
        "lens",
        dead_seq(
            "vals",
            Format::Dynamic(
                Label::Borrowed("h"),
                DynFormat::Huffman(Box::new(var("lens")), Some(Box::new(var("vals")))),
                Box::new(Format::Apply(Label::Borrowed("h"))),
            ),
        ),
    );
    module.define_format("test.huffman_empty", f);
}

/// Reading past the end of a `Slice` is reported as a slice overrun by both interpreters
/// (`Program::run` and `Program::run_with_loc`).
#[test]
fn slice_overrun_reports_slice_buffer_in_both_interpreters() {
    use crate::helper::repeat_count;

    let mut module = FormatModule::new();
    let f = module.define_format(
        "test.slice_overrun",
        Format::Slice(
            Box::new(Expr::U8(4)),
            Box::new(repeat_count(Expr::U8(5), Format::ANY_BYTE)),
        ),
    );
    let prog = super::decoder::Compiler::compile_program(&module, &f.call()).unwrap();
    let input = [0u8; 8];
    let errs = [
        format!("{:?}", prog.run(ReadCtxt::new(&input)).unwrap_err()),
        format!(
            "{:?}",
            prog.run_with_loc(ReadCtxt::new(&input)).unwrap_err()
        ),
    ];
    for err in errs {
        assert!(err.contains("buffer_kind: Slice"), "{err}");
    }
}

/// Batch registration's own inference types a member's references to itself (and to later
/// siblings) as the `ValueType::Any` placeholder, which `ValueType::unify` accepts, so it lets
/// a comparison of peano's recursive field against a `u8` through; the interpreter panics on
/// that comparison while decoding (`cannot apply int-rel Eq`). Either registration must reject
/// the format, or decoding must fail without panicking.
#[test]
fn ill_typed_use_of_recursive_field_is_rejected_or_decodes_without_panic() {
    use crate::helper::{expr_eq, is_byte, var, where_lambda};
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let body = Format::Union(vec![
        Format::Variant(Label::Borrowed("Z"), Box::new(is_byte(b'Z'))),
        Format::Variant(
            Label::Borrowed("S"),
            Box::new(Format::Tuple(vec![
                is_byte(b'S'),
                where_lambda(Format::RecVar(0), "x", expr_eq(var("x"), Expr::U8(0))),
            ])),
        ),
    ]);
    let mut module = FormatModule::new();
    let Ok(refs) = catch_unwind(AssertUnwindSafe(|| {
        module.define_batch_recvar(vec![("test.peano_ill_typed", body)])
    })) else {
        return; // rejected at registration
    };
    let Ok(prog) = super::decoder::Compiler::compile_program(&module, &refs[0].call()) else {
        return; // rejected at compile time
    };
    let decoded = catch_unwind(AssertUnwindSafe(|| {
        let _ = prog.run(ReadCtxt::new(b"SZ"));
    }));
    assert!(
        decoded.is_ok(),
        "an ill-typed use of a recursive field passed registration and panicked while decoding"
    );
}

/// `tree := 'L' | 'N' ~ tree* ~ 'E'`, registered as a batch.
fn register_tree(module: &mut FormatModule) -> FormatRef {
    use crate::helper::{is_byte, repeat};

    let tree = Format::Union(vec![
        Format::Variant(Label::Borrowed("Leaf"), Box::new(is_byte(b'L'))),
        Format::Variant(
            Label::Borrowed("Node"),
            Box::new(Format::Tuple(vec![
                is_byte(b'N'),
                repeat(Format::RecVar(0)),
                is_byte(b'E'),
            ])),
        ),
    ]);
    module.define_batch_recvar(vec![("test.tree", tree)])[0]
}

/// `t := 'a' | 'a' ~ 'b' | 'N' ~ t* ~ 'E'`, registered as a batch: whether an `'a'` is
/// followed by a `'b'` that belongs to it can only be told from the byte after it, which for a
/// nested `t` lies in that call's continuation.
fn register_continuation_dependent_tree(module: &mut FormatModule) -> FormatRef {
    use crate::helper::{is_byte, repeat};

    let t = Format::Union(vec![
        Format::Variant(Label::Borrowed("A"), Box::new(is_byte(b'a'))),
        Format::Variant(
            Label::Borrowed("AB"),
            Box::new(Format::Tuple(vec![is_byte(b'a'), is_byte(b'b')])),
        ),
        Format::Variant(
            Label::Borrowed("Node"),
            Box::new(Format::Tuple(vec![
                is_byte(b'N'),
                repeat(Format::RecVar(0)),
                is_byte(b'E'),
            ])),
        ),
    ]);
    module.define_batch_recvar(vec![("test.cont_tree", t)])[0]
}

/// `tree` settles every choice before reaching its own continuation (`'L'`/`'N'` against `'E'`),
/// even though it contains a `Repeat`; `'a' | 'a' ~ 'b'` cannot settle whether to read the
/// `'b'` without looking past itself.
#[test]
fn next_dependence_is_decided_by_reachable_lookahead() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let tree = register_tree(&mut module);
    let a_or_ab = module.define_format(
        "test.a_or_ab",
        Format::Union(vec![
            Format::Variant(Label::Borrowed("A"), Box::new(is_byte(b'a'))),
            Format::Variant(
                Label::Borrowed("AB"),
                Box::new(Format::Tuple(vec![is_byte(b'a'), is_byte(b'b')])),
            ),
        ]),
    );
    let cont_tree = register_continuation_dependent_tree(&mut module);
    let mut dependence = NextDependence::default();
    assert!(!dependence.level_depends_on_next(&module, tree.get_level()));
    assert!(dependence.level_depends_on_next(&module, a_or_ab.get_level()));
    assert!(dependence.level_depends_on_next(&module, cont_tree.get_level()));
}

/// Compiling a recursive level once per distinct continuation of its calls never ends when
/// each nested call extends that continuation (as `tree*` inside `tree` does), unless the
/// level is found not to depend on its continuation.
#[test]
fn interpreter_compiles_and_decodes_repeat_of_recursive_item() {
    let mut module = FormatModule::new();
    let tree = register_tree(&mut module);
    let prog = super::decoder::Compiler::compile_program(&module, &tree.call()).unwrap();
    assert!(prog.run(ReadCtxt::new(b"NLNLEE")).is_ok());
    assert!(prog.run(ReadCtxt::new(b"NLNLE")).is_err());
}

/// A recursive level that does depend on its continuation is compiled once per distinct
/// continuation, truncated to `MATCH_TREE_MAX_DEPTH` bytes, which bounds how many there are.
#[test]
fn continuation_dependent_recursion_compiles_to_bounded_decoders() {
    let mut module = FormatModule::new();
    let t = register_continuation_dependent_tree(&mut module);
    let prog = super::decoder::Compiler::compile_program(&module, &t.call()).unwrap();
    assert!(prog.decoders.len() <= 2 * MATCH_TREE_MAX_DEPTH);
    for (input, inner) in [(&b"NaNabEE"[..], "\"AB\""), (b"NabNaEE", "\"A\"")] {
        let (value, _) = prog.run(ReadCtxt::new(input)).unwrap();
        assert!(format!("{value:?}").contains(inner), "{value:?}");
    }
}

/// `value := 'n' ws | open ws value* close ws | ...`, with `ws := ' '*` and one bracketed
/// alternative per entry of `brackets` (its variant name, opening byte and closing byte):
/// whitespace-separated tokens nested inside brackets. With [`SPACED_BRACKETS`] it is
/// `value := 'n' ws | '[' ws value* ']' ws | '(' ws value* ')' ws`, shaped like PDF's arrays
/// and dictionaries.
fn register_spaced_brackets(
    module: &mut FormatModule,
    brackets: &[(&'static str, u8, u8)],
) -> FormatRef {
    register_spaced_brackets_with_atom(module, crate::helper::is_byte(b'n'), brackets)
}

/// [`register_spaced_brackets`] with `atom` in place of `'n'`.
fn register_spaced_brackets_with_atom(
    module: &mut FormatModule,
    atom: Format,
    brackets: &[(&'static str, u8, u8)],
) -> FormatRef {
    use crate::helper::{is_byte, repeat};

    let ws = || repeat(is_byte(b' '));
    let bracketed = |open: u8, close: u8| {
        Format::Tuple(vec![
            is_byte(open),
            ws(),
            repeat(Format::RecVar(0)),
            is_byte(close),
            ws(),
        ])
    };
    let mut branches = vec![Format::Variant(
        Label::Borrowed("Atom"),
        Box::new(Format::Tuple(vec![atom, ws()])),
    )];
    for &(name, open, close) in brackets {
        branches.push(Format::Variant(
            Label::Borrowed(name),
            Box::new(bracketed(open, close)),
        ));
    }
    let value = Format::Union(branches);
    module.define_batch_recvar(vec![("test.spaced_brackets", value)])[0]
}

/// Two kinds of bracket for [`register_spaced_brackets`].
const SPACED_BRACKETS: &[(&str, u8, u8)] = &[("List", b'[', b']'), ("Group", b'(', b')')];

/// Each trailing `ws` decides whether to read another space by looking one byte past itself,
/// into its continuation, so `value` depends on its continuation. The nested calls' continuations
/// differ by which brackets enclose them; truncating each to [`MATCH_TREE_MAX_DEPTH`] bytes
/// still leaves exponentially many in the nesting depth, whereas truncating to the lookahead
/// `value` actually uses leaves a handful.
#[test]
fn continuation_dependent_recursion_truncates_to_lookahead_used() {
    let mut module = FormatModule::new();
    let value = register_spaced_brackets(&mut module, SPACED_BRACKETS);
    let prog = super::decoder::Compiler::compile_program(&module, &value.call()).unwrap();
    assert!(
        prog.decoders.len() <= 32,
        "{} decoders",
        prog.decoders.len()
    );
    assert!(prog.run(ReadCtxt::new(b"[ ( n [n] ) n ]  ")).is_ok());
    assert!(prog.run(ReadCtxt::new(b"[ ( n ] )")).is_err());
}

/// Three kinds of bracket for [`register_spaced_brackets_with_atom`].
const THREE_BRACKETS: &[(&str, u8, u8)] = &[
    ("List", b'[', b']'),
    ("Group", b'(', b')'),
    ("Dict", b'{', b'}'),
];

/// `'n'` followed by one to three octal digits, read greedily as PDF's octal string escapes
/// are: the two- and one-digit branches only match where no longer run of digits does.
/// Telling the branches apart reads up to three bytes past the atom's first digit, so past
/// a short run of digits it reads into the atom's continuation.
fn greedy_octal_atom() -> Format {
    use crate::helper::{byte_in, excluding, is_byte, monad_seq, repeat_count, union};

    let digits = |n: u32| repeat_count(Expr::U32(n), byte_in(b'0'..=b'7'));
    let octal = union([
        digits(3),
        excluding(digits(3), digits(2)),
        excluding(digits(2), digits(1)),
    ]);
    monad_seq(is_byte(b'n'), monad_seq(octal, Format::EMPTY))
}

/// Each lookahead analysis inside a recursive level is run a bounded number of times.
///
/// Inside the bracket batch, nearly every result depends on an assumption about a call still
/// being analysed further out. Each `lookahead_budget` tries several cuts of its
/// continuation, each a separate key, so if such results are not kept, the number of analyses
/// multiplies with every level of nesting the analysis passes through. The bound here is a
/// small multiple of the number of distinct `(level, key)` pairs analysed, which allows for a
/// few passes over each to reach a fixed point.
#[test]
fn lookahead_analyses_in_recursion_are_bounded() {
    let mut module = FormatModule::new();
    let value =
        register_spaced_brackets_with_atom(&mut module, greedy_octal_atom(), THREE_BRACKETS);
    let (prog, analyses, distinct) = lookahead_analyses::count(|| {
        super::decoder::Compiler::compile_program(&module, &value.call()).unwrap()
    });
    assert!(
        analyses <= 4 * distinct,
        "{analyses} analyses of {distinct} distinct (level, key) pairs"
    );
    assert!(
        prog.run(ReadCtxt::new(b"[ n1 ( n12 { n123 n4 } ) ]"))
            .is_ok()
    );
    assert!(prog.run(ReadCtxt::new(b"[ n1234 ]")).is_err());
}

/// Asserts that programs `p` and `q` decode alike, naming them `what` on failure.
///
/// Both are walked in step from their entry points (index 0): each pair of decoders reached
/// together must have equal types and be equal apart from which decoders they call, and the
/// decoders they call are then compared pairwise in turn. Neither how the decoders are
/// numbered, nor a recursive level coming out as a cycle of a different length in each
/// program, makes a difference, just as neither does to the interpreter.
fn assert_decode_alike<D, T>(what: &str, p: &[(D, T)], q: &[(D, T)])
where
    D: super::decoder::CallIndices + Clone + PartialEq + std::fmt::Debug,
    T: PartialEq + std::fmt::Debug,
{
    // `d` with every call index replaced by 0, and the indices it called in order
    let split_calls = |d: &D| {
        let mut d = d.clone();
        let mut callees = Vec::new();
        d.for_each_call_mut(&mut |ix| {
            callees.push(*ix);
            *ix = 0;
        });
        (d, callees)
    };
    let mut seen = std::collections::HashSet::new();
    let mut pending = vec![(0, 0)];
    while let Some((i, j)) = pending.pop() {
        if !seen.insert((i, j)) {
            continue;
        }
        let ((dp, tp), (dq, tq)) = (&p[i], &q[j]);
        assert_eq!(tp, tq, "{what}: types of decoders {i} and {j} differ");
        let (dp, callees_p) = split_calls(dp);
        let (dq, callees_q) = split_calls(dq);
        assert_eq!(dp, dq, "{what}: decoders {i} and {j} differ");
        pending.extend(callees_p.into_iter().zip(callees_q));
    }
}

/// Compiling each call against its continuation cut to what the called level consults gives
/// a program that decodes exactly as one whose calls are cut at [`MATCH_TREE_MAX_DEPTH`]
/// bytes, as the compilers did before, which cannot change what a level decodes.
///
/// The grammars are ones where the two cuts differ but the old one still compiles quickly:
/// recursion through one kind of bracket rather than two, a recursive level that looks into
/// its continuation only through its own alternatives, and non-recursive calls that look
/// two bytes ahead, or through a nullable call.
#[test]
fn cut_continuations_decode_as_uncut() {
    use super::decoder::Compiler;
    use crate::helper::{is_byte, repeat};

    let mut module = FormatModule::new();
    let cont_tree = register_continuation_dependent_tree(&mut module);
    let list = register_spaced_brackets(&mut module, &[("List", b'[', b']')]);
    let ws = module.define_format("test.ws", repeat(is_byte(b' ')));
    let a_or_ab = module.define_format(
        "test.a_or_ab",
        Format::Union(vec![
            Format::Variant(Label::Borrowed("A"), Box::new(is_byte(b'a'))),
            Format::Variant(
                Label::Borrowed("AB"),
                Box::new(Format::Tuple(vec![is_byte(b'a'), is_byte(b'b')])),
            ),
        ]),
    );
    // `a_or_ab` looks through the nullable `ws` into whatever follows the token
    let token = module.define_format("test.token", Format::Tuple(vec![a_or_ab.call(), ws.call()]));
    // the last `a_or_ab` needs both of the bytes after it to tell `a` from `ab`
    let tokens = Format::Tuple(vec![
        token.call(),
        token.call(),
        a_or_ab.call(),
        is_byte(b'b'),
        is_byte(b'd'),
    ]);

    for (what, format) in [
        ("cont_tree", cont_tree.call()),
        ("list", list.call()),
        ("tokens", tokens),
    ] {
        let cut = Compiler::compile_program(&module, &format).unwrap();
        let reference = Compiler::compile_program_cutting_at_max_depth(&module, &format).unwrap();
        assert_decode_alike(what, &cut.decoders, &reference.decoders);
    }
}

#[test]
fn lookahead_into_counts_bytes_read_from_the_trailer() {
    use crate::helper::{byte_seq, is_byte};

    let module = FormatModule::new();
    let a_or_ab = [is_byte(b'a'), byte_seq(b"ab")];
    let measure = |branches: &[Format], trailer_bytes: &[u8]| {
        let fields: Vec<Format> = trailer_bytes.iter().map(|b| is_byte(*b)).collect();
        let trailer = Rc::new(Next::Sequence(
            MaybeTyped::Untyped(&fields[..]),
            Rc::new(Next::Empty),
        ));
        MatchTree::lookahead_into(&module, branches, trailer.clone(), &trailer)
    };
    // settled by the trailer's first byte
    assert_eq!(measure(&a_or_ab, b"c"), 1);
    // the trailer's `b` looks like the second branch's, so its next byte is needed too
    assert_eq!(measure(&a_or_ab, b"bd"), 2);
    // settled before either branch finishes, so the trailer is never reached
    let a_x_or_a_y = [byte_seq(b"ax"), byte_seq(b"ay")];
    assert_eq!(measure(&a_x_or_a_y, b"c"), 0);
    // no lookahead can separate identical branches, so the build fails
    let a_or_a = [is_byte(b'a'), is_byte(b'a')];
    assert_eq!(measure(&a_or_a, b"c"), MATCH_TREE_MAX_DEPTH);
}

#[test]
fn format_lookahead_is_correct() {
    use crate::helper::{byte_seq, is_byte, repeat, tuple, union};

    let module = FormatModule::new();
    let fields = [is_byte(b'c')];
    let trailer = Rc::new(Next::Sequence(
        MaybeTyped::Untyped(&fields[..]),
        Rc::new(Next::Empty),
    ));
    let measure = |format: &Format| {
        NextDependence::default().format_lookahead(&module, format, trailer.clone(), &trailer)
    };
    let a_or_ab = || union([is_byte(b'a'), byte_seq(b"ab")]);
    // the union is last, so what follows it is the trailer
    assert_eq!(measure(&tuple([is_byte(b'x'), a_or_ab()])), 1);
    // `'x'` against `'b'` settles the union before the trailer is reached
    assert_eq!(measure(&tuple([a_or_ab(), is_byte(b'x')])), 0);
    // `'b'` can't settle it, so the first branch's path goes on into the trailer
    assert_eq!(measure(&tuple([a_or_ab(), is_byte(b'b')])), 1);
    // stop-or-continue for a repeat also branches
    assert_eq!(measure(&repeat(is_byte(b' '))), 1);
    // a nullable repeat body can't be compiled, no matter what follows
    assert_eq!(
        measure(&repeat(repeat(is_byte(b' ')))),
        MATCH_TREE_MAX_DEPTH
    );
}

#[test]
fn lookahead_budget_is_correct() {
    use crate::helper::{alts, byte_seq, is_byte};

    fn seq<'a>(fields: &'a [Format], rest: Rc<Next<'a>>) -> Rc<Next<'a>> {
        Rc::new(Next::Sequence(MaybeTyped::Untyped(fields), rest))
    }
    let empty = || Rc::new(Next::Empty);

    let mut module = FormatModule::new();
    let a_or_ab = module
        .define_format(
            "test.a_or_ab",
            alts([("A", is_byte(b'a')), ("AB", byte_seq(b"ab"))]),
        )
        .get_level();
    let tree = register_tree(&mut module).get_level();
    let brackets = register_spaced_brackets(&mut module, SPACED_BRACKETS).get_level();

    let c = [is_byte(b'c')];
    let d = [is_byte(b'd')];
    let bd = [is_byte(b'b'), is_byte(b'd')];
    let mut dep = NextDependence::default();

    // the result is how many bytes of the continuation the level consults
    assert_eq!(dep.lookahead_budget(&module, a_or_ab, &seq(&c, empty())), 1);
    assert_eq!(
        dep.lookahead_budget(&module, a_or_ab, &seq(&bd, empty())),
        2
    );
    // a recursive level: nested calls must not stop this from finishing
    assert_eq!(
        dep.lookahead_budget(&module, brackets, &seq(&c, empty())),
        1
    );

    // a level that never reads what follows it keeps none of it
    let cut = dep.call_continuation(&module, tree, &seq(&c, empty()));
    assert!(matches!(cut.as_ref(), Next::Empty));
    // one that reads a byte of it keeps only that much
    let cut = dep.call_continuation(&module, a_or_ab, &seq(&c, seq(&d, empty())));
    assert_eq!(cut, seq(&c, empty()));
}

/// `peano := 'Z' | 'S' ~ peano`, registered as a batch, for the tests below.
fn register_peano(module: &mut FormatModule) -> FormatRef {
    use crate::helper::is_byte;

    let body = Format::Union(vec![
        Format::Variant(Label::Borrowed("Z"), Box::new(is_byte(b'Z'))),
        Format::Variant(
            Label::Borrowed("S"),
            Box::new(Format::Tuple(vec![is_byte(b'S'), Format::RecVar(0)])),
        ),
    ]);
    module.define_batch_recvar(vec![("test.peano", body)])[0]
}

/// A format registered after a batch, rather than as part of it, can reach a member's
/// recursive field (`S(_, inner)`) and compare it against a `u8`; the interpreter panics on
/// that comparison while decoding (`cannot apply int-rel Eq`). Either registration must reject
/// the format, or decoding must fail without panicking.
#[test]
fn ill_typed_use_of_recursive_field_from_later_registration_is_rejected_or_decodes_without_panic() {
    use crate::helper::{expr_eq, expr_match, var, where_lambda};
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let mut module = FormatModule::new();
    let peano = register_peano(&mut module);
    let user = where_lambda(
        peano.call(),
        "x",
        expr_match(
            var("x"),
            [
                (
                    Pattern::variant(
                        "S",
                        Pattern::Tuple(vec![Pattern::Wildcard, Pattern::binding("inner")]),
                    ),
                    expr_eq(var("inner"), Expr::U8(0)),
                ),
                (Pattern::Wildcard, Expr::Bool(true)),
            ],
        ),
    );
    let Ok(user_ref) = catch_unwind(AssertUnwindSafe(|| {
        module.define_format("test.peano_user", user)
    })) else {
        return; // rejected at registration
    };
    let Ok(prog) = super::decoder::Compiler::compile_program(&module, &user_ref.call()) else {
        return; // rejected at compile time
    };
    let decoded = catch_unwind(AssertUnwindSafe(|| {
        let _ = prog.run(ReadCtxt::new(b"SZ"));
    }));
    assert!(
        decoded.is_ok(),
        "an ill-typed use of a recursive field passed registration and panicked while decoding"
    );
}

/// A batch member's registered type refers back to itself through `ValueType::Rec`, rather
/// than through a placeholder that every later use would unify with.
#[test]
fn rec_batch_member_type_refers_to_itself_through_rec() {
    let mut module = FormatModule::new();
    let peano = register_peano(&mut module);
    let level = peano.get_level();
    assert_eq!(
        module.get_format_type(level),
        &ValueType::Union(BTreeMap::from([
            (Label::Borrowed("Z"), ValueType::U8),
            (
                Label::Borrowed("S"),
                ValueType::Tuple(vec![ValueType::U8, ValueType::Rec(level)]),
            ),
        ]))
    );
}

/// A batch member's registered type follows registration's own conventions rather than the
/// `TypeChecker`'s: an auto-width numeric stays `NumericHole` although the `TypeChecker` has a
/// default width for it, and a union branch that can never be decoded is kept.
#[test]
fn rec_batch_member_type_keeps_registration_conventions() {
    use crate::helper::{compute, is_byte, poly_zero};

    let body = Format::Union(vec![
        Format::Variant(Label::Borrowed("N"), Box::new(compute(poly_zero()))),
        Format::Variant(Label::Borrowed("Dead"), Box::new(Format::Fail)),
        Format::Variant(
            Label::Borrowed("S"),
            Box::new(Format::Tuple(vec![is_byte(b'S'), Format::RecVar(0)])),
        ),
    ]);
    let mut module = FormatModule::new();
    let refs = module.define_batch_recvar(vec![("test.conventions", body)]);
    let level = refs[0].get_level();
    assert_eq!(
        module.get_format_type(level),
        &ValueType::Union(BTreeMap::from([
            (Label::Borrowed("N"), ValueType::NumericHole),
            (Label::Borrowed("Dead"), ValueType::Empty),
            (
                Label::Borrowed("S"),
                ValueType::Tuple(vec![ValueType::U8, ValueType::Rec(level)]),
            ),
        ]))
    );
}

/// The specific gap `check_batch_has_base_case` closes: `F := 'a' F`, with no non-recursive
/// alternative anywhere on its cycle, makes byte progress on every step (unlike
/// `define_batch_recvar_left_recursion_still_rejected_at_compile_time`'s `bad` above), so
/// neither the `MatchTree` cycle guard nor `infer_format_type`'s occurs-check has any reason to
/// reject it - it would otherwise reach `MatchTree`/codegen and recurse at decode time with no
/// depth bound, bounded only by how much input an attacker supplies. Must now be rejected at
/// registration time instead, before a `FormatRef` to it ever escapes into `compile_program` or
/// codegen.
#[test]
#[should_panic(expected = "no reachable base case for: test.no_base_case")]
fn define_batch_recvar_no_base_case_rejected_at_registration() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    // F := 'a' F -- unconditionally, mandatorily self-referential; no branch ever escapes.
    let no_base_case = Format::Tuple(vec![is_byte(b'a'), Format::RecVar(0)]);
    let _ = module.define_batch_recvar(vec![("test.no_base_case", no_base_case)]);
}

/// Mutual-recursion counterpart of the above: two batch members that unconditionally call each
/// other (`a := 'a' b`, `b := 'b' a`) with no non-recursive alternative anywhere on the cycle -
/// confirms the check follows `ItemVar` references across batch members, not just within a
/// single member's own body.
#[test]
#[should_panic(expected = "no reachable base case for: test.mutual_a, test.mutual_b")]
fn define_batch_recvar_mutual_no_base_case_rejected_at_registration() {
    use crate::helper::is_byte;

    let mut module = FormatModule::new();
    let a_body = Format::Tuple(vec![is_byte(b'a'), Format::RecVar(1)]);
    let b_body = Format::Tuple(vec![is_byte(b'b'), Format::RecVar(0)]);
    let _ = module.define_batch_recvar(vec![("test.mutual_a", a_body), ("test.mutual_b", b_body)]);
}

/// Guards a subtle correctness boundary inside `Format::has_reachable_base_case` itself, not
/// just the two `no_base_case` cases above: `Format::Repeat` (zero-or-more) always has an
/// implicit, unconditional base case (choosing zero repetitions), *regardless* of what its
/// inner format is - `match_bounds_recursive`'s `Repeat` arm reports `RecursiveBounds::any()`
/// without even inspecting `inner` at all. Deliberately calls `has_reachable_base_case` directly
/// on a hand-built `Format` against an otherwise-empty `FormatModule` (level `0` is never
/// actually installed) rather than going through `define_batch_recvar` end-to-end: this
/// isolates the exact algorithmic claim (`Repeat` never needs to resolve what's inside it) from
/// `MatchTree`'s own, separate and unrelated inability to disambiguate repetition of a directly
/// self-referential item at decode time - a real but orthogonal limitation, not a regression in
/// this check. If a future change to the `Repeat` arm ever started threading `inner`'s own
/// resolution through instead of unconditionally escaping, this would start failing here (and
/// real recursive-list shapes like a BSON array/document, whose elements can themselves recurse
/// through a `Repeat`, would start spuriously failing to register).
#[test]
fn has_reachable_base_case_repeat_escape_ignores_inner_entirely() {
    use crate::helper::is_byte;

    let module = FormatModule::new();
    let body = Format::Tuple(vec![
        is_byte(b'a'),
        Format::Repeat(Box::new(Format::ItemVar(0, vec![], vec![]))),
    ]);
    assert!(
        body.has_reachable_base_case(&module),
        "a self-reference reached only inside `Repeat` must have a base case, regardless of \
             whether the referenced level itself does"
    );
}

/// The mirror-image check: `Format::Repeat1` (one-or-more) does *not* get `Repeat`'s free pass -
/// it unconditionally requires at least one resolution of its inner format, so wrapping the
/// *only* self-reference in `Repeat1` alone (with nothing else on the cycle) is exactly as
/// mandatorily-infinite as `F := 'a' F` and must still be rejected. This is the case a naive
/// "any `Repeat*` variant has a free escape" simplification would wrongly let through.
#[test]
#[should_panic(expected = "no reachable base case for: test.repeat1_self")]
fn define_batch_recvar_self_recursive_via_repeat1_still_rejected() {
    let mut module = FormatModule::new();
    // F := Repeat1(F) -- one-or-more copies of itself, with no non-recursive alternative.
    let body = Format::Repeat1(Box::new(Format::RecVar(0)));
    let _ = module.define_batch_recvar(vec![("test.repeat1_self", body)]);
}
