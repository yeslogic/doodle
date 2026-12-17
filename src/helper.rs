use std::collections::BTreeSet;

use num_traits::{ToPrimitive, Unsigned, Zero};

pub use crate::KeySearch;
use crate::bounds::Bounds;
use crate::byte_set::ByteSet;
pub use crate::marker::BaseKind;
use crate::validation::{Condition, Severity};
use crate::{
    Arith, BaseType, Expr, FixedReadKind, Format, IntRel, IntoLabel, Label, OwnedRecordFormat,
    Pattern, RecordBuilder, RepeatRange, StyleHint, TypeHint, UnaryOp, ValueType, ViewExpr,
    ViewFormat,
};

use crate::numeric::core::{Bounds as NumBounds, Expr as NumExpr};
use crate::numeric::helper as num;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BitFieldKind {
    /// Bool-typed 1-bit flag value (`0b1 => true, 0b0 => false`)
    FlagBit(&'static str),
    /// Numeric field value with same type as the original parse (`u8` for `bit_fields_u8`, `u16` for `bit_fields_u16`, ...)
    BitsField {
        /// Field-name in the output record
        field_name: &'static str,
        /// Width of the mask, in bits
        bit_width: u8,
    },
    /// Reserved segments for padding or deliberate skipping
    Reserved {
        /// Width of the reserved segment, in bits
        bit_width: u8,
        /// If `true`, check that every bit in the reserved segment is zeroed
        check_zero: bool,
    },
}

impl BitFieldKind {
    pub const fn bit_width(&self) -> u8 {
        match self {
            BitFieldKind::FlagBit(..) => 1,
            BitFieldKind::BitsField { bit_width, .. }
            | BitFieldKind::Reserved { bit_width, .. } => *bit_width,
        }
    }

    pub const fn is_flag(&self) -> bool {
        matches!(self, BitFieldKind::FlagBit(..))
    }

    pub const fn field_name(&self) -> Option<&'static str> {
        match self {
            BitFieldKind::FlagBit(lab) => Some(*lab),
            BitFieldKind::BitsField { field_name, .. } => Some(*field_name),
            BitFieldKind::Reserved { .. } => None,
        }
    }

    pub const fn check_zero(&self) -> bool {
        match self {
            BitFieldKind::Reserved { check_zero, .. } => *check_zero,
            _ => false,
        }
    }
}

/// Selects `nbits` bits starting from the highest unused bit in an 8-bit packed-field value, returning a U8-typed Expr.
///
/// Will panic if `nbits + high_bits_used > 8`.
fn mask_bits_u8(x: Expr, high_bits_used: u8, nbits: u8) -> Expr {
    assert!(
        nbits + high_bits_used <= 8,
        "mask_bits_u8 cannot create mask {nbits} bits out of available {}",
        8 - high_bits_used
    );
    let shift = 8 - high_bits_used - nbits;
    let mask = (1 << nbits) - 1;
    let shifted = if shift == 0 {
        x
    } else {
        shr(x, Expr::U8(shift))
    };
    bit_and(shifted, Expr::U8(mask))
}

/// Selects `nbits` bits starting from the highest unused bit in an 16-bit packed-field value, returning a U16-typed Expr.
///
/// Will panic if `nbits + high_bits_used > 16`.
fn mask_bits_u16(x: Expr, high_bits_used: u8, nbits: u8) -> Expr {
    assert!(
        nbits + high_bits_used <= 16,
        "mask_bits_u16 cannot create mask {nbits} bits out of available {}",
        16 - high_bits_used
    );
    let shift = 16 - (high_bits_used + nbits) as u16;
    let mask = (1u16 << nbits) - 1;
    let shifted = if shift == 0 {
        x
    } else {
        shr(x, Expr::U16(shift))
    };
    bit_and(shifted, Expr::U16(mask))
}

/// Selects `nbits` bits starting from the highest unused bit in an 32-bit packed-field value, returning a U32-typed Expr.
///
/// Will panic if `nbits + high_bits_used > 32`.
fn mask_bits_u32(x: Expr, high_bits_used: u8, nbits: u8) -> Expr {
    assert!(
        nbits + high_bits_used <= 32,
        "mask_bits_u32 cannot create mask {nbits} bits out of available {}",
        32 - high_bits_used
    );
    let shift = 32 - (high_bits_used + nbits) as u32;
    let mask = (1u32 << nbits) - 1;
    let shifted = if shift == 0 {
        x
    } else {
        shr(x, Expr::U32(shift))
    };
    bit_and(shifted, Expr::U32(mask))
}

/// Ergonomic helper for parsing an 8-bit 'packed' value into a multi-field record, which allows
/// per-field specification of how to interpret (and what type to ascribe) each
/// sub-byte sequence.
///
/// The fields in question are implicitly non-overlapping, contiguous, and adjacent, and are read from
/// MSB-to-LSB in the order they are listed in the `bit_fields` array. Each field, in turn, is treated
/// as an MSB-to-LSB masked bit-sequence, with the width, type, and record-semantics of each field described
/// using the [`BitFieldKind`] enum.
///
/// # Panics
///
/// Requires that the total length of all fields is 8 bits, and panics otherwise.
pub fn bit_fields_u8<const N: usize>(bit_fields: [BitFieldKind; N]) -> Format {
    const BINDING_NAME: &str = "_packed_bits";
    #[cfg(debug_assertions)]
    {
        let _len: u8 = bit_fields.iter().map(BitFieldKind::bit_width).sum();
        debug_assert_eq!(
            _len, 8,
            "bad packed-bits field-lengths: total width {_len} of {bit_fields:?} != 8"
        );
    }
    let mut fields = Vec::new();

    // mask value that should yield `0` when `&`-ed with the original u8, used to enforce must-be-zero reserved fields
    // NOTE - currently, we set this value but don't directly use it
    let mut unset_bits_mask: u8 = 0;

    let mut high_bits_used = 0;
    for bit_field in bit_fields.into_iter() {
        let nbits = bit_field.bit_width();
        if let Some(name) = bit_field.field_name() {
            let raw = mask_bits_u8(var(BINDING_NAME), high_bits_used, nbits);
            let field_value = if bit_field.is_flag() {
                is_nonzero_u8(raw) // bool: 1 = true, 0 - false
            } else {
                raw // u8
            };
            fields.push((Label::Borrowed(name), compute(field_value)));
        } else if bit_field.check_zero() {
            unset_bits_mask |= ((1u8 << nbits) - 1) << (8 - (high_bits_used + nbits));
        }
        high_bits_used += nbits;
    }

    // NOTE - only bother using where-lambda if zero_mask is non-vacuous
    let packed = if unset_bits_mask != 0 {
        const PREPACKED: &str = "packed";
        expect_lambda(
            ANY_BYTE,
            PREPACKED,
            expr_eq(
                bit_and(var(PREPACKED), Expr::U8(unset_bits_mask)),
                Expr::U8(0),
            ),
        )
    } else {
        ANY_BYTE
    };

    record_auto(Iterator::chain(
        std::iter::once((Label::Borrowed(BINDING_NAME), packed)),
        fields.into_iter(),
    ))
}

/// Special case of [`bit_fields_u8`] for parsing a pair of 4-bit fields.
///
/// `hi` is the field storing the high 4 bits, and `lo` the low 4 bits.
pub fn u4_pair(hi: &'static str, lo: &'static str) -> Format {
    use BitFieldKind::*;
    bit_fields_u8([
        BitsField {
            field_name: hi,
            bit_width: 4,
        },
        BitsField {
            field_name: lo,
            bit_width: 4,
        },
    ])
}

/// Ergonomic helper for parsing a 16-bit 'packed' value into a multi-field record, which allows
/// per-field specification of how to interpret (and what type to ascribe) each
/// sub-segment of bits.
///
/// The fields in question are implicitly non-overlapping, contiguous, and adjacent, and are read from
/// MSB-to-LSB in the order they are listed in the `bit_fields` array. Each field, in turn, is treated
/// as an MSB-to-LSB masked bit-sequence, with the width, type, and record-semantics of each field described
/// using the [`BitFieldKind`] enum.
///
/// # Panics
///
/// Requires that the total length of all fields is 16 bits, and panics otherwise.
pub fn bit_fields_u16<const N: usize>(bit_fields: [BitFieldKind; N]) -> Format {
    const BINDING_NAME: &str = "_packed_bits";
    #[cfg(debug_assertions)]
    {
        let len: u8 = bit_fields.iter().map(BitFieldKind::bit_width).sum();
        debug_assert_eq!(
            len, 16,
            "bad packed-bits field-lengths: total width {len} of {bit_fields:?} != 16"
        );
    }
    let mut fields = Vec::new();

    // mask value that should yield `0` when `&`-ed with the original u16
    let mut unset_bits_mask: u16 = 0;

    let mut high_bits_used = 0;
    for bit_field in bit_fields.into_iter() {
        let nbits = bit_field.bit_width();
        if let Some(name) = bit_field.field_name() {
            let raw = mask_bits_u16(var(BINDING_NAME), high_bits_used, nbits);
            let field_value = if bit_field.is_flag() {
                is_nonzero_u16(raw)
            } else {
                raw
            };
            fields.push((Label::Borrowed(name), compute(field_value)));
        } else if bit_field.check_zero() {
            unset_bits_mask |= ((1u16 << nbits) - 1) << (16 - (high_bits_used + nbits));
        }
        high_bits_used += nbits;
    }

    let packed = if unset_bits_mask != 0 {
        const PREPACKED: &str = "packed";
        // NOTE - only bother using where-lambda if zero_mask is non-vacuous
        expect_lambda(
            base::u16be(),
            PREPACKED,
            expr_eq(
                bit_and(var(PREPACKED), Expr::U16(unset_bits_mask)),
                Expr::U16(0),
            ),
        )
    } else {
        base::u16be()
    };

    record_auto(Iterator::chain(
        std::iter::once((Label::Borrowed(BINDING_NAME), packed)),
        fields.into_iter(),
    ))
}

/// Ergonomic helper for parsing a 32-bit 'packed' value into a multi-field record, which allows
/// per-field specification of how to interpret (and what type to ascribe) each
/// sub-segment of bits.
///
/// The fields in question are implicitly non-overlapping, contiguous, and adjacent, and are read from
/// MSB-to-LSB in the order they are listed in the `bit_fields` array. Each field, in turn, is treated
/// as an MSB-to-LSB masked bit-sequence, with the width, type, and record-semantics of each field described
/// using the [`BitFieldKind`] enum.
///
/// # Panics
///
/// Requires that the total length of all fields is 32 bits, and panics otherwise.
pub fn bit_fields_u32<const N: usize>(bit_fields: [BitFieldKind; N]) -> Format {
    const BINDING_NAME: &str = "_packed_bits";
    #[cfg(debug_assertions)]
    {
        let len: u8 = bit_fields.iter().map(BitFieldKind::bit_width).sum();
        debug_assert_eq!(
            len, 32,
            "bad packed-bits field-lengths: total width {len} of {bit_fields:?} != 32"
        );
    }
    let mut fields = Vec::new();

    // mask value that should yield `0` when `&`-ed with the original u32
    let mut unset_bits_mask: u32 = 0;

    let mut high_bits_used = 0;
    for bit_field in bit_fields.into_iter() {
        let nbits = bit_field.bit_width();
        if let Some(name) = bit_field.field_name() {
            let raw = mask_bits_u32(var(BINDING_NAME), high_bits_used, nbits);
            let field_value = if bit_field.is_flag() {
                is_nonzero_u32(raw)
            } else {
                raw
            };
            fields.push((Label::Borrowed(name), compute(field_value)));
        } else if bit_field.check_zero() {
            unset_bits_mask |= ((1u32 << nbits) - 1) << (32 - (high_bits_used + nbits));
        }
        high_bits_used += nbits;
    }

    let packed = if unset_bits_mask != 0 {
        const PREPACKED: &str = "packed";
        // NOTE - only bother using where-lambda if zero_mask is non-vacuous
        expect_lambda(
            base::u32be(),
            PREPACKED,
            expr_eq(
                bit_and(var(PREPACKED), Expr::U32(unset_bits_mask)),
                Expr::U32(0),
            ),
        )
    } else {
        base::u32be()
    };

    record_auto(Iterator::chain(
        std::iter::once((Label::Borrowed(BINDING_NAME), packed)),
        fields.into_iter(),
    ))
}

/// Returns an [`Expr`] that refers to a (hopefully) in-scope variable by name.
///
/// # Notes
///
/// This helper function does not itself require the named variable to be in-scope at the site where it is called, but
/// out-of-scope variable references are not sound in the larger context of the program, and will typically result in
/// Error or panic.
pub fn var<Name: IntoLabel>(name: Name) -> Expr {
    Expr::Var(name.into())
}

