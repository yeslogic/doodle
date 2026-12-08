use super::*;
use crate::helper::*;

mod recursion_limit {
    use super::*;
    use crate::FormatRef;

    /// Registers `nat := 'Z' | 'S' nat`, whose every call to itself counts towards the limit.
    fn nat(module: &mut FormatModule) -> FormatRef {
        module.define_batch_recvar(vec![(
            "test.nat",
            alts([
                ("Z", is_byte(b'Z')),
                ("S", tuple([is_byte(b'S'), Format::RecVar(0)])),
            ]),
        )])[0]
    }

    /// Decodes `input` with both interpreters and returns their outcomes, which must agree:
    /// `Ok(())`, or `Err(true)` for a `RecursionLimit` error and `Err(false)` for any other.
    /// Also checks that no decoder is left counted as running afterwards.
    fn run(module: &FormatModule, top: &Format, limit: usize, input: &[u8]) -> Result<(), bool> {
        let mut program = Compiler::compile_program(module, top).unwrap();
        program.set_recursion_limit(limit);
        let plain = program
            .run(ReadCtxt::new(input))
            .map(|_| ())
            .map_err(|err| err.is_recursion_limit());
        assert_eq!(recursion_depth(), 0, "run left recursive decoders counted");
        let with_loc = program
            .run_with_loc(ReadCtxt::new(input))
            .map(|_| ())
            .map_err(|err| err.is_recursion_limit());
        assert_eq!(
            recursion_depth(),
            0,
            "run_with_loc left recursive decoders counted"
        );
        assert_eq!(plain, with_loc, "interpreters disagree");
        plain
    }

    fn s_then_z(n: usize) -> Vec<u8> {
        let mut input = vec![b'S'; n];
        input.push(b'Z');
        input
    }

    /// Each nested call to a recursive level counts once: `S^n Z` makes `n + 1` calls.
    #[test]
    fn counts_nested_calls_to_recursive_levels() {
        let mut module = FormatModule::new();
        let top = nat(&mut module).call();
        assert_eq!(run(&module, &top, 8, &s_then_z(7)), Ok(()));
        assert_eq!(run(&module, &top, 8, &s_then_z(8)), Err(true));
    }

    #[test]
    fn default_limit_is_256() {
        let mut module = FormatModule::new();
        let top = nat(&mut module).call();
        let limit = Compiler::compile_program(&module, &top)
            .unwrap()
            .recursion_limit();
        assert_eq!(limit, 256);
        assert_eq!(run(&module, &top, limit, &s_then_z(255)), Ok(()));
        assert_eq!(run(&module, &top, limit, &s_then_z(256)), Err(true));
    }

    /// `Permit` would otherwise substitute its default.
    #[test]
    fn permit_propagates_it() {
        let mut module = FormatModule::new();
        let nat = nat(&mut module);
        let top = permit(chain(nat.call(), "n", compute(Expr::U8(0))), Expr::U8(1));
        assert_eq!(run(&module, &top, 8, &s_then_z(7)), Ok(()));
        assert_eq!(run(&module, &top, 8, &s_then_z(8)), Err(true));
    }

    /// `PeekNot` would otherwise succeed. Its format is a `Slice` so that its lookahead is
    /// bounded, and fails at the first `'X'` unless the limit is reached first.
    #[test]
    fn peek_not_propagates_it() {
        let mut module = FormatModule::new();
        let nat = nat(&mut module);
        let top = tuple([
            Format::PeekNot(Box::new(slice(Expr::U8(16), nat.call()))),
            repeat(ANY_BYTE),
        ]);
        let s_then_x = |n: usize| {
            let mut input = vec![b'S'; n];
            input.resize(20, b'X');
            input
        };
        assert_eq!(run(&module, &top, 8, &s_then_x(7)), Ok(()));
        assert_eq!(run(&module, &top, 8, &s_then_x(8)), Err(true));
    }

    /// Inside a recursive decoder, a `UnionNondet` propagates the error rather than trying its
    /// next branch, here a `Shallow` branch that would accept the rest of the input.
    #[test]
    fn union_nondet_inside_recursion_propagates_it() {
        let mut module = FormatModule::new();
        let deep = module.define_batch_recvar(vec![(
            "test.deep",
            alts_nondet([
                ("Deep", tuple([is_byte(b'S'), Format::RecVar(0)])),
                ("Shallow", repeat(ANY_BYTE)),
            ]),
        )])[0];
        let top = deep.call();
        assert_eq!(run(&module, &top, 8, &[b'S'; 7]), Ok(()));
        assert_eq!(run(&module, &top, 8, &[b'S'; 20]), Err(true));
    }

    /// Outside any recursive decoder, a `UnionNondet` treats the error like any other and tries
    /// its next branch.
    #[test]
    fn union_nondet_outside_recursion_tries_next_branch() {
        let mut module = FormatModule::new();
        let nat = nat(&mut module);
        let top = alts_nondet([("Nat", nat.call()), ("Rest", repeat(ANY_BYTE))]);
        assert_eq!(run(&module, &top, 8, &s_then_z(8)), Ok(()));
        let program = {
            let mut program = Compiler::compile_program(&module, &top).unwrap();
            program.set_recursion_limit(8);
            program
        };
        let (value, _) = program.run(ReadCtxt::new(&s_then_z(8))).unwrap();
        assert!(
            matches!(value, Value::Branch(1, _)),
            "expected the `Rest` branch, got {value:?}"
        );
    }
}

