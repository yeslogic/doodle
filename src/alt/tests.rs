use super::*;
use crate::TypeScope;
use crate::byte_set::ByteSet;
use crate::helper::{add, compute, poly_zero};
use crate::numeric::core::TypedConst;
use crate::numeric::helper as num;

fn infer_ext(f: Format) -> AResult<ValueTypeExt> {
    FormatModuleExt::new().infer_format_ext_type(&TypeScope::new(), &FormatExt::from(f))
}

/// Mirrors `registration_numeric_acceptance` (lib.rs) for the `_ext` inference: signed operands to native
/// arithmetic/casts/counts/lengths are rejected, Auto (`NumericHole`) is accepted, and pattern/type
/// mismatches are reported as errors rather than panics.
#[test]
fn ext_numeric_acceptance() {
    let i16_one = || Expr::Numeric(Box::new(num::expr_const(TypedConst::from_i16(1))));
    let byte = || Box::new(Format::Byte(ByteSet::full()));

    // R1
    assert!(infer_ext(compute(add(i16_one(), i16_one()))).is_err());
    assert!(infer_ext(compute(add(poly_zero(), Expr::U8(1)))).is_ok());
    assert!(infer_ext(compute(Expr::AsChar(Box::new(i16_one())))).is_err());
    assert!(infer_ext(Format::RepeatCount(Box::new(poly_zero()), byte())).is_ok());
    assert!(infer_ext(Format::RepeatCount(Box::new(i16_one()), byte())).is_err());

    // R5
    assert!(infer_ext(Format::Slice(Box::new(Expr::U64(1)), byte())).is_ok());
    assert!(infer_ext(Format::Slice(Box::new(poly_zero()), byte())).is_ok());
    assert!(infer_ext(Format::Slice(Box::new(i16_one()), byte())).is_err());
    assert!(infer_ext(Format::Slice(Box::new(Expr::Bool(true)), byte())).is_err());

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
    assert!(infer_ext(match_u8(poly_zero())).is_ok());
    assert!(infer_ext(match_u8(Expr::Bool(true))).is_err());
}

/// `SkipTo(f)` yields `(count, value)`, as `infer_format_type` (lib.rs) has it, not `f`'s value.
#[test]
fn ext_skip_to_yields_count_and_value() {
    let f = Format::SkipTo(Box::new(Format::Byte(ByteSet::full())));
    assert_eq!(
        infer_ext(f).unwrap(),
        ValueTypeExt::Tuple(vec![
            ValueTypeExt::NumericHole,
            ValueTypeExt::Base(BaseType::U8)
        ])
    );
}