/// Helper-function for [`Expr::Lambda`].
pub fn lambda<Name: IntoLabel>(name: Name, body: Expr) -> Expr {
    Expr::Lambda(name.into(), Box::new(body))
}

/// Helper-function for [`Expr::Variant`].
pub fn variant<Name: IntoLabel>(name: Name, value: Expr) -> Expr {
    Expr::Variant(name.into(), Box::new(value))
}

/// Helper-function for [`Format::Variant`].
pub fn fmt_variant<Name: IntoLabel>(name: Name, fmt: Format) -> Format {
    Format::Variant(name.into(), Box::new(fmt))
}

/// Helper-function for [`Pattern::Binding`] that can take `&'static str`, `String`, or `Label` parameters.
///
/// # Note
///
/// When used with `_`, will replace with [`Pattern::Wildcard`].
pub fn bind<Name>(name: Name) -> Pattern
where
    Name: IntoLabel + AsRef<str>,
{
    Pattern::binding(name)
}

/// Helper-function for [`Format::Tuple`] that can take any iterable container of [`Format`]s.
pub fn tuple(formats: impl IntoIterator<Item = Format>) -> Format {
    Format::Tuple(formats.into_iter().collect())
}

/// Helper-function for [`Format::Sequence`] that can take any iterable container of [`Format`]s.
pub fn seq(formats: impl IntoIterator<Item = Format>) -> Format {
    Format::Sequence(formats.into_iter().collect())
}

/// Helper-function for [`Expr::Append`].
pub fn append(expr0: Expr, expr1: Expr) -> Expr {
    Expr::Append(Box::new(expr0), Box::new(expr1))
}

/// Balanced tree-merge using `Expr::Append` to concatenate N expressions.
pub fn appends(exprs: impl IntoIterator<Item = Expr>) -> Expr {
    let nodes = exprs.into_iter().collect();
    balance_merge_dft((), move |_| nodes, append, || Expr::NIL)
}

/// Takes `Format(-> T), Format(-> [T])` and returns their mapped concatenation.
pub fn cons(f_x: Format, f_xs: Format) -> Format {
    // Not a `chain`, which would bind its variable inside `f_xs`, shadowing any the caller has
    map(
        Format::Tuple(vec![f_x, f_xs]),
        lambda_tuple(["x", "xs"], append(singleton(var("x")), var("xs"))),
    )
}

/// Takes `Format(-> [T]), Format(-> T)` and returns their mapped concatenation.
pub fn snoc(f_xs: Format, f_x: Format) -> Format {
    // Not a `chain` (see `cons`)
    map(
        Format::Tuple(vec![f_xs, f_x]),
        lambda_tuple(["xs", "x"], append(var("xs"), singleton(var("x")))),
    )
}

/// Sequence composed of the same format processed a constant number of times.
///
/// Suitable as an alternative to `repeat_count` for small, constant counts.
pub fn seq_repeat(count: usize, format: Format) -> Format {
    Format::Sequence(std::iter::repeat_n(format, count).collect())
}

/// Helper-function for [`Format::Match`] that accepts any iterable container `branches` of `(Pattern, Format)` pairs.
pub fn fmt_match(head: Expr, branches: impl IntoIterator<Item = (Pattern, Format)>) -> Format {
    Format::Match(Box::new(head), Vec::from_iter(branches))
}

/// Helper-function for [`Expr::Match`] that accepts any iterable container `branches` of `(Pattern, Expr)` pairs.
pub fn expr_match(head: Expr, branches: impl IntoIterator<Item = (Pattern, Expr)>) -> Expr {
    Expr::Match(Box::new(head), Vec::from_iter(branches))
}

/// Helper-function for [`Format::Match`] where the body of every branch is a
/// [`Format::Variant`].
///
/// Accepts any iterable container of `(Pattern, Name, Format)` tuples, which prescribe
/// a match-case of the shape `Pattern => AnonType::Name(Format)`.
///
/// Used primarily when the native types of the raw branch-bodies would not
/// otherwise agree.
///
/// May also be used to add indicators of provenance to values that might be
/// typed identically but have different semantics and might need to be treated
/// differently based on which branch was taken.
pub fn match_variant<Name: IntoLabel>(
    head: Expr,
    branches: impl IntoIterator<Item = (Pattern, Name, Format)>,
) -> Format {
    Format::Match(
        Box::new(head),
        (branches.into_iter())
            .map(|(pattern, label, format)| {
                (pattern, Format::Variant(label.into(), Box::new(format)))
            })
            .collect(),
    )
}

/// Transfers a hint from the inner format to the wrapped format.
///
/// Takes a closure `wrapper` that embeds the format it is given into a composite format,
/// taking a closure that represents the 'apply a hint' operation to pick the correct node
/// to wrap in a hint to yield the correct tree overall (and avoid double-hinted nodes).
///
/// Only text hints are transferred. The others describe the inner format itself: its structure
/// ([`StyleHint::Record`]), or the number of bytes it reads ([`StyleHint::Common`]).
pub fn transfer_hint(
    inner: Format,
    wrapper: impl FnOnce(Format, Box<dyn FnOnce(Format) -> Format>) -> Format,
) -> Format {
    if let Some(hint) = inner.get_hint()
        && matches!(
            hint,
            StyleHint::AsciiChar | StyleHint::AsciiStr | StyleHint::UTF8Str
        )
    {
        let Ok((hint, fmt)) = inner.extract_hint() else {
            unreachable!()
        };
        wrapper(fmt, Box::new(move |f: Format| f.with_hint(hint)))
    } else {
        wrapper(inner, Box::new(|f| f))
    }
}

/// Helper-function for [`Format::Union`].
///
/// Accepts any iterable container of `Format`s.
///
/// If the branches in question are all `Format::Variant`, use [`alts`] instead.
///
/// If the given branches cannot be deterministically distinguished within a fixed finite lookahead, use [`union_nondet`] instead.
pub fn union(branches: impl IntoIterator<Item = Format>) -> Format {
    Format::Union(Vec::from_iter(branches))
}

/// Helper-function for [`Format::Union`] over branches that are all [`Format::Variant`].
///
/// Accepts any iterable container of tuples `(Name, Format)` for any `Name` that implements [`IntoLabel`].
pub fn alts<Name: IntoLabel>(branches: impl IntoIterator<Item = (Name, Format)>) -> Format {
    Format::Union(
        (branches.into_iter())
            .map(|(label, format)| Format::Variant(label.into(), Box::new(format)))
            .collect(),
    )
}

/// Helper-function for [`Format::UnionNondet`].
///
/// Accepts any iterable container of `Format`s.
///
/// If the branches in question are all `Format::Variant`, use [`alts_nondet`] instead.
///
/// If the given branches can be deterministically distinguished within a fixed finite lookahead, use [`union`] instead.
pub fn union_nondet(branches: impl IntoIterator<Item = Format>) -> Format {
    Format::UnionNondet(Vec::from_iter(branches))
}

/// Helper-function for constructing a [`Format::UnionNondet`] over branches that are all [`Format::Variant`].
///
/// Accepts any iterable container of tuples `(Name, Format)` for any `Name` that implements [`IntoLabel`].
///
/// # Notes
///
/// To be used sparingly, ideally only for the highest-level format definition that covers the full range of known formats.
///
/// If there is a potential overlap in the inputs that would be accepted as two distinct branches, the preferred (ideally, more specific) branch
/// should always appear earlier in the iteration order.
pub fn alts_nondet<Name: IntoLabel>(branches: impl IntoIterator<Item = (Name, Format)>) -> Format {
    Format::UnionNondet(
        (branches.into_iter())
            .map(|(label, format)| Format::Variant(label.into(), Box::new(format)))
            .collect(),
    )
}

/// Helper that takes an iterable container of Record-kinded formats and 'fuses' them, combining their field-parses
/// in natural order into a flat record.
///
/// # Notes
///
/// When providing inputs to this helper, it is the caller's responsibility to ensure that fields in early record-formats are not unintentionally
/// shadowed by later record-formats, and that cross-record references are valid.
pub fn merge_records(records: impl IntoIterator<Item = Format>) -> Format {
    let mut combined = OwnedRecordFormat::default();
    for record in records {
        let mut builder = RecordBuilder::init();
        builder.accum(&record).unwrap();
        let mut record_f: OwnedRecordFormat = builder.finish().into();
        combined.append(&mut record_f);
    }
    combined.into_format()
}

/// Takes a record-format, a field-name within it, and a function that transforms a field-format, and produces
/// a new record-format with the same structure but with the associated field remapped. If there are no fields
/// with the specified name, the original record-format is returned.
pub fn remap_field(name: &str, remap: impl FnOnce(Format) -> Format, format: Format) -> Format {
    // REVIEW - is there a way to perform this operation with mutable references instead of ownership (and would that be a good idea anyway?)
    match format {
        Format::LetFormat(f, ident, inner) => {
            if ident == name {
                Format::LetFormat(Box::new(remap(*f)), ident, inner)
            } else {
                Format::LetFormat(f, ident, Box::new(remap_field(name, remap, *inner)))
            }
        }
        Format::MonadSeq(f0, f1) => Format::MonadSeq(f0, Box::new(remap_field(name, remap, *f1))),
        Format::Hint(StyleHint::Record { old_style }, f) => Format::Hint(
            StyleHint::Record { old_style },
            Box::new(remap_field(name, remap, *f)),
        ),
        // REVIEW - do we miss any cases with this catch-all?
        f => f,
    }
}

/// Helper-function for [`Format::record`] taking any iterable container of
/// `(Name, Format)` pairs, which define each field's name and contents, in order.
///
/// # Notes
///
/// Care should be taken for any structure whose `IntoIterator` implementation
/// does not preserve the order of insertion, as record-like values within
/// binary formats must decode in the same order they were encoded, which must
/// conform to the specification and will typically be invariant for
/// non-self-describing formats.
pub fn record<Name: IntoLabel>(
    fields: impl IntoIterator<Item = (Name, Format), IntoIter: DoubleEndedIterator>,
) -> Format {
    Format::record(fields)
}

/// 'Smart' new-style record constructor that will discard labels starting with `__`,
/// capture labels starting with `_` without forcing in-record persistence (e.g. count-fields for
/// repeat arrays), and capture all other labels with in-record persistence.
///
/// Any label that starts with `#` will be preserved as the verbatim identifier after discarding `#`; this
/// is useful if we actually want to keep fields that start with `_` or `__` as-is.
///
/// # Examples
///
/// ```
/// # use doodle::helper::*;
/// # use doodle::Format;
/// record_auto([
///     ("_foo", Format::ANY_BYTE), // will be captured, but not persisted
///     ("bar", repeat_count(var("_foo"), Format::ANY_BYTE)), // will be captured and persisted
///     ("__baz", Format::ANY_BYTE), // will be discarded without ever being captured
///     ("#_qux", Format::ANY_BYTE), // will be preserved as `_qux`
/// ]); // yields `struct _ { bar: Vec<u8>, _qux: u8 }`
/// ```
pub fn record_auto<Name: IntoLabel + AsRef<str>>(
    fields: impl IntoIterator<Item = (Name, Format), IntoIter: DoubleEndedIterator>,
) -> Format {
    let fields_persist = fields.into_iter().map(|(label, format)| {
        if label.as_ref().starts_with("#") {
            let tmp = label.as_ref().trim_start_matches("#").to_string();
            (Some((Label::Owned(tmp), true)), format)
        } else if label.as_ref().starts_with("__") {
            (None, format)
        } else {
            let is_tmp = label.as_ref().starts_with("_");
            (Some((label.into(), !is_tmp)), format)
        }
    });
    record_ext(fields_persist, false)
}

/// Like `record_auto`, but instead of constructing a record, we are processing a list of preliminary formats for parameters (or side-effects) in order to
/// parse the final `format`.
///
/// In cases where the only persisted field of `record_auto` would be the last, but we don't actually want a record, we can use `pseudo_record` instead.
pub fn pseudo_record<Name: IntoLabel + AsRef<str>>(
    prelim: impl IntoIterator<Item = (Name, Format), IntoIter: DoubleEndedIterator>,
    format: Format,
) -> Format {
    let prelim = prelim.into_iter().map(|(label, format)| {
        if label.as_ref().starts_with("#") {
            let tmp = label.as_ref().trim_start_matches("#").to_string();
            (Some(Label::Owned(tmp)), format)
        } else if label.as_ref().starts_with("__") {
            (None, format)
        } else {
            (Some(label.into()), format)
        }
    });
    Format::chaining(prelim, format)
}