/// Identical decoders merge into the first of them, and calls are renumbered to match; two
/// decoders that differ only in calling decoders that themselves merge (`3` and `4` below)
/// merge in a later round. The entry point keeps index 0.
#[test]
fn merge_identical_decoders_merges_transitively_and_renumbers_calls() {
    let call = |ix| Decoder::Call(ix, Vec::new(), Vec::new());
    let byte = |b| Decoder::Byte(ByteSet::from([b]));
    let mut decoders = vec![
        (
            Decoder::Tuple(vec![call(3), call(4), call(5)]),
            ValueType::Any,
        ),
        (byte(b'a'), ValueType::U8),
        (byte(b'a'), ValueType::U8),
        (Decoder::Tuple(vec![call(1)]), ValueType::Any),
        (Decoder::Tuple(vec![call(2)]), ValueType::Any),
        (byte(b'b'), ValueType::U8),
    ];
    merge_identical_decoders(&mut decoders);
    assert_eq!(
        decoders,
        vec![
            (
                Decoder::Tuple(vec![call(2), call(2), call(3)]),
                ValueType::Any
            ),
            (byte(b'a'), ValueType::U8),
            (Decoder::Tuple(vec![call(1)]), ValueType::Any),
            (byte(b'b'), ValueType::U8),
        ]
    );
}

/// Test-helper function for decoder tests.
///
/// Given a decoder `d` and input `input`, checks that `d.parse(input)` returns the value `expect`,
/// and that the remaining input after parsing matches `tail`.
fn accepts(d: &Decoder, input: &[u8], tail: &[u8], expect: Value) {
    let program = Program::new();
    let (val, remain) = d
        .parse(
            &program,
            &Scope::Empty,
            ReadStream::from_ctxt(ReadCtxt::new(input)),
        )
        .unwrap()
        .into_inner();
    assert_eq!(val, expect);
    assert_eq!(remain.into_ctxt().remaining(), tail);
}

fn rejects(d: &Decoder, input: &[u8]) {
    let program = Program::new();
    assert!(
        d.parse(
            &program,
            &Scope::Empty,
            ReadStream::from_ctxt(ReadCtxt::new(input))
        )
        .is_err()
    );
}

fn value_some(x: Value) -> Value {
    Value::Option(Some(Box::new(x)))
}

#[test]
fn compile_fail() {
    let f = Format::Fail;
    let d = Compiler::compile_one(&f).unwrap();
    rejects(&d, &[]);
    rejects(&d, &[0x00]);
}

/// A `Format::FailWith` message is reported in the error's display, including from within
/// other formats; a `Format::Fail` reports none.
#[test]
fn fail_with_message_is_reported() {
    let cases = [
        (Format::fail_with("not a stream"), Some("not a stream")),
        (
            Format::Variant(
                Label::Borrowed("v"),
                Box::new(tuple([is_byte(0x00), Format::fail_with("after a zero")])),
            ),
            Some("after a zero"),
        ),
        (Format::Fail, None),
    ];
    for (f, message) in cases {
        let d = Compiler::compile_one(&f).unwrap();
        let program = Program::new();
        let err = d
            .parse(
                &program,
                &Scope::Empty,
                ReadStream::from_ctxt(ReadCtxt::new(&[0x00])),
            )
            .expect_err("must fail");
        let shown = err.to_string();
        match message {
            Some(m) => assert!(
                shown.starts_with(&format!("decode failure ({m}) at")),
                "{shown}"
            ),
            None => assert!(shown.starts_with("decode failure at"), "{shown}"),
        }
    }
}

#[test]
fn compile_empty() {
    let f = Format::EMPTY;
    let d = Compiler::compile_one(&f).unwrap();
    accepts(&d, &[], &[], Value::UNIT);
    accepts(&d, &[0x00], &[0x00], Value::UNIT);
}

#[test]
fn compile_byte_is() {
    let f = is_byte(0x00);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(&d, &[0x00], &[], Value::U8(0));
    accepts(&d, &[0x00, 0xFF], &[0xFF], Value::U8(0));
    rejects(&d, &[0xFF]);
    rejects(&d, &[]);
}

#[test]
fn compile_byte_not() {
    let f = not_byte(0x00);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(&d, &[0xFF], &[], Value::U8(0xFF));
    accepts(&d, &[0xFF, 0x00], &[0x00], Value::U8(0xFF));
    rejects(&d, &[0x00]);
    rejects(&d, &[]);
}

#[test]
fn compile_alt() {
    let f = alts::<&str>([]);
    let d = Compiler::compile_one(&f).unwrap();
    rejects(&d, &[]);
    rejects(&d, &[0x00]);
}

#[test]
fn compile_alt_byte() {
    let f = alts([("a", is_byte(0x00)), ("b", is_byte(0xFF))]);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(
        &d,
        &[0x00],
        &[],
        Value::Branch(0, Box::new(Value::variant("a", Value::U8(0x00)))),
    );
    accepts(
        &d,
        &[0xFF],
        &[],
        Value::Branch(1, Box::new(Value::variant("b", Value::U8(0xFF)))),
    );
    rejects(&d, &[0x11]);
    rejects(&d, &[]);
}

#[test]
fn compile_alt_ambiguous() {
    let f = alts([("a", is_byte(0x00)), ("b", is_byte(0x00))]);
    assert!(Compiler::compile_one(&f).is_err());
}

#[test]
fn compile_alt_slice_byte() {
    let slice_a = slice(Expr::U8(1), is_byte(0x00));
    let slice_b = slice(Expr::U8(1), is_byte(0xFF));
    let f = alts([("a", slice_a), ("b", slice_b)]);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(
        &d,
        &[0x00],
        &[],
        Value::Branch(0, Box::new(Value::variant("a", Value::U8(0x00)))),
    );
    accepts(
        &d,
        &[0xFF],
        &[],
        Value::Branch(1, Box::new(Value::variant("b", Value::U8(0xFF)))),
    );
    rejects(&d, &[0x11]);
    rejects(&d, &[]);
}

#[test]
fn compile_alt_slice_ambiguous1() {
    let slice_a = slice(Expr::U8(1), is_byte(0x00));
    let slice_b = slice(Expr::U8(1), is_byte(0x00));
    let f = alts([("a", slice_a), ("b", slice_b)]);
    assert!(Compiler::compile_one(&f).is_err());
}

#[test]
fn compile_alt_slice_ambiguous2() {
    let tuple_a = Format::Tuple(vec![is_byte(0x00), is_byte(0x00)]);
    let tuple_b = Format::Tuple(vec![is_byte(0x00), is_byte(0xFF)]);
    let slice_a = slice(Expr::U8(1), tuple_a);
    let slice_b = slice(Expr::U8(1), tuple_b);
    let f = alts([("a", slice_a), ("b", slice_b)]);
    assert!(Compiler::compile_one(&f).is_err());
}

#[test]
fn compile_alt_fail() {
    let f = alts([("a", Format::Fail), ("b", Format::Fail)]);
    let d = Compiler::compile_one(&f).unwrap();
    rejects(&d, &[]);
}

#[test]
fn compile_alt_end_of_input() {
    let f = alts([("a", Format::EndOfInput), ("b", Format::EndOfInput)]);
    assert!(Compiler::compile_one(&f).is_err());
}

#[test]
fn compile_alt_empty() {
    let f = alts([("a", Format::EMPTY), ("b", Format::EMPTY)]);
    assert!(Compiler::compile_one(&f).is_err());
}

#[test]
fn compile_alt_fail_end_of_input() {
    let f = alts([("a", Format::Fail), ("b", Format::EndOfInput)]);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(
        &d,
        &[],
        &[],
        Value::Branch(1, Box::new(Value::variant("b", Value::UNIT))),
    );
}

#[test]
fn compile_alt_end_of_input_or_byte() {
    let f = alts([("a", Format::EndOfInput), ("b", is_byte(0x00))]);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(
        &d,
        &[],
        &[],
        Value::Branch(0, Box::new(Value::variant("a", Value::UNIT))),
    );
    accepts(
        &d,
        &[0x00],
        &[],
        Value::Branch(1, Box::new(Value::variant("b", Value::U8(0x00)))),
    );
    accepts(
        &d,
        &[0x00, 0x00],
        &[0x00],
        Value::Branch(1, Box::new(Value::variant("b", Value::U8(0x00)))),
    );
    rejects(&d, &[0x11]);
}

#[test]
fn compile_alt_opt() {
    let f = alts([("a", Format::EMPTY), ("b", is_byte(0x00))]);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(
        &d,
        &[0x00],
        &[],
        Value::Branch(1, Box::new(Value::variant("b", Value::U8(0x00)))),
    );
    accepts(
        &d,
        &[],
        &[],
        Value::Branch(0, Box::new(Value::variant("a", Value::UNIT))),
    );
    accepts(
        &d,
        &[0xFF],
        &[0xFF],
        Value::Branch(0, Box::new(Value::variant("a", Value::UNIT))),
    );
}

#[test]
fn compile_alt_opt_next() {
    let f = Format::Tuple(vec![optional(is_byte(0x00)), is_byte(0xFF)]);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(
        &d,
        &[0x00, 0xFF],
        &[],
        Value::Tuple(vec![
            Value::Branch(0, Box::new(value_some(Value::U8(0)))),
            Value::U8(0xFF),
        ]),
    );
    accepts(
        &d,
        &[0xFF],
        &[],
        Value::Tuple(vec![
            Value::Branch(1, Box::new(Value::Option(None))),
            Value::U8(0xFF),
        ]),
    );
    rejects(&d, &[0x00]);
    rejects(&d, &[]);
}

#[test]
fn compile_alt_opt_opt() {
    let f = Format::Tuple(vec![optional(is_byte(0x00)), optional(is_byte(0xFF))]);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(
        &d,
        &[0x00, 0xFF],
        &[],
        Value::Tuple(vec![
            Value::Branch(0, Box::new(value_some(Value::U8(0)))),
            Value::Branch(0, Box::new(value_some(Value::U8(0xFF)))),
        ]),
    );
    accepts(
        &d,
        &[0x00],
        &[],
        Value::Tuple(vec![
            Value::Branch(0, Box::new(value_some(Value::U8(0)))),
            Value::Branch(1, Box::new(Value::Option(None))),
        ]),
    );
    accepts(
        &d,
        &[0xFF],
        &[],
        Value::Tuple(vec![
            Value::Branch(1, Box::new(Value::Option(None))),
            Value::Branch(0, Box::new(value_some(Value::U8(0xFF)))),
        ]),
    );
    accepts(
        &d,
        &[],
        &[],
        Value::Tuple(vec![
            Value::Branch(1, Box::new(Value::Option(None))),
            Value::Branch(1, Box::new(Value::Option(None))),
        ]),
    );
    accepts(
        &d,
        &[],
        &[],
        Value::Tuple(vec![
            Value::Branch(1, Box::new(Value::Option(None))),
            Value::Branch(1, Box::new(Value::Option(None))),
        ]),
    );
    accepts(
        &d,
        &[0x7F],
        &[0x7F],
        Value::Tuple(vec![
            Value::Branch(1, Box::new(Value::Option(None))),
            Value::Branch(1, Box::new(Value::Option(None))),
        ]),
    );
}