/// Bespoke record-constructor for new-style `Format`-level records.
///
/// Instead of a simple label, each format is given a synthetic marker for the field-capture
/// semantics corresponding to said format.
///
/// - `None` is to be used for non-fields that should be parsed but ignored (e.g. padding, alignment, leftover bytes).
/// - `Some((label, true))` will capture the field as `label` and persist it within the record under the same name and in the natural order-of-definition.
/// - `Some((label, false))` will capture the field as `label` but only for use in dependent formats in later fields, and it will not appear in the final record.
pub fn record_ext<Name: IntoLabel>(
    fields_persist: impl IntoIterator<
        Item = (Option<(Name, bool)>, Format),
        IntoIter: DoubleEndedIterator,
    >,
    specialize_singletons: bool,
) -> Format {
    let mut rev_fields = fields_persist
        .into_iter()
        .rev()
        .collect::<Vec<(Option<(Name, bool)>, Format)>>();
    let n_persist = rev_fields
        .iter()
        .filter(|(l, _)| l.as_ref().is_some_and(|(_, is_persist)| *is_persist))
        .count();
    if n_persist == 1 && specialize_singletons {
        // The kept field's value is returned through a `Format::Compute`, which hides its format,
        // so any hint on that field is moved to the record as a whole.
        let field = rev_fields
            .iter()
            .position(|(l, _)| l.as_ref().is_some_and(|(_, is_persist)| *is_persist))
            .expect("singleton record has no persisted field");
        let format = std::mem::replace(&mut rev_fields[field].1, Format::EMPTY);
        transfer_hint(format, |format, with_hint| {
            rev_fields[field].1 = format;
            with_hint(Format::__chain_record_mono(None, &mut rev_fields))
        })
    } else {
        let accum = Vec::with_capacity(rev_fields.len());
        Format::Hint(
            StyleHint::Record { old_style: false },
            Box::new(Format::__chain_record(accum, &mut rev_fields)),
        )
    }
}

/// Helper function that encloses a Format in an 'optional' context,
/// parsing it only if it its characteristic byte-pattern is detected,
/// and otherwise as a no-op parse.
///
/// Uses the in-model `Option` layer to avoid constructing a duplicate
/// version of `Option`.
pub fn optional(format: Format) -> Format {
    Format::Union([fmt_some(format), fmt_none()].to_vec())
}

/// Helper-function for [`Format::Repeat`].
pub fn repeat(format: Format) -> Format {
    Format::Repeat(Box::new(format))
}

/// Helper-function for [`Format::Repeat1`].
pub fn repeat1(format: Format) -> Format {
    Format::Repeat1(Box::new(format))
}

/// Helper-function for [`Format::RepeatCount`].
pub fn repeat_count(len: Expr, format: Format) -> Format {
    Format::RepeatCount(Box::new(len), Box::new(format))
}

/// Helper-function for [`Format::RepeatBetween`].
///
/// Repeats `format` at least `min` and at most `max` times (inclusive).
///
/// # Panics
///
/// Panics if `min > max`. Use [`RepeatRange::new`] directly to handle that case without panicking.
///
/// # Notes
///
/// If `min` is equal to `max`, prefer [`repeat_count`].
///
/// The bounds are constants rather than `Expr`s, so that `MatchTree` construction can compute
/// exact lookahead patterns for the repetition. This is not an inherent requirement of the primitive,
/// but rather an imposed limitation of the implementation designed to keep the logic simple.
pub fn repeat_between(min: u32, max: u32, format: Format) -> Format {
    let Some(range) = RepeatRange::new(min, max) else {
        panic!("repeat_between: min ({min}) exceeds max ({max})")
    };
    Format::RepeatBetween(range, Box::new(format))
}

/// Helper-function for [`Format::RepeatUntilLast`].
///
/// Creates a repetition that will consume `format` repeatedly, stopping after (specifically not 'just before')
/// the first element for which `cond` evaluates to `true` when called with said element as its sole argument.
///
/// # Notes
///
/// By virtue of its definition, the repetition will always contain at least one element.
pub fn repeat_until_last(predicate: Expr, format: Format) -> Format {
    Format::RepeatUntilLast(Box::new(predicate), Box::new(format))
}

/// Helper-function for [`Format::RepeatUntilSeq`].
///
/// Creates a repetition that will consume `format` repeatedly, stopping after (specifically not 'just before')
/// `cond` evaluates to `true` when called with the entire sequence thus-far as its sole argument.
///
/// # Notes
///
/// If `cond` evaluates is true when called with the empty sequence, will always yield an empty repetition.
///
/// If the condition being evaluated is a bounds-check that the length of the sequence falls between some `N` and `M`, use [`repeat_between`] instead.
///
/// If the condition being evaluated only ever returns true based on a predicate over the final element of the sequence, use [`repeat_until_last`] instead.
pub fn repeat_until_seq(predicate: Expr, format: Format) -> Format {
    Format::RepeatUntilSeq(Box::new(predicate), Box::new(format))
}

/// Helper-function for alternating between two formats based on a boolean predicate.
///
/// If `cond` evaluates to `true`, will decode as `format_true`, otherwise as `format_false`.
///
/// # Notes
///
/// Implicitly requires that the two formats have the same value-type.
///
/// If the two formats have different value-types, or if knowledge of the chosen branch is needed, use [`if_then_else_variant`] instead.
pub fn if_then_else(cond: Expr, format_true: Format, format_false: Format) -> Format {
    Format::Match(
        Box::new(cond),
        vec![
            (Pattern::Bool(true), format_true),
            (Pattern::Bool(false), format_false),
        ],
    )
}

/// Helper function for branching between two formats based on a boolean predicate, even when the two formats have different value-types.
///
/// Takes two pairs consisting of a variant name and its inner format, the first applying to the case where the condition is `true` and the
/// second applying to the case where the condition is `false`.
///
/// # Notes
///
/// If `format_no` happens to be `Format::EMPTY`, consider using [`cond_maybe`] instead.
pub fn if_then_else_variant<Name: IntoLabel>(
    cond: Expr,
    (variant_yes, format_yes): (Name, Format),
    (variant_no, format_no): (Name, Format),
) -> Format {
    if_then_else(
        cond,
        Format::Variant(variant_yes.into(), Box::new(format_yes)),
        Format::Variant(variant_no.into(), Box::new(format_no)),
    )
}

/// Helper function for accepting a given format if and only if the given expression evaluates to `true`, and otherwise
/// returning a None-value without parsing any bytes.
pub fn cond_maybe(cond: Expr, format: Format) -> Format {
    Format::Maybe(Box::new(cond), Box::new(format))
}

/// Helper function for [`Format::Map`].
pub fn map(f: Format, expr: Expr) -> Format {
    Format::Map(Box::new(f), Box::new(expr))
}

/// Returns a `Format` that matches the byte `b` and fails on any other byte.
pub fn is_byte(b: u8) -> Format {
    Format::Byte(ByteSet::from([b]))
}

/// Returns a `Format` that matches any byte in `v`, and fails on any byte not in `v`.
///
/// `v` can be of any type with an implemented conversion `Into<`[`ByteSet`]`>` (e.g. a u8-typed Range, any slice/array of u8, any iterator over u8).
///
/// If `v` is a singleton value, use [`is_byte`] instead.
pub fn byte_in<I>(v: I) -> Format
where
    I: Into<ByteSet>,
{
    Format::Byte(v.into())
}

/// Returns a format consisting of `count` consecutive bytes all matching `b`.
pub fn repeat_byte(count: u32, b: u8) -> Format {
    Format::RepeatCount(Box::new(Expr::U32(count)), Box::new(is_byte(b)))
}

/// Returns a format that matches any byte *other than* `b`.
pub fn not_byte(b: u8) -> Format {
    Format::Byte(!ByteSet::from([b]))
}

/// Returns a format that matches a given byte-sequence and returns a tuple.
pub fn is_bytes(bytes: &[u8]) -> Format {
    tuple(bytes.iter().copied().map(is_byte))
}

/// Returns a format that matches a given byte-sequence and returns an array/vector.
pub fn byte_seq(bytes: &[u8]) -> Format {
    seq(bytes.iter().copied().map(is_byte))
}

/// Helper const for a format that matches every byte.
pub const ANY_BYTE: Format = Format::Byte(ByteSet::full());

/// Helper-function for [`Expr::RecordProj`].
///
/// Provided that `label` is a valid field within the record (whether natural, or mapped) `head`, will evaluate to the value of the corresponding field.
pub fn record_proj(head: Expr, label: impl IntoLabel) -> Expr {
    Expr::RecordProj(Box::new(head), label.into())
}