#[test]
fn compile_alt_opt_ambiguous() {
    let f = Format::Tuple(vec![optional(is_byte(0x00)), optional(is_byte(0x00))]);
    assert!(Compiler::compile_one(&f).is_err());
}

#[test]
fn compile_alt_opt_ambiguous_slow() {
    let alt = alts([
        ("0x00", is_byte(0x00)),
        ("0x01", is_byte(0x01)),
        ("0x02", is_byte(0x02)),
        ("0x03", is_byte(0x03)),
        ("0x04", is_byte(0x04)),
        ("0x05", is_byte(0x05)),
        ("0x06", is_byte(0x06)),
        ("0x07", is_byte(0x07)),
    ]);
    let rec = record([
        ("0", alt.clone()),
        ("1", alt.clone()),
        ("2", alt.clone()),
        ("3", alt.clone()),
        ("4", alt.clone()),
        ("5", alt.clone()),
        ("6", alt.clone()),
        ("7", alt.clone()),
    ]);
    let f = alts([("a", rec.clone()), ("b", rec.clone())]);
    assert!(Compiler::compile_one(&f).is_err());
}

#[test]
fn compile_repeat_alt_repeat1_slow() {
    let f = repeat(alts([
        ("a", repeat1(is_byte(0x00))),
        ("b", is_byte(0x01)),
        ("c", is_byte(0x02)),
    ]));
    assert!(Compiler::compile_one(&f).is_err());
}

#[test]
fn compile_repeat() {
    let f = repeat(is_byte(0x00));
    let d = Compiler::compile_one(&f).unwrap();
    accepts(&d, &[], &[], Value::Seq(vec![].into()));
    accepts(&d, &[0xFF], &[0xFF], Value::Seq(vec![].into()));
    accepts(&d, &[0x00], &[], Value::Seq(vec![Value::U8(0x00)].into()));
    accepts(
        &d,
        &[0x00, 0x00],
        &[],
        Value::Seq(vec![Value::U8(0x00), Value::U8(0x00)].into()),
    );
}

#[test]
fn compile_repeat_repeat() {
    let f = repeat(repeat(is_byte(0x00)));
    assert!(Compiler::compile_one(&f).is_err());
}

#[test]
fn compile_cat_repeat() {
    let f = Format::Tuple(vec![repeat(is_byte(0x00)), repeat(is_byte(0xFF))]);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(
        &d,
        &[],
        &[],
        Value::Tuple(vec![Value::Seq(vec![].into()), Value::Seq(vec![].into())]),
    );
    accepts(
        &d,
        &[0x00],
        &[],
        Value::Tuple(vec![
            Value::Seq(vec![Value::U8(0x00)].into()),
            Value::Seq(vec![].into()),
        ]),
    );
    accepts(
        &d,
        &[0xFF],
        &[],
        Value::Tuple(vec![
            Value::Seq(vec![].into()),
            Value::Seq(vec![Value::U8(0xFF)].into()),
        ]),
    );
    accepts(
        &d,
        &[0x00, 0xFF],
        &[],
        Value::Tuple(vec![
            Value::Seq(vec![Value::U8(0x00)].into()),
            Value::Seq(vec![Value::U8(0xFF)].into()),
        ]),
    );
    accepts(
        &d,
        &[0x00, 0xFF, 0x00],
        &[0x00],
        Value::Tuple(vec![
            Value::Seq(vec![Value::U8(0x00)].into()),
            Value::Seq(vec![Value::U8(0xFF)].into()),
        ]),
    );
    accepts(
        &d,
        &[0x7F],
        &[0x7F],
        Value::Tuple(vec![Value::Seq(vec![].into()), Value::Seq(vec![].into())]),
    );
}

#[test]
fn compile_cat_end_of_input() {
    let f = Format::Tuple(vec![is_byte(0x00), Format::EndOfInput]);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(
        &d,
        &[0x00],
        &[],
        Value::Tuple(vec![Value::U8(0x00), Value::UNIT]),
    );
    rejects(&d, &[]);
    rejects(&d, &[0x00, 0x00]);
}

#[test]
fn compile_cat_repeat_end_of_input() {
    let f = Format::Tuple(vec![repeat(is_byte(0x00)), Format::EndOfInput]);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(
        &d,
        &[],
        &[],
        Value::Tuple(vec![Value::Seq(vec![].into()), Value::UNIT]),
    );
    accepts(
        &d,
        &[0x00, 0x00, 0x00],
        &[],
        Value::Tuple(vec![
            Value::Seq(vec![Value::U8(0x00), Value::U8(0x00), Value::U8(0x00)].into()),
            Value::UNIT,
        ]),
    );
    rejects(&d, &[0x00, 0x10]);
}

#[test]
fn compile_cat_repeat_ambiguous() {
    let f = Format::Tuple(vec![repeat(is_byte(0x00)), repeat(is_byte(0x00))]);
    assert!(Compiler::compile_one(&f).is_err());
}

#[test]
fn compile_repeat_fields() {
    let f = record([
        ("first", repeat(is_byte(0x00))),
        ("second", repeat(is_byte(0xFF))),
        ("third", repeat(is_byte(0x7F))),
    ]);
    assert!(Compiler::compile_one(&f).is_ok());
}

#[test]
fn compile_repeat_fields_ambiguous() {
    let f = record([
        ("first", repeat(is_byte(0x00))),
        ("second", repeat(is_byte(0xFF))),
        ("third", repeat(is_byte(0x00))),
    ]);
    assert!(Compiler::compile_one(&f).is_err());
}

#[test]
fn compile_repeat_fields_okay() {
    let f = record([
        ("first", repeat(is_byte(0x00))),
        (
            "second-and-third",
            optional(record([
                (
                    "second",
                    Format::Tuple(vec![is_byte(0xFF), repeat(is_byte(0xFF))]),
                ),
                ("third", repeat(is_byte(0x00))),
            ])),
        ),
    ]);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(
        &d,
        &[],
        &[],
        Value::record([
            ("first", Value::Seq(vec![].into())),
            (
                "second-and-third",
                Value::Branch(1, Box::new(Value::Option(None))),
            ),
        ]),
    );
    accepts(
        &d,
        &[0x00],
        &[],
        Value::record([
            ("first", Value::Seq(vec![Value::U8(0x00)].into())),
            (
                "second-and-third",
                Value::Branch(1, Box::new(Value::Option(None))),
            ),
        ]),
    );
    accepts(
        &d,
        &[0x00, 0xFF],
        &[],
        Value::record([
            ("first", Value::Seq(vec![Value::U8(0x00)].into())),
            (
                "second-and-third",
                Value::Branch(
                    0,
                    Box::new(value_some(Value::record([
                        (
                            "second",
                            Value::Tuple(vec![Value::U8(0xFF), Value::Seq(vec![].into())]),
                        ),
                        ("third", Value::Seq(vec![].into())),
                    ]))),
                ),
            ),
        ]),
    );
    accepts(
        &d,
        &[0x00, 0xFF, 0x00],
        &[],
        Value::record(vec![
            ("first", Value::Seq(vec![Value::U8(0x00)].into())),
            (
                "second-and-third",
                Value::Branch(
                    0,
                    Box::new(value_some(Value::record(vec![
                        (
                            "second",
                            Value::Tuple(vec![Value::U8(0xFF), Value::Seq(vec![].into())]),
                        ),
                        ("third", Value::Seq(vec![Value::U8(0x00)].into())),
                    ]))),
                ),
            ),
        ]),
    );
    accepts(
        &d,
        &[0x00, 0x7F],
        &[0x7F],
        Value::record(vec![
            ("first", Value::Seq(vec![Value::U8(0x00)].into())),
            (
                "second-and-third",
                Value::Branch(1, Box::new(Value::Option(None))),
            ),
        ]),
    );
}

#[test]
fn compile_repeat1() {
    let f = repeat1(is_byte(0x00));
    let d = Compiler::compile_one(&f).unwrap();
    rejects(&d, &[]);
    rejects(&d, &[0xFF]);
    accepts(&d, &[0x00], &[], Value::Seq(vec![Value::U8(0x00)].into()));
    accepts(
        &d,
        &[0x00, 0xFF],
        &[0xFF],
        Value::Seq(vec![Value::U8(0x00)].into()),
    );
    accepts(
        &d,
        &[0x00, 0x00],
        &[],
        Value::Seq(vec![Value::U8(0x00), Value::U8(0x00)].into()),
    );
}

#[test]
fn compile_align1() {
    let f = Format::Tuple(vec![is_byte(0x00), Format::align(1), is_byte(0xFF)]);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(
        &d,
        &[0x00, 0xFF],
        &[],
        Value::Tuple(vec![Value::U8(0x00), Value::UNIT, Value::U8(0xFF)]),
    );
}

#[test]
fn compile_align2() {
    let f = Format::Tuple(vec![is_byte(0x00), Format::align(2), is_byte(0xFF)]);
    let d = Compiler::compile_one(&f).unwrap();
    rejects(&d, &[0x00, 0xFF]);
    rejects(&d, &[0x00, 0x99, 0x99, 0xFF]);
    accepts(
        &d,
        &[0x00, 0x99, 0xFF],
        &[],
        Value::Tuple(vec![Value::U8(0x00), Value::UNIT, Value::U8(0xFF)]),
    );
}

#[test]
#[should_panic(expected = "alignment modulus must be nonzero")]
fn align_zero_panics() {
    // `n` in `Format::Align(n)`/`Decoder::Align(n)` is always a static, format-author-supplied
    // constant (never derived from parsed data), so `Align(0)` is a spec bug rather than a
    // data-reachable failure. `Format::Align`'s inner type is `NonZeroUsize`, so this is now
    // caught at format-construction time (the earliest possible point, before any compile or
    // decode pass even runs), not at decode time - `Format::Align` itself can't be built with
    // a zero modulus except via the validating `Format::align` constructor.
    let _ = Format::align(0);
}