/// Helper-function for a left-associative fold over a list of field-projections on a nested-record
/// that operates in a Lens-like fashion. The list of labels should begin with the outermost field projection.
///
/// If the list of labels is empty, will simply return `head`.
///
/// Otherwise, will return `(((head->label0)->label1)->...)->labelN`.
pub fn record_lens(head: Expr, labels: &[&'static str]) -> Expr {
    if labels.is_empty() {
        head
    } else {
        record_lens(record_proj(head, labels[0]), &labels[1..])
    }
}

/// Helper-function for [`Expr::TupleProj`].
///
/// Provided that `index` is a valid position within the tuple (whether natural, or mapped) `head`, will evaluate to the value of the corresponding positional argument.
pub fn tuple_proj(head: Expr, index: usize) -> Expr {
    Expr::TupleProj(Box::new(head), index)
}

pub fn expr_eq(x: Expr, y: Expr) -> Expr {
    Expr::IntRel(IntRel::Eq, Box::new(x), Box::new(y))
}

pub fn expr_ne(x: Expr, y: Expr) -> Expr {
    Expr::IntRel(IntRel::Ne, Box::new(x), Box::new(y))
}

pub fn expr_lt(x: Expr, y: Expr) -> Expr {
    Expr::IntRel(IntRel::Lt, Box::new(x), Box::new(y))
}
pub fn expr_lte(x: Expr, y: Expr) -> Expr {
    Expr::IntRel(IntRel::Lte, Box::new(x), Box::new(y))
}

pub fn expr_gt(x: Expr, y: Expr) -> Expr {
    Expr::IntRel(IntRel::Gt, Box::new(x), Box::new(y))
}

pub fn expr_gte(x: Expr, y: Expr) -> Expr {
    Expr::IntRel(IntRel::Gte, Box::new(x), Box::new(y))
}

pub fn as_u8(x: Expr) -> Expr {
    Expr::AsU8(Box::new(x))
}

pub fn as_u16(x: Expr) -> Expr {
    Expr::AsU16(Box::new(x))
}

pub fn as_u32(x: Expr) -> Expr {
    Expr::AsU32(Box::new(x))
}

pub fn as_u64(x: Expr) -> Expr {
    Expr::AsU64(Box::new(x))
}

pub fn as_char(x: Expr) -> Expr {
    Expr::AsChar(Box::new(x))
}

pub fn pred(x: Expr) -> Expr {
    Expr::Unary(UnaryOp::IntPred, Box::new(x))
}

pub fn succ(x: Expr) -> Expr {
    Expr::Unary(UnaryOp::IntSucc, Box::new(x))
}

pub fn add(x: Expr, y: Expr) -> Expr {
    Expr::Arith(Arith::Add, Box::new(x), Box::new(y))
}

pub fn sub(x: Expr, y: Expr) -> Expr {
    Expr::Arith(Arith::Sub, Box::new(x), Box::new(y))
}

pub fn mul(x: Expr, y: Expr) -> Expr {
    Expr::Arith(Arith::Mul, Box::new(x), Box::new(y))
}

pub fn div(x: Expr, y: Expr) -> Expr {
    Expr::Arith(Arith::Div, Box::new(x), Box::new(y))
}

pub fn rem(x: Expr, y: Expr) -> Expr {
    Expr::Arith(Arith::Rem, Box::new(x), Box::new(y))
}

pub fn or(x: Expr, y: Expr) -> Expr {
    Expr::Arith(Arith::BoolOr, Box::new(x), Box::new(y))
}

pub fn and(x: Expr, y: Expr) -> Expr {
    Expr::Arith(Arith::BoolAnd, Box::new(x), Box::new(y))
}

pub fn expr_not(x: Expr) -> Expr {
    Expr::Unary(UnaryOp::BoolNot, Box::new(x))
}

pub fn bit_or(x: Expr, y: Expr) -> Expr {
    Expr::Arith(Arith::BitOr, Box::new(x), Box::new(y))
}

pub fn bit_and(x: Expr, y: Expr) -> Expr {
    Expr::Arith(Arith::BitAnd, Box::new(x), Box::new(y))
}

pub fn shl(value: Expr, places: Expr) -> Expr {
    Expr::Arith(Arith::Shl, Box::new(value), Box::new(places))
}

pub fn shr(value: Expr, places: Expr) -> Expr {
    Expr::Arith(Arith::Shr, Box::new(value), Box::new(places))
}

/// Computes the length of a Sequence-kinded expression.
///
/// # Notes
///
/// Like `Format::Pos`, the length takes the type of whatever operand it meets:
///
/// - `Expr::infer_type` (registration) types it as `NumericHole`, and the interpreter evaluates it to an Auto Numeric.
/// - `TypeChecker::infer_var_expr` admits any unsigned type, preferring `U32` when nothing
///   in the context pins one (a historic effort to use the priority-set `[U32 > U8, U16, U64]` instead was
///   reverted, as polymorphic unification with `Format::Pos` yielded no clear winner). Codegen emits
///   `len() as <inferred solution type>`.
pub fn seq_length(seq: Expr) -> Expr {
    Expr::SeqLength(Box::new(seq))
}

/// Given an iterable container `elems` of seed-values, and a function that constructs an `Expr` from such seeds,
/// produces a static `Expr::Seq` containing the resulting expressions in the natural iteration order.
pub fn expr_lift_seq<T>(elems: impl IntoIterator<Item = T>, f: impl Fn(T) -> Expr) -> Expr {
    Expr::Seq(elems.into_iter().map(f).collect())
}

/// Helper-function for [`Expr::SubSeq`].
///
/// Produces an `Expr` that evaluates to the `length`-element sub-sequence
/// of `seq` starting at the (0-based) index `start`.
///
/// It is the caller's responsibility to ensure that the sub-sequence is well-defined and in-bounds.
pub fn sub_seq(seq: Expr, start: Expr, length: Expr) -> Expr {
    Expr::SubSeq(Box::new(seq), Box::new(start), Box::new(length))
}

/// Helper-function for [`Expr::SubSeqInflate`]
///
/// # Notes
///
/// Unlike `sub_seq`, which is a pure slice operation, the `start` and `length` parameters
/// may describe a larger range of the sequence than currently exists, provided `start` is itself in-bounds,
/// following the Inflate/LZ77 decoding algorithm.
pub fn sub_seq_inflate(seq: Expr, start: Expr, length: Expr) -> Expr {
    Expr::SubSeqInflate(Box::new(seq), Box::new(start), Box::new(length))
}

/// Helper-function for [`Expr::FlatMap`]
///
/// # Notes
///
/// The `seq` parameter must be a sequence type, and `f` must be a lambda that returns a sequence type. Model-wise equivalent to
/// [`Iterator::flat_map`].
pub fn flat_map(f: Expr, seq: Expr) -> Expr {
    Expr::FlatMap(Box::new(f), Box::new(seq))
}

/// Helper-function for [`Expr::FlatMapAccum`]
///
/// # Notes
///
/// The `seq` parameter must be a sequence type, `accum` must have the type
/// `accum_type`, and `f` must be a lambda that takes a pair `(accum, x)` and
/// returns a pair `(accum', ys)`, where `ys` is typed as a sequence.
///
/// The final value of `accum` is discarded, but the immediate return value
/// after any non-final iteration is used as the input value for the next.
pub fn flat_map_accum(f: Expr, accum: Expr, accum_type: ValueType, seq: Expr) -> Expr {
    Expr::FlatMapAccum(
        Box::new(f),
        Box::new(accum),
        accum_type.into(),
        Box::new(seq),
    )
}

/// Helper-function for [`Expr::FlatMapList`]
///
/// # Notes
///
/// The `seq` parameter must evaluate to a sequence, and `f` must be a lambda that takes a `(list, x)` pair and returns a sequence with the same type as `list`.
///
/// The `list` (tuple index 0) passed into `f` is initially empty, and will be post-extended with the output of each call to `f`.
/// Specifically, the second iteration will call `f` with `list` equal to the output of `f([], seq[0])`, and the third iteration
/// will call `f((f([], seq[0]) ++ f(f([], seq[0]), seq[1])), seq[2])`, and so on.
///
/// The parameter `ret_type` corresponds to the element-type of the list being returned, not the overall type of the return-value.
pub fn flat_map_list(f: Expr, ret_type: ValueType, seq: Expr) -> Expr {
    Expr::FlatMapList(Box::new(f), ret_type.into(), Box::new(seq))
}

/// Helper-function for [`Expr::Dup`].
pub fn dup(count: Expr, expr: Expr) -> Expr {
    Expr::Dup(Box::new(count), Box::new(expr))
}

/// Composed `Format::Where` and `Expr::Lambda` taking a raw format, an arbitrary name for the lambda expression head, and the lambda body as an Expr.
pub fn where_lambda(raw: Format, name: impl IntoLabel, body: Expr) -> Format {
    Format::Where(Box::new(raw), Condition::from_lambda(lambda(name, body)))
}

/// Similar to [`where_lambda`], but with `Expect`-level severity instead of `Assert`.
pub fn expect_lambda(raw: Format, name: impl IntoLabel, body: Expr) -> Format {
    Format::Where(
        Box::new(raw),
        Condition::new(lambda(name, body), Severity::Expect),
    )
}

/// Numeric validation helper that constrains a given format to yield a value that falls in the inclusive range `lower..=upper`
///
/// Attempts to check for `lower == 0` to avoid vacuous lower bounds on unsigned types.
///
/// # Notes
///
/// Does not check that `lower <= upper` as that cannot be statically determined.
pub fn where_between<N>(format: Format, lower: N, upper: N, inject: impl Fn(N) -> Expr) -> Format
where
    N: ToPrimitive + Zero + Unsigned,
{
    let cond = if lower.is_zero() {
        expr_lte(var("x"), inject(upper))
    } else {
        expr_match(
            var("x"),
            [
                (
                    Pattern::Int(Bounds::new(
                        lower.to_usize().unwrap(),
                        upper.to_usize().unwrap(),
                    )),
                    Expr::Bool(true),
                ),
                (Pattern::Wildcard, Expr::Bool(false)),
            ],
        )
        // and(expr_gte(var("x"), lower), expr_lte(var("x"), upper))
    };
    where_lambda(format, "x", cond)
}

/// Numeric validation helper that applies a non-fatal constraint a given format
/// to yield a value that falls in the inclusive range `lower..=upper`
///
/// Attempts to optimize the case of `lower == 0` to avoid vacuous lower bounds on unsigned types.
///
/// Syntactically equivalent to [`where_between`] but with `Expect`-level severity instead of `Assert`.
///
/// # Notes
///
/// Does not check that `lower <= upper` as that cannot be statically determined.
pub fn expect_between<N>(format: Format, lower: N, upper: N, inject: impl Fn(N) -> Expr) -> Format
where
    N: ToPrimitive + Zero + Unsigned,
{
    let cond = if lower.is_zero() {
        expr_lte(var("x"), inject(upper))
    } else {
        expr_match(
            var("x"),
            [
                (
                    Pattern::Int(Bounds::new(
                        lower.to_usize().unwrap(),
                        upper.to_usize().unwrap(),
                    )),
                    Expr::Bool(true),
                ),
                (Pattern::Wildcard, Expr::Bool(false)),
            ],
        )
    };
    expect_lambda(format, "x", cond)
}

/// Specialized version of [`where_between`] for `u8`
pub fn where_between_u8(format: Format, lower: u8, upper: u8) -> Format {
    where_between(format, lower, upper, Expr::U8)
}

/// Specialized version of [`where_between`] for `u16`
pub fn where_between_u16(format: Format, lower: u16, upper: u16) -> Format {
    where_between(format, lower, upper, Expr::U16)
}

/// Specialized version of [`where_between`] for `u32`
pub fn where_between_u32(format: Format, lower: u32, upper: u32) -> Format {
    where_between(format, lower, upper, Expr::U32)
}

/// Specialized version of [`expect_between`] for `u8`
pub fn expect_between_u8(format: Format, lower: u8, upper: u8) -> Format {
    expect_between(format, lower, upper, Expr::U8)
}

/// Specialized version of [`expect_between`] for `u16`
pub fn expect_between_u16(format: Format, lower: u16, upper: u16) -> Format {
    expect_between(format, lower, upper, Expr::U16)
}

/// Specialized version of [`expect_between`] for `u32`
pub fn expect_between_u32(format: Format, lower: u32, upper: u32) -> Format {
    expect_between(format, lower, upper, Expr::U32)
}

/// Numeric validation helper that constrains a given format to yield a value that falls in an abstract range
/// ([`Bounds`]), based on a value of some type `R` that can natively be converted to [`Bounds`]
/// (e.g. any 64-bit or smaller unsigned integer-type, or a `RangeInclusive`/`RangeFrom` thereof).
///
/// Unlike [`where_between`], the range in question need not be closed, and need only have a lower bound.
/// However, the complexity of the test will typically be higher for this helper than for [`where_between`];
/// this is doubly true for closed ranges whose minimum is `0`, in which case [`where_between`] tests a single
/// integer comparison.
///
/// # Notes
///
/// Only works for unsignd integer Formats; for signed-integer formats, use `where_within_z` instead.
pub fn where_within<R>(format: Format, range: R) -> Format
where
    R: Into<Bounds>,
{
    where_lambda(format, "x", is_within(var("x"), range.into()))
}

/// Numeric validation helper that ensures the value parsed with the given format falls within
/// the full-integer range ([`NumBounds`]).
///
/// The type `R` of `range` can be any type supporting `Into<NumBounds>`:
/// any machine-integer, signed or unsigned, up to 64 bits;
/// or a `RangeInclusive`/`RangeFrom`/`RangeToInclusive` over one.
///
/// # Notes
///
/// When converting to `NumBounds` using the `From` trait implementation, the elided endpoint of a half-open range
/// is inferred as a type-sensitive value. Specifically, `RangeFrom<X>` uses `X::MAX` as the max-bound (inclusive),
/// and `RangeToInclusive<X>` uses `X::MIN` as the min-bound (inclusive). In order for the compiler to determine
/// the type-param of an inline range-expressions, numeric literals should be given with the appropriate type-suffix.
/// The type-suffix to use will almost always be the one corresponding to the machine-type of `format`:
/// for `where_within_z(i32be(), <range>)` the `range` should be type-suffixed with `i32`, and so forth.
///
/// This function is designed to support ergonomic range-constrants over signed-integer parses. For unsigned integer parses,
/// [`where_within`] should be used instead.
pub fn where_within_z<R>(format: Format, range: R) -> Format
where
    R: Into<NumBounds>,
{
    where_lambda(format, "x", is_within_z(var("x"), range.into()))
}

/// Similar to [`where_within`], but with `Expect`-level severity instead of `Assert`.
pub fn expect_within<R>(format: Format, range: R) -> Format
where
    R: Into<Bounds>,
{
    expect_lambda(format, "x", is_within(var("x"), range.into()))
}

/// Disjunctive version of [`where_within`] that applies to a collection of range-like value
/// rather than a single range-generator.
///
/// For more details, see [`where_within`] and [`is_within_any`].
pub fn where_within_any<R>(format: Format, ranges: impl IntoIterator<Item = R>) -> Format
where
    R: Into<Bounds>,
{
    where_lambda(format, "x", is_within_any(var("x"), ranges))
}

/// Given a `Format`, constructs a parse that only succeeds if it yields a value
/// that is (numerically) equal to `expected`.
///
/// Only works for formats that yield single integral values, and does not work
/// for tuples, arrays, records, or any non-integral type.
pub fn expect_eq(format: Format, expected: Expr) -> Format {
    const IDENT: &str = "actual";
    where_lambda(format, IDENT, expr_eq(var(IDENT), expected))
}

/// Homogenous-format tuple whose elements are all `format`, repeating `count` times
pub fn tuple_repeat(count: usize, format: Format) -> Format {
    let iter = std::iter::repeat_n(format, count);
    Format::Tuple(iter.collect())
}

/// Homogenous-format record whose fields all have the same Format `format`, with each of the names of `field_names` in order
pub fn record_repeat<const N: usize>(field_names: [&'static str; N], format: Format) -> Format {
    let iter = field_names
        .iter()
        .map(|name| (Label::Borrowed(name), format.clone()));
    Format::record(iter)
}

/// Marker trait used for generic construction of zero-valued `Expr`s for a specific base-type
pub trait ZeroMarker {
    fn mk_zero() -> Expr;
}

/// Marker type for [`Expr::U8`]-based generic trait impls
pub struct U8;
/// Marker type for [`Expr::U16`]-specific generic trait impls
pub struct U16;

/// Marker type for [`Expr::U32`]-specific generic trait impls
pub struct U32;

/// Marker type for [`Expr::U64`]-specific generic trait impls
pub struct U64;

macro_rules! impl_zeromarker {
    ( $( $t:ident ),+ $(,)? ) => {
        $(
            impl ZeroMarker for $t {
                fn mk_zero() -> Expr {
                    Expr::$t(0)
                }
            }
        )*
    };
}

impl_zeromarker!(U8, U16, U32, U64);

/// Returns an Expr that evaluates to `true` if the expression `expr`
/// is non-zero.
pub fn is_nonzero<T: ZeroMarker>(expr: Expr) -> Expr {
    expr_ne(expr, T::mk_zero())
}

/// Specialized [`is_nonzero`] for `U8`-typed `expr`.
pub fn is_nonzero_u8(expr: Expr) -> Expr {
    expr_gt(expr, Expr::U8(0))
}

/// Specialized [`is_nonzero`] for `U16`-typed `expr`.
pub fn is_nonzero_u16(expr: Expr) -> Expr {
    expr_gt(expr, Expr::U16(0))
}

/// Specialized [`is_nonzero`] for `U32`-typed `expr`.
pub fn is_nonzero_u32(expr: Expr) -> Expr {
    expr_gt(expr, Expr::U32(0))
}

// STUB - missing is_nonzero_u64

/// Helper for constructing `Option::None` within the Expr model-language.
pub const fn expr_none() -> Expr {
    Expr::LiftOption(None)
}

/// Helper for constructing `Option::Some(expr)` within the Expr model-language.
pub fn expr_some(expr: Expr) -> Expr {
    Expr::LiftOption(Some(Box::new(expr)))
}

/// Helper for constructing `Option::None` within the Pattern model-language.
pub const fn pat_none() -> Pattern {
    Pattern::Option(None)
}

/// Helper for constructing `Option::Some(pat)` within the Pattern model-language.
pub fn pat_some(pat: Pattern) -> Pattern {
    Pattern::Option(Some(Box::new(pat)))
}

/// Helper for constructing `fmt -> Option::Some` within the Format model-language.
pub fn fmt_some(f: Format) -> Format {
    Format::LiftedOption(Some(Box::new(f)))
}

/// Helper for constructing `Option::None` within the Format model-language.
pub const fn fmt_none() -> Format {
    Format::LiftedOption(None)
}

/// Shortcut for `where_lambda` applied over the simple predicate [`is_nonzero`]
pub fn where_nonzero<T: ZeroMarker>(format: Format) -> Format {
    where_lambda(format, "x", is_nonzero::<T>(var("x")))
}

/// Shortcut for `expect_lambda` applied over the simple predicate [`is_nonzero`].
pub fn expect_nonzero<T: ZeroMarker>(format: Format) -> Format {
    expect_lambda(format, "x", is_nonzero::<T>(var("x")))
}

/// Helper for constructing [`Format::ForEach`].
///
/// For each element `elem` in the sequence `seq`, binds the value of `elem` to
/// the identifier `name` that is implicitly referenced in `inner`, and parses `inner` once,
/// accumulating each result into a sequence which is then returned.
pub fn for_each(seq: Expr, name: impl IntoLabel, inner: Format) -> Format {
    Format::ForEach(Box::new(seq), name.into(), Box::new(inner))
}

/// Given an alignment `align` and a Format `f`, constructs a parse that seeks to the nearest offset
/// that is byte-aligned to a width of `align`, and then parses `f` and yields its result.
pub fn align_then(align: usize, f: Format) -> Format {
    monad_seq(Format::align(align), f)
}

/// Helper for constructing `Format::Align` that aligns to the size (in bytes) of the parametric type `T`.
///
/// # Examples
///
/// ```
/// use doodle::helper::align_to_size;
/// use doodle::Format;
/// assert_eq!(align_to_size::<u32>(), Format::align(4));
/// ```
pub fn align_to_size<T>() -> Format {
    Format::align(std::mem::size_of::<T>())
}

/// Given a format `f` and an alignment `align`, constructs a parse that first parses `f` and then
/// seeks to the nearest offset that is byte-aligned to a width of `align`, then yielding the
/// original result of `f`.
pub fn then_align(f: Format, align: usize) -> Format {
    followed_by(f, Format::align(align))
}

/// Parses `f` and then `after`, yielding the value of `f`.
///
/// If `f` is hinted as text, so is the result (see [`transfer_hint`]). A hint inside the definition
/// of a [`FormatRef`] can't be seen from a call to it, so must be repeated on the call.
///
/// `f`'s value is not in scope in `after`, except under an internal name.
pub fn followed_by(f: Format, after: Format) -> Format {
    record_ext([(Some(("__followed", true)), f), (None, after)], true)
}

/// Helper method for [`Format::LetFormat`]
#[inline]
pub fn chain(f0: Format, name: impl IntoLabel, f: Format) -> Format {
    Format::LetFormat(Box::new(f0), name.into(), Box::new(f))
}

/// Helper method for [`Format::MonadSeq`]
#[inline]
pub fn monad_seq(f0: Format, f: Format) -> Format {
    Format::MonadSeq(Box::new(f0), Box::new(f))
}

/// Parses a format but discards its value, returning `()`.
///
/// This can be used to use heterogeneously typed formats in contexts
/// that normally require homogeneous types, if the value is irrelevant
/// (e.g. applying `peek` or `peek_not` over a union of individual formats that would
/// not typecheck as-is).
pub fn void(f: Format) -> Format {
    monad_seq(f, compute(Expr::UNIT))
}

/// Helper for destructuring an [`Expr`]-level tuple-value into a set of locally bound variables,
/// in order to parse a [`Format`] that depends on the values of those variables.
pub fn with_tuple<const N: usize>(
    tuple: Expr,
    labels: [&'static str; N],
    format: Format,
) -> Format {
    Format::Match(
        Box::new(tuple),
        vec![(
            Pattern::Tuple(labels.into_iter().map(bind).collect()),
            format,
        )],
    )
}

/// Helper for matching an explicit pattern of bytes wrapped in a sequence.
pub fn pattern_bytestring(bytes: &[u8]) -> Pattern {
    Pattern::Seq(bytes.iter().map(|b| Pattern::U8(*b)).collect())
}

/// Helper for the [`Expr::Lambda`] that returns its argument unchanged, i.e. the identity function.
pub fn f_id() -> Expr {
    lambda("x", var("x"))
}

/// Shorthand for matching on a boolean-typed Expr `scrutinee` and returning one of two values
/// depending on if it is true (`if_true`) or false (`if_false`)
///
/// # Notes
///
/// This construction produces a [`Expr::Match`] in order to avoid the need for `if`-`else` or `bool::then`
/// constructions in the Expr model-language, which do not currently exist.
///
/// The `if_true` and `if_false` expressions must have the same type, or else the resulting Expr will be ill-typed.
#[inline]
pub fn expr_if_else(scrutinee: Expr, if_true: Expr, if_false: Expr) -> Expr {
    expr_match(
        scrutinee,
        [
            (Pattern::Bool(true), if_true),
            (Pattern::Bool(false), if_false),
        ],
    )
}

/// Helper function simulating the `bool::then` function that returns either `Some(if_true)` or `None` according
/// to the boolean value of `scrutinee`.
///
/// Note that `if_true` is interpreted as having the parametric type of the resulting `Option<T>`. If the value
/// we want to return is already an Option, use [`expr_if_else`] instead.
#[inline]
pub fn expr_opt_if(scrutinee: Expr, if_true: Expr) -> Expr {
    expr_if_else(scrutinee, expr_some(if_true), expr_none())
}

/// Performs a fallible destructuring of the provided `expr` within the Expr layer,
/// either extracting the contents of a `Some(_)` value, or resulting in an ExcludedBranch
/// error at runtime due to a failed pattern-match.
pub fn expr_unwrap(expr: Expr) -> Expr {
    Expr::Match(Box::new(expr), vec![(pat_some(bind("x")), var("x"))])
}

/// Performs a fallible destructuring of the provided `expr` within the Expr layer,
/// either extracting the single element of a length-1 array, or resulting in an
/// ExcludedBranch error at runtime due to a failed pattern-match.
pub fn unwrap_singleton(expr: Expr) -> Expr {
    Expr::Match(
        Box::new(expr),
        vec![(Pattern::Seq(vec![bind("x")]), var("x"))],
    )
}

/// Given a value `expr` of type `Expr@Option<T>` and a format-closure `opt_f` of type `Expr@T -> Format@Option<U>`,
/// parses a format that is equivalent to `opt_f(x)` if `expr` evaluates to `Some(x)`, and which yields `None` otherwise.
///
/// The `binding_name` argument is used for the capture-variable of the `Some(..)` match-branch, as well as the
/// variable passed into `opt_f`. If `opt_f` relies on any external variables, care should be taken to ensure they are
/// not shadowed by the `binding_name` identifier.
pub fn bind_option(
    expr: Expr,
    binding_name: &'static str,
    opt_f: impl FnOnce(Expr) -> Format,
) -> Format {
    Format::Match(
        Box::new(expr),
        vec![
            (pat_some(bind(binding_name)), opt_f(var(binding_name))),
            (pat_none(), fmt_none()),
        ],
    )
}

/// Given a value `expr` of type `Expr@Option<T>` and a closure `f` of type `Expr@T -> Format@U`,
/// returns a Format that parses `f(x) : U` if `expr` evaluates to `Some(x)`, or which yields `None` if
/// `expr` is `None`.
///
/// The argument `binding_name` is used as the identifier that the held-value of a `Some(_)` variant
/// is bound to while evaluating `f`.
///
/// The ValueType `U` of the Format returned by `f(_)` will determine the ValueType of the overall Format, as `Option<U>`,
/// as in the natural map operation o the Haskell `Maybe` functor.
pub fn map_option(
    expr: Expr,
    binding_name: &'static str,
    f: impl FnOnce(Expr) -> Format,
) -> Format {
    let opt_f = move |x: Expr| fmt_some(f(x));
    bind_option(expr, binding_name, opt_f)
}

/// Performs an index operation on an expression `seq` with an index `index`, without checking for OOB array access.
///
/// Evaluation fails with an error if the index is out of bounds.
///
/// # Notes
///
/// The `index` may be of any unsigned type, or Auto.
pub fn index_unchecked(seq: Expr, index: Expr) -> Expr {
    Expr::SeqIx(Box::new(seq), Box::new(index))
}

/// Performs a guarded index operation on an expression `seq` with an index `index`, returning `Some(elt)`
/// if the index is in-bounds, or `None` otherwise.
///
/// # Notes
///
/// The `index` may be of any unsigned type, or Auto.
pub fn index_checked(seq: Expr, index: Expr) -> Expr {
    let len = seq_length(seq.clone());
    let is_sound = expr_lt(index.clone(), len);
    expr_opt_if(is_sound, index_unchecked(seq, index))
}

/// Performs an equivalent operation to `tuple_proj` under the transformation between fixed-length sequences
/// and homogeneously-typed tuples.
///
/// The resulting Expr may panic upon evaluation if the provided index is not statically guaranteed to be in-bounds.
#[inline]
pub fn seq_proj(seq: Expr, index: usize) -> Expr {
    // FIXME - this extra step can be avoided by adding something like `Int(usize)` to our set of Expr const-primitives
    let index: u32 = index
        .try_into()
        .expect("seq_proj index larger than U32::MAX is not supported");
    index_unchecked(seq, Expr::U32(index))
}

/// Helper function for writing [`Expr::Lambda`] over a tuple-valued argument
/// in a multi-parameter style, where the tuple is destructured into a set of
/// named variables that can be used directly in the lambda body.
///
/// Compared to single-head-variable tuple-projections, allows usage-sites
/// to self-document the semantics of the tuple, and guards against silent
/// drift if the arguments are reordered or the tuple arity changes.
pub fn lambda_tuple<const N: usize>(names: [&'static str; N], body: Expr) -> Expr {
    const HEAD_VAR: &str = "tuple_var";
    lambda(
        HEAD_VAR,
        expr_destruct(
            var(HEAD_VAR),
            Pattern::Tuple(names.into_iter().map(bind).collect()),
            body,
        ),
    )
}

/// Boilerplate helper for [`Pattern`]-based destructuring of an `Expr` (`value`)
/// for post-processing in `body`.
///
/// Intended for cases where the `Pattern` is irrefutable.
///
/// # Notes
///
/// A refutable `pattern` (judged against `value`'s inferred type) is rejected when the enclosing
/// format is registered, so neither the interpreter nor codegen meets one. Sequence patterns are
/// always refutable, as no type fixes a sequence's length.
pub fn expr_destruct(value: Expr, pattern: Pattern, body: Expr) -> Expr {
    Expr::Destructure(Box::new(value), pattern, Box::new(body))
}

/// Shorthand for Expr::LeftFold
pub fn left_fold(f: Expr, init: Expr, init_vt: ValueType, seq: Expr) -> Expr {
    Expr::LeftFold(Box::new(f), Box::new(init), init_vt.into(), Box::new(seq))
}

/// Helper for constructing an `Expr::Seq` of length == 0
#[inline]
pub const fn seq_empty() -> Expr {
    Expr::NIL
}

/// Helper for constructing an `Expr::Seq` of length == 1
pub fn singleton(value: Expr) -> Expr {
    Expr::Seq(vec![value])
}

/// Helper for constructing an `Expr::Tuple` of arity == 2
pub fn pair(x: Expr, y: Expr) -> Expr {
    Expr::Tuple(vec![x, y])
}

/// Computes the larger of two given `Expr`s, left-biased if equal
///
/// The expressions must be of the same, numeric ValueType.
pub fn expr_max(a: Expr, b: Expr) -> Expr {
    expr_if_else(expr_gte(a.clone(), b.clone()), a, b)
}

/// Convenience tool for cloning a subset of a record-typed Expr's field-set in an arbitrary order
///
/// # Notes
///
/// The list of fields must all appear in the original, and should contain no duplicates
pub fn subset_fields<const N: usize>(original: Expr, field_set: [&'static str; N]) -> Expr {
    let mut accum_fields = Vec::with_capacity(N);
    let mut included_fields = BTreeSet::new();

    for field_name in field_set.into_iter() {
        if !included_fields.insert(field_name) {
            unreachable!("duplicate field in subset_fields: `{field_name}`");
        }
        accum_fields.push((
            Label::Borrowed(field_name),
            record_proj(original.clone(), field_name),
        ));
    }
    Expr::Record(accum_fields)
}

/// Given a single label-`Expr` pair and a record-kinded `Expr` with a list of field-labels,
/// constructs a unified record-kinded `Expr` whose first field is `field` and whose remaining
/// fields are the given list of `original` fields via record-projection.
///
/// Note that the list of field-labels given in `original.1` must not contain any field-labels
/// that are absent from `original.0`, but otherwise, may represent an arbitrary subset-permutation
/// of the actual record-field labels in `original.0`. It should not include any field more than once,
/// as this is not typically supported in the record model and may lead to breakage.
pub fn prepend_field<const N: usize>(
    field: (&'static str, Expr),
    original: (Expr, [&'static str; N]),
) -> Expr {
    let (field_name, field_expr) = field;
    let (original_expr, original_fields) = original;

    let mut accum_fields = Vec::with_capacity(N + 1);
    let mut included_fields = BTreeSet::new();

    accum_fields.push((field_name.into(), field_expr));
    let _ = included_fields.insert(field_name);

    for field_name in original_fields.into_iter() {
        if !included_fields.insert(field_name) {
            unreachable!("duplicated field in prepend_field: `{field_name}`");
        }
        accum_fields.push((
            Label::Borrowed(field_name),
            record_proj(original_expr.clone(), field_name),
        ));
    }
    Expr::Record(accum_fields)
}

/// Given an expression of type `Seq(Seq(T))`, return an expression of type `Seq(T)` corresponding to the concatenation
/// of each sub-list into a contiguous array whose elements appear in the natural order (e.g. `[[1,2,3],[4,5],[6]] -> [1,2,3,4,5,6]`)
#[inline]
pub fn concat(xs: Expr) -> Expr {
    flat_map(f_id(), xs)
}

/// Helper for the lambda-abstracted form of [`concat()`].
pub fn f_concat() -> Expr {
    lambda("xs", concat(var("xs")))
}

/// Given a sequence `seq` of type `Seq(T)`, return an expression of type `Bool`
/// that is `true` if any element of `seq` yields `true` when `f` is called over it,
/// and `false` otherwise (including when the sequence is empty).
pub fn seq_any<F>(f: F, seq: Expr) -> Expr
where
    F: FnOnce(Expr) -> Expr,
{
    left_fold(
        lambda_tuple(["any", "x"], or(var("any"), f(var("x")))),
        Expr::Bool(false),
        ValueType::Base(BaseType::Bool),
        seq,
    )
}

/// Analogue of [`std::option::Option::map_or`] expressed within the Expr model.
///
/// Given a default value `dft` of type `Expr@U`, and a callable `f` mapping `Expr@T -> Expr@U`,
/// as well as a value `x` of type `Expr@Option(T)`, computes the value of type `Expr@U`
/// corresponding to `f` applied to the `Some(_)` case, or dft if `x` is `None`.
pub fn expr_option_map_or(dft: Expr, f: impl FnOnce(Expr) -> Expr, x: Expr) -> Expr {
    expr_match(x, [(pat_some(bind("x")), f(var("x"))), (pat_none(), dft)])
}

/// Fused [`std::option::Option::or`] and [`std::option::Option::unwrap`], which takes two `Option@T`-kinded `Expr` values,
/// `a` and `b`, and returns the `T` value of the first one of them (left-to-right) that has a value.
///
/// If both are `Some(_)`, the value of `a` will be returned over the value of `b`.
///
/// # Notes
///
/// Will produce runtime parse-error if both are `None`.
pub fn expr_option_unwrap_first(a: Expr, b: Expr) -> Expr {
    expr_match(
        a,
        [
            (pat_some(bind("x")), var("x")),
            (pat_none(), expr_unwrap(b)),
        ],
    )
}

/// Helper function for [`Format::Compute`].
#[inline]
pub fn compute(expr: Expr) -> Format {
    Format::Compute(Box::new(expr))
}

/// Helper function for [`Format::Slice`]
#[inline]
pub fn slice(len: Expr, inner: Format) -> Format {
    Format::Slice(Box::new(len), Box::new(inner))
}

/// Helper for matching one of several formats, where only overall success/failure matters, and the return-value
/// (and identity) of a successful parse need not be preserved.
///
/// Attempts to parse each of the formats in `formats` in turn, stopping at the first one that
/// succeeds and returning a unit-value. The bytes processed by the successful format are left consumed.
///
/// The individual formats in `formats` are composed into `UnionNondet`, so they may describe overlapping
/// parses.
pub fn any_of(formats: impl IntoIterator<Item = Format>) -> Format {
    Format::UnionNondet(formats.into_iter().map(void).collect())
}

/// Helper for parsing a given Format `inner` conditioned on the negated-lookahead of the format `negative`.
///
/// Can be used for filtering out a specific subset of exceptions to a general rule
/// without designing a format that explicitly excludes such exceptions in its
/// definition.
///
/// # Notes
///
/// Can be called with `negative := any_of([..])` (see [`any_of`]) to exclude multiple anti-patterns simultaneously.
pub fn excluding(negative: Format, inner: Format) -> Format {
    monad_seq(Format::PeekNot(Box::new(negative)), inner)
}

/// Constructs a balanced (i.e. minimized max depth) tree of `bitor`-joined
/// nodes of type Expr.
///
/// Will yield an unbalanced AST if there are more than 16 elements in `nodes`
pub fn balanced_bitor(nodes: Vec<Expr>) -> Expr {
    balance_merge((), move |_| nodes, bit_or)
}

/// Balanced tree-fold, similar to [`balance_merge`], but with a default case
/// for when the generator returns an empty vector.
///
/// In order to allow panics in the default-case, the default case is passed as a closure.
pub fn balance_merge_dft<Seed, MkNodes, Combine>(
    seed: Seed,
    mk_nodes: MkNodes,
    combine: Combine,
    dft: impl FnOnce() -> Expr,
) -> Expr
where
    MkNodes: FnOnce(Seed) -> Vec<Expr>,
    Combine: Fn(Expr, Expr) -> Expr,
{
    let nodes = mk_nodes(seed);

    let mut stratum = nodes;
    loop {
        match stratum.len() {
            0 => return dft(),
            1 => return stratum.drain(..).next().unwrap(),
            _ => {
                let mut tmp = Vec::with_capacity(stratum.len().div_ceil(2));
                let mut it = stratum.drain(..);
                while let Some(l) = it.next() {
                    if let Some(r) = it.next() {
                        tmp.push(combine(l, r));
                        continue;
                    } else {
                        tmp.push(l);
                        break;
                    }
                }
                std::mem::drop(it);
                stratum = tmp;
            }
        }
    }
}

/// Generic function for computing an N-way binary operation using a generic seed-value
/// and generation-function.
///
/// The `combine` operation should ideally be invariant under reordering and regrouping
/// (i.e. commutative and associative) as the internal tree structure of the Expr is not
/// specified.
///
/// Relies on the guarantee that the given seed and initialization function will together
/// produce a non-empty Vector, and will panic if the resulting vector is empty.
pub fn balance_merge<Seed, MkNodes, Combine>(
    seed: Seed,
    mk_nodes: MkNodes,
    combine: Combine,
) -> Expr
where
    MkNodes: FnOnce(Seed) -> Vec<Expr>,
    Combine: Fn(Expr, Expr) -> Expr,
{
    balance_merge_dft(seed, mk_nodes, combine, || {
        panic!("stratum cannot be empty")
    })
}

/// Helper function for `Format::AccumUntil`
pub fn accum_until(
    f_done: Expr,
    f_update: Expr,
    init: Expr,
    vt: impl Into<TypeHint>,
    format: Format,
) -> Format {
    Format::AccumUntil(
        Box::new(f_done),
        Box::new(f_update),
        Box::new(init),
        vt.into(),
        Box::new(format),
    )
}

/// Computes the final element of a sequence-typed Expr, evaluating to None if it is empty
pub fn seq_last_checked(seq: Expr) -> Expr {
    expr_opt_if(
        is_nonzero::<U32>(seq_length(seq.clone())),
        index_unchecked(seq.clone(), pred(seq_length(seq))),
    )
}

/// Computes the final element of a sequence-typed Expr provided that it is guaranteed to be non-empty.
///
/// Will result in a runtime panic if called on an empty sequence.
pub fn seq_last_unchecked(seq: Expr) -> Expr {
    index_unchecked(seq.clone(), pred(seq_length(seq)))
}

/// Returns `true` if the value of `x` is contained by `bounds` and false if it lies outside.
///
/// If `x` is not an unsiged integral-typed value, will cause a runtime error when encountered by the interpreter or compiler.
///
/// For signed integer types, use [`is_within_z`] instead.
pub fn is_within(x: Expr, bounds: Bounds) -> Expr {
    expr_match(
        x,
        [
            (Pattern::Int(bounds), Expr::Bool(true)),
            (Pattern::Wildcard, Expr::Bool(false)),
        ],
    )
}

/// Returns `true` if the value of `x` is contained by `bounds` and false if it lies outside.
///
/// Generalizes [`is_within`] to support signed integer types as well.
pub fn is_within_z(x: Expr, bounds: NumBounds) -> Expr {
    expr_match(
        x,
        [
            (Pattern::ZRange(bounds), Expr::Bool(true)),
            (Pattern::Wildcard, Expr::Bool(false)),
        ],
    )
}

/// Returns `true` if the value of `x` falls within any of the `Bounds` values constructed from
/// the items within an iterable container `ranges`.
///
/// If `x` is not an integral-typed value, will cause a runtime error when encountered
/// by the interpreter or compiler.
///
/// # Notes
///
/// `ranges` may be empty, but this will yield a trivially always-false conditional.
///
/// The items within `ranges` may overlap without issue, but typically should be disjoint.
///
/// The order in which the items in `ranges` are iterated through does not affect the
/// semantics, but may affect performance.
pub fn is_within_any<R>(x: Expr, ranges: impl IntoIterator<Item = R>) -> Expr
where
    R: Into<Bounds>,
{
    let branches = ranges
        .into_iter()
        .map(|r| (Pattern::Int(r.into()), Expr::Bool(true)))
        .chain(std::iter::once((Pattern::Wildcard, Expr::Bool(false))));
    expr_match(x, branches)
}

/// Helper function for constructing [`Format::WithRelativeOffset`] relative to the specified `base_address`, or defaulting
/// to the immediate buffer-position when `base_address` is `None`.
///
/// The offset `offset` is the position, relative to `base_address`, where the parse of `format` is performed.
///
/// For absolute addressing, `base_address` can be set to `Some(Expr::U32(0))` (or any other integer-kinded `Expr` variant over `0`).
pub fn with_relative_offset(base_address: Option<Expr>, offset: Expr, format: Format) -> Format {
    match base_address {
        Some(addr) => {
            Format::WithRelativeOffset(Box::new(addr), Box::new(offset), Box::new(format))
        }
        None => chain(
            Format::Pos,
            "__here",
            Format::WithRelativeOffset(Box::new(var("__here")), Box::new(offset), Box::new(format)),
        ),
    }
}

/// Gets the current stream-position as an assumptive U32.
///
/// # Note
///
/// The exact ValueType of the parsed result-value is unspecified,
/// but it will always automatically coerce to `U32` provided it is
/// used in a context where `U32` is the only type-ascription that
/// yields a sound result.
pub fn pos32() -> Format {
    Format::Pos
}

pub fn fmt_let(clone_varname: &'static str, orig: Expr, dep_format: Format) -> Format {
    Format::Let(
        Label::Borrowed(clone_varname),
        Box::new(orig),
        Box::new(dep_format),
    )
}

/// Helper for [`Expr::EnumFromTo`].
pub fn enum_from_to(start: Expr, end: Expr) -> Expr {
    Expr::EnumFromTo(Box::new(start), Box::new(end))
}

/// Helper for [`Expr::FindByKey`].
pub fn find_by_key(
    search: KeySearch,
    key_fn: impl FnOnce(Expr) -> Expr,
    query: Expr,
    array: Expr,
) -> Expr {
    Expr::FindByKey(
        search,
        Box::new(lambda("elem", key_fn(var("elem")))),
        Box::new(query),
        Box::new(array),
    )
}

/// Repackages a `Seq(U8)` format as an ASCII-string format.
pub fn mk_ascii_string(x: Format) -> Format {
    Format::Hint(StyleHint::AsciiStr, Box::new(x))
}

/// Similar to [`mk_ascii_string`], but for UTF8-encoded Seq(Char).
pub fn mk_utf8_string(x: Format) -> Format {
    Format::Hint(StyleHint::UTF8Str, Box::new(x))
}

/// Helper for [`Format::LetView`]
pub fn let_view<Name: IntoLabel>(name: Name, format: Format) -> Format {
    Format::LetView(name.into(), Box::new(format))
}

/// Helper for [`Format::WithView`]
pub fn with_view(view: ViewExpr, view_format: ViewFormat) -> Format {
    Format::WithView(view, view_format)
}

/// Helper for `WithView(X, ReifyView)`
pub fn reify_view(view: ViewExpr) -> Format {
    Format::WithView(view, ViewFormat::ReifyView)
}

pub fn vvar(ident: impl IntoLabel) -> ViewExpr {
    ViewExpr::var(ident)
}

/// Helper for [`Format::ParseFromView`]
pub fn parse_from_view(view: ViewExpr, format: Format) -> Format {
    Format::ParseFromView(view, Box::new(format))
}

/// Helper for [`ViewFormat::CaptureBytes`].
pub fn capture_bytes(len: Expr) -> ViewFormat {
    ViewFormat::CaptureBytes(Box::new(len))
}

/// Helper for [`Format::DecodeBytes`].
pub fn decode_bytes(bytes: Expr, format: Format) -> Format {
    Format::DecodeBytes(Box::new(bytes), Box::new(format))
}

/// Constructs a View-based parse of `len` bytes as a borrowed buffer-slice, rather than
/// as a constructed sequence (Vec) of bytes.
// TODO[epic=first-class-helper-candidate] - consider implementing 'Here' View to obviate the need for a named view
pub fn from_here(view_format: ViewFormat) -> Format {
    const VIEW_NAME: &str = "here_view";
    let_view(VIEW_NAME, with_view(vvar(VIEW_NAME), view_format))
}

/// Helper for [`from_here`] fused with [`capture_bytes`].
pub fn capture_bytes_from_here(len: Expr) -> Format {
    from_here(capture_bytes(len))
}

/// Helper for [`ViewFormat::ReadArray`].
///
/// `kind` accepts either a `BaseKind<Endian>` (for the primitive element-kinds that have always
/// been supported) or a `FormatRef` (for `FixedReadKind::FixedFormat`, i.e. a struct-shaped
/// element made up purely of fixed-size primitive fields). Eligibility of a `FormatRef` passed
/// this way is validated later, at typecheck-time (see `typecheck::infer_var_view_format`),
/// since this function has no `&FormatModule` access with which to validate it eagerly.
pub fn read_array(len: Expr, kind: impl Into<FixedReadKind>) -> ViewFormat {
    ViewFormat::ReadArray(Box::new(len), kind.into())
}

/// Helper for [`Format::Hint`]
pub fn hint(hint: StyleHint, format: Format) -> Format {
    Format::Hint(hint, Box::new(format))
}

pub mod base {
    use super::*;
    use crate::{CommonOp, Endian, numeric::MachineRep};

    macro_rules! endian {
        ( $( $fname:ident, $kind_endian:ident, $size:expr, $op:ident );* $(;)? ) => {
            $(
                #[doc = concat!("Stand-in for `BaseKind::", stringify!($kind_endian), "`")]
                #[doc = concat!("Reads a ", stringify!($op), " value in a neutral context")]
                pub fn $fname() -> Format {
                    Format::Hint(
                        StyleHint::Common(CommonOp::EndianParse(BaseKind::$kind_endian)),
                        Box::new(map(
                            tuple_repeat($size, Format::ANY_BYTE),
                            lambda("x", Expr::$op(Box::new(var("x")))),
                        ))
                    )
                }
            )*
        };
    }

    #[inline(always)]
    /// Stand-in for `BaseKind::bit`
    ///
    /// Reads a single-bit value (as a u8) in a [`Format::Bits`] context.
    pub const fn bit() -> Format {
        // REVIEW - do we want a CommonOp for this?
        Format::ANY_BYTE
    }

    /// Stand-in for `BaseKind::U8`
    ///
    /// Reads a U8 value in a neutral context
    pub fn u8() -> Format {
        Format::Hint(
            StyleHint::Common(CommonOp::EndianParse(BaseKind::U8)),
            Box::new(Format::ANY_BYTE),
        )
    }

    endian! {
        u16be, U16BE, 2, U16Be;
        u16le, U16LE, 2, U16Le;
        u32be, U32BE, 4, U32Be;
        u32le, U32LE, 4, U32Le;
        u64be, U64BE, 8, U64Be;
        u64le, U64LE, 8, U64Le;
    }

    /// Parses a u8 value and performs a bitwise cast to i8.
    pub fn i8() -> Format {
        Format::Hint(
            StyleHint::Common(CommonOp::EndianParse(BaseKind::I8)),
            Box::new(map_numeric(
                u8(),
                "raw",
                num::cast_bitwise(MachineRep::I8, num::num_var("raw")),
            )),
        )
    }

    /// Parses a big-endian u16 value and performs a bitwise cast to i16.
    pub fn i16be() -> Format {
        Format::Hint(
            StyleHint::Common(CommonOp::EndianParse(BaseKind::I16BE)),
            Box::new(map_numeric(
                u16be(),
                "raw",
                num::cast_bitwise(MachineRep::I16, num::num_var("raw")),
            )),
        )
    }

    // TODO - implement i16le

    /// Parses a big-endian u32 value and performs a bitwise cast to i32.
    pub fn i32be() -> Format {
        Format::Hint(
            StyleHint::Common(CommonOp::EndianParse(BaseKind::I32BE)),
            Box::new(map_numeric(
                u32be(),
                "raw",
                num::cast_bitwise(MachineRep::I32, num::num_var("raw")),
            )),
        )
    }

    /// Parses a little-endian u32 value and performs a bitwise cast to i32
    pub fn i32le() -> Format {
        Format::Hint(
            StyleHint::Common(CommonOp::EndianParse(BaseKind::I32Ext(Endian::Le))),
            Box::new(map_numeric(
                u32le(),
                "x",
                num::cast_bitwise(MachineRep::I32, num::num_var("x")),
            )),
        )
    }

    /// Parses a big-endian u64 value and performs a bitwise cast to i64.
    pub fn i64be() -> Format {
        Format::Hint(
            StyleHint::Common(CommonOp::EndianParse(BaseKind::I64BE)),
            Box::new(map_numeric(
                u64be(),
                "x",
                num::cast_bitwise(MachineRep::I64, num::num_var("x")),
            )),
        )
    }

    /// Parses a little-endian u64 value and performs a bitwise cast to i64.
    pub fn i64le() -> Format {
        Format::Hint(
            StyleHint::Common(CommonOp::EndianParse(BaseKind::I64Ext(Endian::Le))),
            Box::new(map_numeric(
                u64le(),
                "x",
                num::cast_bitwise(MachineRep::I64, num::num_var("x")),
            )),
        )
    }
}
pub use base::{
    bit, i8, i16be, i32be, i32le, i64be, i64le, u8, u16be, u16le, u32be, u32le, u64be, u64le,
};

/// Parses a big-endian u24 (3-byte) value, mapped into the u32 value-type space.
///
/// # Notes
///
/// The resulting format is not wrapped in a [`Format::Hint`] indicating it is a CommonOp,
/// so it may not be given the same special treatment as helpers for common-width integer parsing.
pub fn u24be() -> Format {
    // REVIEW - should U24Be be a CommonOp?
    map(
        Format::Tuple(vec![compute(Expr::U8(0)), u8(), u8(), u8()]),
        lambda("x", Expr::U32Be(Box::new(var("x")))),
    )
}

pub mod ascii {
    use super::{mk_ascii_string, *};
    use std::ops::RangeInclusive;

    /// ByteSet consisting of 0..=127, or the valid ASCII range (including control characters)
    pub const VALID_ASCII: ByteSet = ByteSet::from_bits([u64::MAX, u64::MAX, 0, 0]);

    /// Range-based definition of ASCII octal digits (0-7).
    pub const ASCII_OCTAL_RANGE: RangeInclusive<u8> = b'0'..=b'7';
    // /// Array-base definition of ASCIIo octal digits (0-7.)
    // pub const ASCII_OCTAL_ARRAY: [u8; 8] = [b'0', b'1', b'2', b'3', b'4', b'5', b'6', b'7'];

    /// Range-based definition of ASCII decimal digits (0-9).
    pub const ASCII_DECIMAL_RANGE: RangeInclusive<u8> = b'0'..=b'9';
    // /// Array-base definition of ASCII decimal digits (0-9).
    // pub const ASCII_DECIMAL_ARRAY: [u8; 10] = [b'0', b'1', b'2', b'3', b'4', b'5', b'6', b'7', b'8', b'9'];

    /// Array-based definition of ASCII lower-case hexadecimal digits (0-9, a-f).
    pub const ASCII_HEX_LOWER: [u8; 16] = [
        b'0', b'1', b'2', b'3', b'4', b'5', b'6', b'7', b'8', b'9', b'a', b'b', b'c', b'd', b'e',
        b'f',
    ];

    /// Array-based definition of ASCII upper-case hexadecimal digits (0-9, A-F).
    pub const ASCII_HEX_UPPER: [u8; 16] = [
        b'0', b'1', b'2', b'3', b'4', b'5', b'6', b'7', b'8', b'9', b'A', b'B', b'C', b'D', b'E',
        b'F',
    ];

    /// Array-based definition of ASCII hexadecimal digits (0-9, a-f, A-F).
    pub const ASCII_HEX_ANY: [u8; 22] = [
        b'0', b'1', b'2', b'3', b'4', b'5', b'6', b'7', b'8', b'9', b'A', b'B', b'C', b'D', b'E',
        b'F', b'a', b'b', b'c', b'd', b'e', b'f',
    ];

    pub const ASCII_ALPHA_UPPER: RangeInclusive<u8> = b'A'..=b'Z';
    pub const ASCII_ALPHA_LOWER: RangeInclusive<u8> = b'a'..=b'z';

    /// [`ByteSet`] consisting of ASCII char-codes for `'A'..='Z'` and `'a..='z'`.
    ///
    /// ```
    /// # use doodle::helper::ascii::*;
    /// # use doodle::byte_set::ByteSet;
    /// assert_eq!(ASCII_ALPHA_ANY, ByteSet::union(&ByteSet::from(ASCII_ALPHA_UPPER), &ByteSet::from(ASCII_ALPHA_LOWER)));
    /// ```
    pub const ASCII_ALPHA_ANY: ByteSet = const {
        // mask consisting of 26 set bits, for selecting an alphabet-sized range of bytes
        const ALPHA_MASK: u64 = 0x3FFFFFF;

        // all alphabetic characters live in the range 64..=127,
        // which is index 1 of the `[u64; 4]` we are building

        // therefore, the lowest byte in the mask we are setting is nominally shifted by 0x40,
        // so we use this to relativize our 'A'/'a' shift-values,
        const LH_START: u32 = 0x40;

        const LOWER_A: u32 = 0x61;
        const UPPER_A: u32 = 0x41;

        const ALPHA_LC: u64 = ALPHA_MASK << (LOWER_A - LH_START);
        const ALPHA_UC: u64 = ALPHA_MASK << (UPPER_A - LH_START);

        ByteSet::from_bits([0, ALPHA_LC | ALPHA_UC, 0, 0])
    };

    /// Enumeration of ASCII characters that are considered "printable" (i.e. all non-control, plus tabs and newlines).
    pub const ASCII_CHAR_STRICT: ByteSet = const {
        // low-low mask covering range 32..64
        let ll_mask: u64 = 0xffff_ffff_0000_0000;
        // low-high mask covering range 64..=127
        let lh_mask: u64 = 0xffff_ffff_ffff_ffff;

        let nl_mask: u64 = 1 << b'\n';
        let cr_mask: u64 = 1 << b'\r';
        let tab_mask: u64 = 1 << b'\t';

        let ctrl_mask: u64 = nl_mask | cr_mask | tab_mask;

        let bits = [ll_mask | ctrl_mask, lh_mask, 0, 0];

        ByteSet::from_bits(bits)
    };

    pub const ASCII_CHAR_NON_STRICT: ByteSet = ByteSet::full();

    /// A single-byte parse that is hinted to display as ASCII.
    ///
    /// Does not enforce that the byte is a valid ASCII character; all bytes will succeed.
    pub fn ascii_char() -> Format {
        hint(StyleHint::AsciiChar, Format::Byte(ASCII_CHAR_NON_STRICT))
    }

    /// A single-byte parse over non-control characters in the valid ASCII range.
    ///
    /// Includes newline, tab, and carriage return, as well as all printable ASCII characters
    /// (32..=126)
    pub fn ascii_alpha() -> Format {
        hint(StyleHint::AsciiChar, Format::Byte(ASCII_ALPHA_ANY))
    }

    /// C-style string format: a NUL-terminated byte-sequence that is hinted to display as ASCII
    ///
    /// Even though the name implies the byte-contents is ascii, ASCII validity is not enforced;
    /// as long as the buffer uses one byte per character (e.g. ISO 8859-1/Latin-1), this format
    /// can only fail if a terminal NUL is not present.
    ///
    /// The raw parse corresponds to `([^\x00]*)\x00`; that is, a possibly-empty run of non-NUL bytes followed by a single null byte, which is consumed but omitted from the parsed value)
    pub fn asciiz_string() -> Format {
        mk_ascii_string(chain(
            repeat(not_byte(0x00)),
            "chars",
            monad_seq(is_byte(0x00), compute(var("chars"))),
        ))
    }

    pub fn ascii_octal_digit() -> Format {
        hint(
            StyleHint::AsciiChar,
            Format::Byte(ByteSet::from(ASCII_OCTAL_RANGE)),
        )
    }

    pub fn ascii_decimal_digit() -> Format {
        hint(
            StyleHint::AsciiChar,
            Format::Byte(ByteSet::from(ASCII_DECIMAL_RANGE)),
        )
    }

    pub fn ascii_hex_lower() -> Format {
        hint(
            StyleHint::AsciiChar,
            Format::Byte(ByteSet::from(ASCII_HEX_LOWER)),
        )
    }

    pub fn ascii_hex_upper() -> Format {
        hint(
            StyleHint::AsciiChar,
            Format::Byte(ByteSet::from(ASCII_HEX_UPPER)),
        )
    }

    pub fn ascii_hex_any() -> Format {
        hint(
            StyleHint::AsciiChar,
            Format::Byte(ByteSet::from(ASCII_HEX_ANY)),
        )
    }

    /// Given a format that parses a single character (byte),
    /// returns a format that parses strings of those characters (which can be empty).
    pub fn string_of(char_f: Format) -> Format {
        hint(StyleHint::AsciiStr, repeat(char_f))
    }

    /// Given a format that parses a single character (byte) and a constant length,
    /// returns a format that parses `char_f` exactly `len` times with a hint that
    /// it is nominally an ASCII string.
    pub fn fixed_len_string(char_f: Format, len: u32) -> Format {
        hint(StyleHint::AsciiStr, repeat_count(Expr::U32(len), char_f))
    }
}
pub use ascii::{
    VALID_ASCII, ascii_alpha, ascii_char, ascii_decimal_digit, ascii_hex_any, ascii_hex_lower,
    ascii_hex_upper, ascii_octal_digit, asciiz_string, fixed_len_string, string_of,
};

/// Helper for opaque byte-sequences that stand in for uninterpreted or delayed-interpretation
/// data.
pub fn opaque_bytes() -> Format {
    repeat(u8())
}

/// Helper function for [`Format::Phantom`].
pub fn phantom(format: Format) -> Format {
    Format::Phantom(Box::new(format))
}

// SECTION - helpers related to the embedded `numeric` model
/// Helper function for [`Format::Compute`] over [`Expr::Numeric`].
pub fn compute_numeric(n_expr: NumExpr) -> Format {
    compute(numeric(n_expr))
}

/// Helper function for [`Expr::Numeric`].
pub fn numeric(n_expr: NumExpr) -> Expr {
    Expr::Numeric(Box::new(n_expr))
}

/// Helper function for parsing an integer value using a given Format, and compuing a derived expression based on it.
pub fn map_numeric(f: Format, ident: &'static str, mapped: NumExpr) -> Format {
    chain(f, ident, compute_numeric(mapped))
}

/// Polymorphic (auto-rep) zero-value within the embedded `numeric` model.
///
/// # Notes
///
/// Should only be used in contexts where the type-inference over the overall expression or format is
/// guaranteed to resolve it to a specific numeric type, as it does not have an inherent type on its own and will
/// cause a type-inference failure if it is not resolved by the context.
pub fn poly_zero() -> Expr {
    poly_const::<u8>(0)
}

/// General constructor for polymorphic (auto-rep) numeric constants within the embedded `numeric` model.
///
/// # Notes
///
/// Should only be used in contexts where the type-inference over the overall expression or format is
/// guaranteed to resolve it to a specific numeric type, as it does not have an inherent type on its own and will
/// cause a type-inference failure if it is not resolved by the context.
pub fn poly_const<N>(n: N) -> Expr
where
    num_bigint::BigInt: From<N>,
{
    numeric(num::auto_const(n))
}
// !SECTION

// SECTION - error marshalling

/// Helper for [`Format::Permit`], which downgrades errors in the interior format to warnings,
/// and substitutes in a custom value if the parse did not succeed.
///
/// The ValueType of the format and the replacement value must be the same.
pub fn permit(format: Format, if_error: Expr) -> Format {
    Format::Permit(Box::new(format), Box::new(if_error))
}

/// Helper for [`Format::Enforce`], which upgrades warnings to errors in the interior format.
#[cfg(feature = "format_enforce")]
pub fn enforce(format: Format) -> Format {
    Format::Enforce(Box::new(format))
}
// !SECTION

/// Given a base expression and a mapping from single-value patterns to variant names (along with an optional label for an unknown-value catch-all),
/// yields an expression that matches on the base expression and interprets it as the implied enum.
pub fn interpret_as_enum<const N: usize>(
    expr: Expr,
    mapping: [(Pattern, &'static str); N],
    fallthrough: Option<&'static str>,
) -> Expr {
    expr_match(
        expr,
        mapping
            .into_iter()
            .map(|(pat, vname)| (pat, variant(vname, Expr::UNIT)))
            .chain(fallthrough.map(|vname| {
                (
                    Pattern::Binding(Label::Borrowed("other")),
                    variant(vname, var("other")),
                )
            })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FormatModule;

    #[test]
    fn is_ascii_char_sanity() {
        let module = FormatModule::new();

        assert!(ascii_char().is_ascii_char_format(&module));
        assert!(ascii_alpha().is_ascii_char_format(&module));
        assert!(!u8().is_ascii_char_format(&module));
    }

    fn decode_record_helper(f: &Format, input: &[u8]) -> crate::decoder::Value {
        let module = FormatModule::new();
        let program = crate::decoder::Compiler::compile_program(&module, f).unwrap();
        program.run(crate::read::ReadCtxt::new(input)).unwrap().0
    }

    /// `record_auto` keeps every persisted field (counting the persisted fields must not consume them).
    #[test]
    fn record_auto_keeps_persisted_fields() {
        let f = record_auto([("a", u8()), ("_tmp", u8()), ("__skip", u8()), ("b", u8())]);
        let expected = crate::decoder::Value::Record(vec![
            (Label::Borrowed("a"), crate::decoder::Value::U8(1)),
            (Label::Borrowed("b"), crate::decoder::Value::U8(4)),
        ]);
        assert_eq!(decode_record_helper(&f, &[1, 2, 3, 4]), expected);
    }

    /// A text hint on the one field kept by a `specialize_singletons` record, or on the first
    /// format of `followed_by`, moves to the format as a whole.
    #[test]
    fn singleton_records_keep_text_hints() {
        for style in [
            StyleHint::AsciiStr,
            StyleHint::AsciiChar,
            StyleHint::UTF8Str,
        ] {
            let text = || u8_raw().with_hint(style.clone());
            let record = record_ext([(None, is_byte(b'(')), (Some(("x", true)), text())], true);
            assert_eq!(record.get_hint(), Some(&style));
            let followed = followed_by(text(), is_byte(0));
            assert_eq!(followed.get_hint(), Some(&style));
        }
        assert_eq!(followed_by(u8_raw(), is_byte(0)).get_hint(), None);
        let rec = || record_auto([("a", u8_raw())]);
        assert_eq!(followed_by(rec(), is_byte(0)).get_hint(), None);
    }

    /// Neither `cons` nor `snoc` shadows its caller's variables in the formats it is given.
    #[test]
    fn cons_and_snoc_are_hygienic() {
        use crate::decoder::Value;

        let names = ["x", "xs", "tuple_var"];
        let seq = |bytes: &[u8]| {
            Value::Seq(crate::decoder::SeqKind::Strict(
                bytes.iter().copied().map(Value::U8).collect(),
            ))
        };
        for name in names {
            // one byte (2), bound as `name`, is the length of a later part
            let run = || repeat_count(var(name), u8());
            let same = || where_lambda(u8(), "b", expr_eq(var("b"), var(name)));
            for (what, f, input, expected) in [
                ("cons", cons(u8(), run()), &[2, 5, 6, 7][..], &[5, 6, 7][..]),
                ("cons head", cons(same(), run()), &[2, 2, 6, 7], &[2, 6, 7]),
                ("snoc", snoc(run(), same()), &[2, 5, 6, 2], &[5, 6, 2]),
            ] {
                let module = FormatModule::new();
                let f = chain(u8(), name, f);
                let program = crate::decoder::Compiler::compile_program(&module, &f).unwrap();
                let (value, rest) = program
                    .run(crate::read::ReadCtxt::new(input))
                    .unwrap_or_else(|e| panic!("{what} under `{name}`: {e:?}"));
                let value = value.coerce_mapped_value().into_inner().clone();
                assert_eq!(value, seq(expected), "{what} under `{name}`");
                assert_eq!(rest.remaining().len(), 0, "{what} under `{name}`");
            }
        }
    }

    /// `transfer_hint` applies its wrapper whether or not there is a hint to move.
    #[test]
    fn transfer_hint_always_wraps() {
        let wrap = |f| transfer_hint(f, |f, h| h(Format::SkipTo(Box::new(f))));
        assert!(matches!(wrap(u8_raw()), Format::SkipTo(_)));
        let hinted = wrap(u8_raw().with_hint(StyleHint::AsciiChar));
        let Format::Hint(StyleHint::AsciiChar, inner) = hinted else {
            panic!("hint was not moved: {hinted:?}");
        };
        assert!(matches!(*inner, Format::SkipTo(f) if f.get_hint().is_none()));
    }

    /// An integer-read's hint says how many bytes its format reads, which `FixedFormat` arrays
    /// rely on, so it must not move to a format that reads more than that.
    #[test]
    fn integer_hints_are_not_transferred() {
        let mut module = FormatModule::new();
        let f = module.define_format("test.padded", followed_by(u16be(), is_byte(0)));
        let shape = crate::fixed::analyze_fixed_shape(&module, f);
        assert!(shape.is_err(), "reads 3 bytes, but taken for {shape:?}");
    }

    fn u8_raw() -> Format {
        Format::ANY_BYTE
    }

    /// With `specialize_singletons`, a record with exactly one persisted field yields that field's value.
    #[test]
    fn record_ext_singleton_yields_its_field() {
        let f = record_ext(
            [
                (None, is_byte(b'(')),
                (Some((Label::Borrowed("x"), true)), u8()),
                (None, is_byte(b')')),
            ],
            true,
        );
        assert_eq!(
            decode_record_helper(&f, b"(A)"),
            crate::decoder::Value::U8(b'A')
        );
    }
}