#[test]
fn compile_peek_not() {
    let any_byte = Format::Byte(ByteSet::full());
    let a = Format::Tuple(vec![is_byte(0xFF), is_byte(0xFF)]);
    let peek_not = Format::PeekNot(Box::new(a));
    let f = Format::Tuple(vec![peek_not, any_byte.clone(), any_byte.clone()]);
    let d = Compiler::compile_one(&f).unwrap();
    rejects(&d, &[]);
    rejects(&d, &[0xFF]);
    rejects(&d, &[0xFF, 0xFF]);
    accepts(
        &d,
        &[0x00, 0xFF],
        &[],
        Value::Tuple(vec![Value::Tuple(vec![]), Value::U8(0x00), Value::U8(0xFF)]),
    );
    accepts(
        &d,
        &[0xFF, 0x00],
        &[],
        Value::Tuple(vec![Value::Tuple(vec![]), Value::U8(0xFF), Value::U8(0x00)]),
    );
}

#[test]
fn compile_peek_not_switch() {
    let any_byte = Format::Byte(ByteSet::full());
    let guard = Format::PeekNot(Box::new(Format::Tuple(vec![is_byte(0xFF), is_byte(0xFF)])));
    let a = Format::Tuple(vec![guard, Format::Repeat(Box::new(any_byte.clone()))]);
    let b = Format::Tuple(vec![is_byte(0xFF), is_byte(0xFF)]);
    let f = alts([("a", a), ("b", b)]);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(
        &d,
        &[],
        &[],
        Value::Branch(
            0,
            Box::new(Value::Variant(
                "a".into(),
                Box::new(Value::Tuple(vec![
                    Value::Tuple(vec![]),
                    Value::Seq(vec![].into()),
                ])),
            )),
        ),
    );
    accepts(
        &d,
        &[0xFF],
        &[],
        Value::Branch(
            0,
            Box::new(Value::Variant(
                "a".into(),
                Box::new(Value::Tuple(vec![
                    Value::Tuple(vec![]),
                    Value::Seq(vec![Value::U8(0xFF)].into()),
                ])),
            )),
        ),
    );
    accepts(
        &d,
        &[0x00, 0xFF],
        &[],
        Value::Branch(
            0,
            Box::new(Value::Variant(
                "a".into(),
                Box::new(Value::Tuple(vec![
                    Value::Tuple(vec![]),
                    Value::Seq(vec![Value::U8(0x00), Value::U8(0xFF)].into()),
                ])),
            )),
        ),
    );
    accepts(
        &d,
        &[0xFF, 0x00],
        &[],
        Value::Branch(
            0,
            Box::new(Value::Variant(
                "a".into(),
                Box::new(Value::Tuple(vec![
                    Value::Tuple(vec![]),
                    Value::Seq(vec![Value::U8(0xFF), Value::U8(0x00)].into()),
                ])),
            )),
        ),
    );
    accepts(
        &d,
        &[0xFF, 0xFF],
        &[],
        Value::Branch(
            1,
            Box::new(Value::Variant(
                "b".into(),
                Box::new(Value::Tuple(vec![Value::U8(0xFF), Value::U8(0xFF)])),
            )),
        ),
    );
}

#[test]
fn compile_peek_not_lookahead() {
    let peek_not = Format::PeekNot(Box::new(repeat1(is_byte(0x00))));
    let any_byte = Format::Byte(ByteSet::full());
    let f = Format::Tuple(vec![peek_not, repeat1(any_byte)]);
    assert!(Compiler::compile_one(&f).is_err());
}

#[test]
fn compile_repeat_between() {
    let repeat_between = repeat_between(0, 2, is_byte(0));
    let trailer = is_byte(1);
    let f = Format::Tuple(vec![repeat_between, trailer]);
    assert!(Compiler::compile_one(&f).is_ok());
}

/// Regression test: lookahead for `RepeatBetween` must be evaluated at the current position on each
/// iteration (not the start of the repetition), and short repetitions must be errors rather than panics.
#[test]
fn repeat_between_counts() {
    let f = Format::Tuple(vec![repeat_between(4, 8, is_byte(b'a')), is_byte(b'b')]);
    let d = Compiler::compile_one(&f).unwrap();
    for n in 4..=8 {
        let mut input = vec![b'a'; n];
        input.push(b'b');
        input.push(b'c');
        let expect = Value::Tuple(vec![
            Value::Seq(vec![Value::U8(b'a'); n].into()),
            Value::U8(b'b'),
        ]);
        accepts(&d, &input, b"c", expect);
    }
    for n in [0, 1, 3, 9] {
        let mut input = vec![b'a'; n];
        input.push(b'b');
        rejects(&d, &input);
    }
}

#[test]
#[ignore = "matchtree cannot unify based on disjoint where clauses, only byte-patterns"]
fn compile_where_u16be_eq() {
    let a = where_lambda(u16be(), "x", expr_eq(var("x"), Expr::U16(0x00FF)));
    let b = where_lambda(u16be(), "x", expr_eq(var("x"), Expr::U16(0xFF00)));
    let f = Format::Union(vec![a, b]);
    let d = Compiler::compile_one(&f).unwrap();
    accepts(
        &d,
        &[0x00, 0xFF],
        &[],
        Value::Branch(0, Box::new(Value::U16(0x00FF))),
    );
    accepts(
        &d,
        &[0xFF, 0x00],
        &[],
        Value::Branch(0, Box::new(Value::U16(0xFF00))),
    );
    rejects(&d, &[]);
    rejects(&d, &[0x00]);
    rejects(&d, &[0xFF]);
    rejects(&d, &[0x00, 0x00]);
    rejects(&d, &[0xFF, 0xFF]);
}

#[test]
fn branch_value_record_revamp() {
    let f = Format::record([("inner", Format::Union(vec![is_byte(0), is_byte(1)]))]);
    let d = Compiler::compile_one(&f).unwrap();

    accepts(
        &d,
        &[0x00],
        &[],
        Value::Record(vec![(
            Label::Borrowed("inner"),
            Value::Branch(0, Box::new(Value::U8(0))),
        )]),
    );
}

#[test]
fn permit_valid_parse_expected_value() {
    let f = fmt_some(Format::record([(
        "foo",
        mk_ascii_string(byte_seq(b"hello world")),
    )]));
    let g = permit(f, expr_none());
    let d = Compiler::compile_one(&g).unwrap();

    const DATA: &[u8] = b"hello world";

    let expect = Value::Permit(Ok(Box::new(Value::Option(Some(Box::new(Value::Record(
        vec![(
            Label::Borrowed("foo"),
            Value::Seq(SeqKind::Strict(
                (b"hello world")
                    .into_iter()
                    .map(|b| Value::U8(*b))
                    .collect::<Vec<_>>(),
            )),
        )],
    )))))));
    assert!(!expect.is_fallback());
    accepts(&d, DATA, &[], expect)
}

#[test]
fn permit_invalid_parse_expected_value() {
    let f = fmt_some(Format::record([(
        "foo",
        mk_ascii_string(byte_seq(b"hello world")),
    )]));
    let df = Compiler::compile_one(&f).unwrap();
    let g = permit(f, expr_none());
    let dg = Compiler::compile_one(&g).unwrap();

    let expect = Value::Permit(Err(Some(Box::new(Value::Option(None)))));

    const DATA: &[u8] = b"hello";

    assert!(expect.is_fallback());
    rejects(&df, DATA);
    accepts(&dg, DATA, DATA, expect)
}

/// A pattern matches through wrappers on nested values, not only on the top-level value:
/// each byte of a `repeat` of a union is a `Branch`, and `pattern_bytestring` must still
/// match the sequence, in both interpreters.
#[test]
fn matches_inner_through_nested_branch() {
    let mut module = FormatModule::new();
    let bytes = repeat(union([is_byte(b'a'), is_byte(b'b')]));
    let top = module.define_format(
        "test.nested_branch",
        chain(
            bytes,
            "xs",
            fmt_match(
                var("xs"),
                [
                    (pattern_bytestring(b"ab"), Format::EMPTY),
                    (Pattern::Wildcard, Format::Fail),
                ],
            ),
        ),
    );
    let program = Compiler::compile_program(&module, &top.call()).unwrap();
    for (input, ok) in [(&b"ab"[..], true), (b"ba", false), (b"abb", false)] {
        assert_eq!(program.run(ReadCtxt::new(input)).is_ok(), ok, "{input:?}");
        assert_eq!(
            program.run_with_loc(ReadCtxt::new(input)).is_ok(),
            ok,
            "{input:?} (with loc)"
        );
    }
}

#[test]
fn matches_inner_on_permit_err() {
    let f = permit(
        fmt_some(Format::record([("foo", Format::ANY_BYTE)])),
        expr_none(),
    );
    let g = record([
        ("x", f),
        (
            "is_good",
            fmt_match(
                var("x"),
                [
                    (pat_some(bind("y")), compute(Expr::Bool(true))),
                    (pat_none(), compute(Expr::Bool(false))),
                ],
            ),
        ),
    ]);
    let d = Compiler::compile_one(&g).unwrap();

    const DATA: &[u8] = &[];

    accepts(
        &d,
        DATA,
        DATA,
        Value::Record(vec![
            (
                Label::Borrowed("x"),
                Value::Permit(Err(Some(Box::new(Value::Option(None))))),
            ),
            (
                Label::Borrowed("is_good"),
                Value::Branch(1, Box::new(Value::Bool(false))),
            ),
        ]),
    );
}

#[test]
fn test_negative_number_match() {
    let f = i8();
    let g = chain(
        f,
        "x",
        fmt_match(
            var("x"),
            [
                (
                    Pattern::ZConst(num_bigint::BigInt::from(-1)),
                    compute(Expr::Bool(true)),
                ),
                (Pattern::Wildcard, compute(Expr::Bool(false))),
            ],
        ),
    );
    let d = Compiler::compile_one(&g).unwrap();

    const DATA: &[u8] = &[0xFF];

    accepts(&d, DATA, &[], Value::Branch(0, Box::new(Value::Bool(true))));
}

#[test]
fn test_bits() {
    let byte = 0b1101_0110;
    // pattern is the sequence of bits of `byte`, read from lsb to msb
    let pattern = [0, 1, 1, 0, 1, 0, 1, 1];

    let f = Format::Bits(Box::new(byte_seq(&pattern)));
    let d = Compiler::compile_one(&f).unwrap();
    let input = &[byte];

    accepts(
        &d,
        input,
        &[],
        Value::Seq(SeqKind::Strict(
            pattern.into_iter().map(Value::U8).collect(),
        )),
    );
}

/// Regression test for the `Next`-context bug in `compile_format` for `RepeatCount`
/// (and analogous repeat-like formats).
///
/// The format `(0xAA (0xBB)*)×2  0xCC` is a well-defined, unambiguous language:
/// two "runs" of zero-or-more 0xBB bytes each preceded by 0xAA, then a 0xCC sentinel.
///
/// The inner `Repeat(Byte(0xBB))` must stop when it sees 0xAA (the start of the next
/// outer iteration) as well as when it sees 0xCC (the outer sentinel).  The fix
/// passes `Next::Repeat(a, outer_next)` as the inner `next`, so its MatchTree gains a
/// stop-edge for 0xAA in addition to 0xCC.
#[test]
fn repeat_count_next_context_correct_behaviour() {
    let inner = record([("a", is_byte(0xAA)), ("bs", repeat(is_byte(0xBB)))]);
    let outer = record([
        ("pairs", repeat_count(Expr::U32(2), inner)),
        ("end", is_byte(0xCC)),
    ]);
    let d = Compiler::compile_one(&outer).unwrap();

    let data: &[u8] = &[0xAA, 0xBB, 0xBB, 0xAA, 0xBB, 0xCC];

    let mk_inner = |bs: Vec<Value>| {
        Value::Record(vec![
            (Label::Borrowed("a"), Value::U8(0xAA)),
            (Label::Borrowed("bs"), Value::Seq(SeqKind::Strict(bs))),
        ])
    };
    let expected = Value::Record(vec![
        (
            Label::Borrowed("pairs"),
            Value::Seq(SeqKind::Strict(vec![
                mk_inner(vec![Value::U8(0xBB), Value::U8(0xBB)]),
                mk_inner(vec![Value::U8(0xBB)]),
            ])),
        ),
        (Label::Borrowed("end"), Value::U8(0xCC)),
    ]);

    accepts(&d, data, &[], expected);
}

/// Exercises `FixedReadKind::FixedFormat`: a `ReadArray` whose element-type is a
/// defined format (`point`, a record of two `u16be` fields) rather than a bare `BaseKind`.
/// Covers eligibility validation (`record_fmt::analyze_fixed_shape`, run both by
/// `FormatModule::infer_format_type` and by `Compiler::compile_format`) and the interpreter's
/// inline flattened decode (`decoder::read_fixed_record`).
#[test]
fn read_array_fixed_format() {
    let mut module = FormatModule::new();
    let point = module.define_format("point", record([("x", u16be()), ("y", u16be())]));
    let outer = from_here(read_array(Expr::U8(2), point));
    let d = Compiler::new(&module)
        .compile_format(&outer, Rc::new(Next::Empty))
        .unwrap();

    let mk_point = |x: u16, y: u16| {
        Value::Record(vec![
            (Label::Borrowed("x"), Value::U16(x)),
            (Label::Borrowed("y"), Value::U16(y)),
        ])
    };
    let expected = Value::Seq(SeqKind::Strict(vec![mk_point(1, 2), mk_point(3, 4)]));

    // View-based reads (like `CaptureBytes`) read from a separate `View` established by
    // `from_here`/`LetView`, and never advance the main `input` cursor -- so `tail` is the
    // full, unconsumed original input, not the post-read remainder of the view.
    let data: &[u8] = &[0x00, 0x01, 0x00, 0x02, 0x00, 0x03, 0x00, 0x04];
    accepts(&d, data, data, expected);
    // only 3 bytes available for the second point's 4-byte record -> should fail
    rejects(&d, &[0x00, 0x01, 0x00, 0x02, 0x00, 0x03]);
}

/// An ineligible `FixedFormat` reference (a field with a data-dependent length) must be
/// rejected by `record_fmt::analyze_fixed_shape`, surfacing as a panic at compile-time
/// (mirroring the existing `Format::to_record_format`/`infer_format_type` panic-on-invariant-
/// violation convention) rather than silently producing an incorrect stride.
#[test]
#[should_panic(expected = "is not eligible for FixedFormat ReadArray")]
fn read_array_fixed_format_rejects_dependent_length() {
    let mut module = FormatModule::new();
    let variable = module.define_format(
        "variable",
        record([("len", u8()), ("data", repeat_count(var("len"), u8()))]),
    );
    let outer = from_here(read_array(Expr::U8(1), variable));
    let _ = Compiler::new(&module).compile_format(&outer, Rc::new(Next::Empty));
}

/// A count far larger than the input is an error, rather than memory allocated for as many
/// values up front.
#[test]
fn huge_counts_are_errors() {
    use crate::helper::{
        capture_bytes, from_here, let_view, read_array, repeat_count, u8, vvar, with_view,
    };

    for count in [1 << 32, u64::MAX] {
        let count = || Expr::U64(count);
        for format in [
            repeat_count(count(), u8()),
            let_view("v", with_view(vvar("v"), capture_bytes(count()))),
            from_here(read_array(count(), crate::BaseKind::U16BE)),
        ] {
            let module = FormatModule::new();
            let program = Compiler::compile_program(&module, &format).unwrap();
            let input = || crate::read::ReadCtxt::new(b"abcd");
            assert!(program.run(input()).is_err(), "{format:?}");
            assert!(program.run_with_loc(input()).is_err(), "{format:?}");
        }
    }
}
