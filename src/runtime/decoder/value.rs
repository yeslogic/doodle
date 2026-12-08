use std::borrow::Cow;
use std::rc::Rc;

use anyhow::{Result as AResult, anyhow};
use num_bigint::BigInt;
use serde::Serialize;

use crate::error::EvalError;
use crate::numeric::core::{
    Expr as NumExpr, MachineRep, NumRep, Strict, TypedConst, Value as NumValue,
};
use crate::{Arith, IntRel, IntoLabel, Label, Pattern, UnaryOp};

use super::eval::EvalValue;
use super::{
    MultiScope, Scope,
    seq_kind::{SeqKind, ValueSeq},
};

impl From<NumValue> for Value {
    fn from(value: NumValue) -> Self {
        let NumValue::Const(c) = value;
        Value::Numeric(Rc::new(c))
    }
}

impl Value {
    /// Wraps a machine-int constant as a `Value::Numeric`, tagged with the `MachineRep`
    /// implied by its source type (via `TypedConst`'s `From<{u,i}{8,16,32,64}>` impls).
    ///
    /// This matches the representation already produced by the `helper::base::i8`/`i16be`/
    /// `i32be`/`i64be` Format constructors -- see `BASEKIND_EXTENSION.md` for why the
    /// signed-`BaseKind` read path mirrors rather than replaces that existing path.
    ///
    /// Note that for unsigned machine-ints the canonical runtime representation is
    /// `Value::U8`/`U16`/`U32`/`U64`, not this constructor.
    pub(crate) fn numeric_const(c: impl Into<TypedConst>) -> Value {
        Value::Numeric(Rc::new(c.into()))
    }
}

/// Maps `core::numeric::StrictValue` to `Value`, returning an error if the value is flagged
/// as having temporarily overflowed/underflowed its instantaneous NumRep.
#[cfg_attr(not(feature = "expr_eval_strict_numeric"), expect(dead_code))]
pub(crate) fn strict_to_value(src: &NumExpr, value: Strict<NumValue>) -> AResult<Value> {
    Ok(Value::from(value.get_strict_or_else(|v| {
        Err(anyhow!(
            "numeric evaluation produced unrepresentable value: {src} -> {v}"
        ))
    })?))
}

#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
#[serde(tag = "tag", content = "data")]
pub enum Value {
    Bool(bool),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    Char(char),
    // TODO[epic=embedded-num] - implement proper support for Numeric
    Numeric(Rc<TypedConst>),
    View {
        offset: usize,
    },
    PhantomData,
    // REVIEW - should EnumFromTo be considered a flat value?
    EnumFromTo(std::ops::Range<usize>, IntTag),
    // vvvv Non-flat values vvvv
    Option(Option<Box<Value>>),
    Tuple(Vec<Value>),
    Record(Vec<(Label, Value)>),
    Variant(Label, Box<Value>),
    Seq(SeqKind<Value>),
    /// Mapped: (Raw Preimage Value, Mapped Nominal Value)
    Mapped(Box<Value>, Box<Value>),
    /// Branch: (Branch Index, Nominal Value)
    Branch(usize, Box<Value>),
    /// Wrapper to indicate whether a value was parsed successfully, or generated from a fallback `Expr`, for a Decoder within a `Permit` context.
    Permit(Result<Box<Value>, Option<Box<Value>>>),
}

/// Element-type of a [`Value::EnumFromTo`] range, taken from the runtime type of its evaluated start-bound.
///
/// Unsigned `Numeric` bounds are collapsed into the corresponding native tag, so that only signed
/// or auto-rep bounds yield `Value::Numeric` elements.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize)]
pub enum IntTag {
    U8,
    U16,
    U32,
    U64,
    I8,
    I16,
    I32,
    I64,
    Auto,
}

impl IntTag {
    /// Returns the appropriate display-string to use for suffixing int-tag to the display-form of the min/max bound of an `EnumFromTo` value.
    pub const fn to_static_str(&self) -> &'static str {
        match self {
            IntTag::U8 => "u8",
            IntTag::U16 => "u16",
            IntTag::U32 => "u32",
            IntTag::U64 => "u64",
            IntTag::I8 => "i8",
            IntTag::I16 => "i16",
            IntTag::I32 => "i32",
            IntTag::I64 => "i64",
            IntTag::Auto => "?",
        }
    }
}

impl std::fmt::Display for IntTag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.to_static_str())
    }
}

impl IntTag {
    /// Determines the `IntTag` of an integer-typed `Value`.
    ///
    /// # Panics
    ///
    /// Panics if the value is not an integer, as this is an invariant enforced by the type-checker.
    pub(crate) fn of(value: &Value) -> IntTag {
        match value {
            Value::U8(_) => IntTag::U8,
            Value::U16(_) => IntTag::U16,
            Value::U32(_) => IntTag::U32,
            Value::U64(_) => IntTag::U64,
            Value::Numeric(tc) => match tc.get_rep() {
                NumRep::Auto => IntTag::Auto,
                NumRep::Concrete(MachineRep::U8) => IntTag::U8,
                NumRep::Concrete(MachineRep::U16) => IntTag::U16,
                NumRep::Concrete(MachineRep::U32) => IntTag::U32,
                NumRep::Concrete(MachineRep::U64) => IntTag::U64,
                NumRep::Concrete(MachineRep::I8) => IntTag::I8,
                NumRep::Concrete(MachineRep::I16) => IntTag::I16,
                NumRep::Concrete(MachineRep::I32) => IntTag::I32,
                NumRep::Concrete(MachineRep::I64) => IntTag::I64,
            },
            other => panic!("value is not a number: {other:?}"),
        }
    }

    /// Checks that every element of `range` is representable under `self`, so that [`Self::mk`]
    /// cannot fail on any of them (e.g. a `U8` start-bound paired with an oversized end-bound).
    pub(crate) fn check_range(self, range: &std::ops::Range<usize>) -> Result<(), EvalError> {
        if range.is_empty() {
            return Ok(());
        }
        let last = range.end - 1;
        match self {
            IntTag::U8 => _ = u8::try_from(last)?,
            IntTag::U16 => _ = u16::try_from(last)?,
            IntTag::U32 => _ = u32::try_from(last)?,
            IntTag::U64 => _ = u64::try_from(last)?,
            IntTag::I8 => _ = i8::try_from(last)?,
            IntTag::I16 => _ = i16::try_from(last)?,
            IntTag::I32 => _ = i32::try_from(last)?,
            IntTag::I64 => _ = i64::try_from(last)?,
            IntTag::Auto => {}
        }
        Ok(())
    }

    /// Constructs the range-element `Value` for `n`.
    ///
    /// # Panics
    ///
    /// Panics if `n` is not representable under `self`, which [`Self::check_range`] rules out for
    /// any element of a range it accepted.
    pub(crate) fn mk(self, n: usize) -> Value {
        const CHECKED: &str = "range-element should be representable (see IntTag::check_range)";
        let signed =
            |rep: MachineRep| Value::Numeric(Rc::new(TypedConst::new(n, NumRep::Concrete(rep))));
        match self {
            IntTag::U8 => Value::U8(u8::try_from(n).expect(CHECKED)),
            IntTag::U16 => Value::U16(u16::try_from(n).expect(CHECKED)),
            IntTag::U32 => Value::U32(u32::try_from(n).expect(CHECKED)),
            IntTag::U64 => Value::U64(u64::try_from(n).expect(CHECKED)),
            IntTag::I8 => signed(MachineRep::I8),
            IntTag::I16 => signed(MachineRep::I16),
            IntTag::I32 => signed(MachineRep::I32),
            IntTag::I64 => signed(MachineRep::I64),
            IntTag::Auto => Value::Numeric(Rc::new(TypedConst::new(n, NumRep::Auto))),
        }
    }
}

impl Value {
    /// Returns `true` if and only if `self` is a fallback value generated by a parse-failure was accepted by `Format::Permit`.
    ///
    /// # Examples
    ///
    /// ```
    /// # use doodle::decoder::value::Value;
    /// // value-less fallback should be true
    /// let v = Value::Permit(Err(None));
    /// assert!(v.is_fallback());
    /// // value-full fallback should be true
    /// let v = Value::Permit(Err(Some(Box::new(Value::Bool(true)))));
    /// assert!(v.is_fallback());
    /// // non-fallback permit outcome should be false
    /// let v = Value::Permit(Ok(Box::new(Value::Bool(true))));
    /// assert!(!v.is_fallback());
    /// ```
    pub const fn is_fallback(&self) -> bool {
        matches!(self, Value::Permit(Err(..)))
    }
}

/// Pairs a coerced value (typically a `Value` or `&Value`) with a flag recording whether
/// producing it required looking through a `Value::Permit(Err(Some(_)))`, i.e. a fallback
/// substituted in place of a decode failure permitted by `Format::Permit`.
///
/// This exists to let coercion helpers (see [`Value::coerce_mapped_value`] and
/// [`Value::extract_mapped_value`]) unwrap `Permit`-wrapped fallback values transparently, so
/// that shape-matching code written before `Permit` existed does not need to special-case it or
/// panic, without silently discarding the fact that a fallback was involved for the callers that
/// do care to check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Coerced<T> {
    value: T,
    is_fallback: bool,
}

impl<T> Coerced<T> {
    /// Wraps `value` as a non-fallback (`is_fallback = false`) result.
    pub const fn pure(value: T) -> Self {
        Coerced {
            value,
            is_fallback: false,
        }
    }

    /// Wraps `value` as a fallback (`is_fallback = true`) result, i.e. one that was found behind
    /// a `Value::Permit(Err(Some(_)))`.
    pub const fn fallback(value: T) -> Self {
        Coerced {
            value,
            is_fallback: true,
        }
    }

    /// Constructs a `Coerced` from its constituent parts directly.
    pub const fn new(value: T, is_fallback: bool) -> Self {
        Coerced { value, is_fallback }
    }

    /// Returns `true` if and only if producing the wrapped value required looking through a
    /// `Value::Permit(Err(Some(_)))`.
    pub const fn is_fallback(&self) -> bool {
        self.is_fallback
    }

    /// Discards the fallback-tracking bit and returns the underlying value.
    pub fn into_inner(self) -> T {
        self.value
    }

    /// Decomposes into the underlying value and the fallback-tracking bit.
    pub fn into_parts(self) -> (T, bool) {
        (self.value, self.is_fallback)
    }

    /// Applies `f` to the underlying value, preserving the fallback-tracking bit.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Coerced<U> {
        Coerced {
            value: f(self.value),
            is_fallback: self.is_fallback,
        }
    }

    /// Converts a `Coerced<T>` into a `Coerced<&T>` borrowing the underlying value.
    ///
    /// (Named to avoid colliding with the inherent behavior of the blanket [`AsRef`] impl, which
    /// returns a bare `&T` rather than a `Coerced<&T>`.)
    pub fn borrowed(&self) -> Coerced<&T> {
        Coerced {
            value: &self.value,
            is_fallback: self.is_fallback,
        }
    }

    /// Combines `self` with another `Coerced` value via `f`, OR-ing together their
    /// fallback-tracking bits (i.e. the result is a fallback if either input was).
    pub fn combine<U, V>(self, other: Coerced<U>, f: impl FnOnce(T, U) -> V) -> Coerced<V> {
        Coerced {
            value: f(self.value, other.value),
            is_fallback: self.is_fallback || other.is_fallback,
        }
    }
}

impl<T> std::ops::Deref for Coerced<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> std::ops::DerefMut for Coerced<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.value
    }
}

impl<T> AsRef<T> for Coerced<T> {
    fn as_ref(&self) -> &T {
        &self.value
    }
}

impl<T> From<T> for Coerced<T> {
    /// Converts a bare value into a non-fallback `Coerced`, equivalent to [`Coerced::pure`].
    fn from(value: T) -> Self {
        Coerced::pure(value)
    }
}

const MAX_SEQ_LEN: usize = 64;

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Bool(b) => write!(f, "{b}"),
            Value::U8(i) => write!(f, "{i}"),
            Value::U16(i) => write!(f, "{i}"),
            Value::U32(i) => write!(f, "{i}"),
            Value::U64(i) => write!(f, "{i}"),
            Value::Char(c) => write!(f, "{c:?}"),
            Value::Numeric(n) => write!(f, "{n}"),
            Value::View { offset } => write!(f, "View[+{offset}]"),
            Value::EnumFromTo(r, tag) => write!(f, "{r:?}{tag}"),
            Value::Option(v) => match v {
                None => write!(f, "None"),
                Some(v) => write!(f, "Some({v})"),
            },
            Value::Tuple(vs) => {
                write!(
                    f,
                    "({})",
                    vs.iter()
                        .map(|v| v.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
            Value::Record(fields) => {
                write!(
                    f,
                    "{{ {} }}",
                    fields
                        .iter()
                        .map(|(f, v)| format!("{f}: {v}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
            Value::Variant(label, value) => {
                write!(f, "`{label}({value})")
            }
            Value::Seq(s_kind) => match s_kind {
                SeqKind::Dup(n, v) => write!(f, "[{v}; {n}]"),
                SeqKind::Strict(vs) => {
                    if vs.len() > MAX_SEQ_LEN {
                        write!(f, "[...; {}]", vs.len())
                    } else {
                        write!(
                            f,
                            "[{}]",
                            vs.iter()
                                .map(|v| v.to_string())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    }
                }
            },
            Value::Mapped(orig, image) => {
                write!(f, "({orig} => {image})")
            }
            Value::Branch(n, value) => write!(f, "({n} :~ {value})"),
            Value::PhantomData => write!(f, "PHANTOM_DATA"),
            // REVIEW[epic=permit] - should the display-form of Permit(Ok(_)) be transparent?
            Value::Permit(Ok(value)) => write!(f, "{value}"),
            Value::Permit(Err(Some(v))) => write!(f, "ERROR_FALLBACK({v})"),
            Value::Permit(Err(None)) => write!(f, "ERROR_FALLBACK"),
        }
    }
}

impl Value {
    /// Internal helper for [`EvalValue::tuple_proj_raw`].
    fn _tuple_proj(&self, index: usize) -> &Value {
        match self {
            Value::Tuple(vs) => &vs[index],
            Value::Permit(Err(None)) => self,
            _ => panic!("expected tuple"),
        }
    }

    /// Internal helper for [`EvalValue::record_proj_raw`].
    fn _record_proj(&self, label: &str) -> &Value {
        match self {
            Value::Record(fields) => match fields.iter().find(|(l, _)| label == l) {
                Some((_, v)) => v,
                None => panic!("{label} not found in record"),
            },
            other => panic!("expected record, found {other:?}"),
        }
    }

    /// Returns `true` if `self` matches the numeric-literal `pattern` (`U8`..`U64`, `Int`, `ZConst` or `ZRange`).
    ///
    /// Shared by [`Value::matches_inner`] and `ParsedValue::matches_inner` (`loc_decoder`), so that both
    /// interpreters match numeric literals identically. In particular, a `NumRep::Auto` Numeric is
    /// compared against `U8(n)`..`U64(n)` by value (see [`TypedConst::pat_matches`]).
    ///
    /// # Panics
    ///
    /// Panics if `pattern` is not a numeric-literal pattern.
    pub(crate) fn matches_numeric_literal(&self, pattern: &Pattern) -> bool {
        match pattern {
            Pattern::U8(i0) => match self {
                Value::U8(i1) if i0 == i1 => true,
                Value::Numeric(n) => n.matches_u8(*i0),
                _ => false,
            },
            Pattern::U16(i0) => match self {
                Value::U16(i1) if i0 == i1 => true,
                Value::Numeric(n) => n.matches_u16(*i0),
                _ => false,
            },
            Pattern::U32(i0) => match self {
                Value::U32(i1) if i0 == i1 => true,
                Value::Numeric(n) => n.matches_u32(*i0),
                _ => false,
            },
            Pattern::U64(i0) => match self {
                Value::U64(i1) if i0 == i1 => true,
                Value::Numeric(n) => n.matches_u64(*i0),
                _ => false,
            },
            Pattern::Int(bounds) => match self {
                Value::U8(n) => bounds.contains(usize::from(*n)),
                Value::U16(n) => bounds.contains(usize::from(*n)),
                Value::U32(n) => bounds.contains(usize::try_from(*n).unwrap()),
                Value::U64(n) => bounds.contains(usize::try_from(*n).unwrap()),
                Value::Numeric(n) => n.matches_int_range(*bounds),
                _ => false,
            },
            Pattern::ZConst(z) => match self {
                Value::U8(n) => z == &BigInt::from(*n),
                Value::U16(n) => z == &BigInt::from(*n),
                Value::U32(n) => z == &BigInt::from(*n),
                Value::U64(n) => z == &BigInt::from(*n),
                Value::Numeric(n) => n.eq_num(z),
                _ => false,
            },
            Pattern::ZRange(range) => match self {
                Value::U8(n) => range.contains(&BigInt::from(*n)),
                Value::U16(n) => range.contains(&BigInt::from(*n)),
                Value::U32(n) => range.contains(&BigInt::from(*n)),
                Value::U64(n) => range.contains(&BigInt::from(*n)),
                Value::Numeric(n) => range.contains(n.as_raw_value()),
                _ => false,
            },
            _ => {
                unreachable!("matches_numeric_literal: not a numeric-literal pattern: {pattern:?}")
            }
        }
    }

    pub(crate) fn matches_inner<'a>(
        &'a self,
        scope: &mut MultiScope<'a>,
        pattern: &Pattern,
    ) -> bool {
        // Coerce through wrappers at every level, not just at the top (as `matches` does):
        // the elements of a sequence, tuple, variant or option may be wrapped too, e.g. each byte
        // of a sequence parsed by a `repeat` of a union is a `Branch`.
        let this = self.coerce_nominal_value();
        match pattern {
            Pattern::Binding(name) => {
                scope.push(name.clone(), self);
                true
            }
            Pattern::Wildcard => true,
            Pattern::Bool(b0) => matches!(this, Value::Bool(b1) if b0 == b1),
            Pattern::U8(..)
            | Pattern::U16(..)
            | Pattern::U32(..)
            | Pattern::U64(..)
            | Pattern::Int(..)
            | Pattern::ZConst(..)
            | Pattern::ZRange(..) => this.matches_numeric_literal(pattern),
            Pattern::Char(c0) => matches!(this, Value::Char(c1) if c0 == c1),
            Pattern::Tuple(ps) => match this {
                Value::Tuple(vs) if ps.len() == vs.len() => {
                    for (p, v) in Iterator::zip(ps.iter(), vs.iter()) {
                        if !v.matches_inner(scope, p) {
                            return false;
                        }
                    }
                    true
                }
                _ => false,
            },
            Pattern::Seq(ps) => match this {
                Value::Seq(vs) if ps.len() == vs.len() => {
                    for (p, v) in Iterator::zip(ps.iter(), vs.iter()) {
                        if !v.matches_inner(scope, p) {
                            return false;
                        }
                    }
                    true
                }
                _ => false,
            },
            Pattern::Variant(label0, p) => match this {
                Value::Variant(label1, v) if label0 == label1 => v.matches_inner(scope, p),
                _ => false,
            },
            Pattern::Option(None) => matches!(this, Value::Option(None)),
            Pattern::Option(Some(p)) => match this {
                Value::Option(Some(v)) => v.matches_inner(scope, p),
                _ => false,
            },
        }
    }

    /// Given a `Value` and a `Pattern` to attempt to match it to, returns `Some(new_scope)` if
    /// the Value satisfies the pattern-match (where `new_scope` is a possibly-updated version of
    /// `scope` that contains all new bindings produced through the pattern-match), and `None`
    /// if it does not match the pattern in question.
    ///
    /// Used for `Decoder::Match`, `Decoder::Destructure`, and evaluation of `Expr::Match`.
    pub(crate) fn matches<'a>(
        &'a self,
        scope: &'a Scope<'a>,
        pattern: &Pattern,
    ) -> Option<MultiScope<'a>> {
        let mut pattern_scope = MultiScope::new(scope);
        self.coerce_nominal_value()
            .matches_inner(&mut pattern_scope, pattern)
            .then_some(pattern_scope)
    }

    /// Higher-level version of [`Self::coerce_mapped_value`] that also unwraps any `Value::Permit(Err)`
    /// for pattern-matching purposes.
    pub fn coerce_nominal_value(&self) -> &Self {
        match self {
            Value::Permit(Ok(v)) => v.coerce_nominal_value(),
            Value::Permit(Err(Some(v))) => v.coerce_nominal_value(),
            Value::Permit(Err(None)) => &Value::Permit(Err(None)),
            Value::Mapped(_orig, v) => v.coerce_nominal_value(),
            Value::Branch(_n, v) => v.coerce_nominal_value(),
            v => v,
        }
    }

    /// Reduces any referenced `Value` to its underlying nominal value, by recursively unwrapping any
    /// `Value::Branch`, `Value::Permit(Ok(v))`, `Value::Mapped` encompassing it.
    pub fn coerce_mapped_value(&self) -> Coerced<&Self> {
        match self {
            Value::Mapped(_orig, v) => v.coerce_mapped_value(),
            Value::Branch(_n, v) => v.coerce_mapped_value(),
            Value::Permit(p) => match p {
                Ok(v) => v.coerce_mapped_value(),
                Err(Some(v)) => {
                    let ret = v.coerce_mapped_value();
                    Coerced::fallback(ret.into_inner())
                }
                Err(None) => Coerced::pure(self),
            },
            v => Coerced::pure(v),
        }
    }

    /// Like [`Self::coerce_mapped_value`], but for owned values rather than borrowed ones.
    pub fn extract_mapped_value(self) -> Coerced<Self> {
        match self {
            Value::Mapped(_orig, v) => v.extract_mapped_value(),
            Value::Branch(_n, v) => v.extract_mapped_value(),
            Value::Permit(p) => match p {
                Ok(v) => v.extract_mapped_value(),
                Err(Some(v)) => {
                    let ret = v.extract_mapped_value();
                    Coerced::fallback(ret.into_inner())
                }
                Err(None) => Coerced::pure(Value::Permit(Err(None))),
            },
            v => Coerced::pure(v),
        }
    }

    pub(crate) fn get_sequence(&self) -> Option<ValueSeq<'_, Self>> {
        match self {
            Value::Seq(elts) => Some(ValueSeq::ValueSeq(elts)),
            Value::EnumFromTo(range, tag) => Some(ValueSeq::IntRange(range.clone(), *tag)),
            _ => None,
        }
    }

    pub(crate) fn is_boolean(&self) -> bool {
        matches!(self.coerce_nominal_value(), Value::Bool(_))
    }
}

impl EvalValue for Value {
    fn from_evaluated(v: Value) -> Self {
        v
    }

    fn from_evaluated_seq(vs: SeqKind<Self>) -> Self {
        Value::Seq(vs)
    }

    fn clone_into_value(&self) -> Value {
        self.clone()
    }

    fn coerce_mapped_value(&self) -> Coerced<&Self> {
        // Calls the inherent `Value::coerce_mapped_value` above (inherent methods take priority
        // over trait methods in resolution), which already returns `Coerced<&Self>`.
        self.coerce_mapped_value()
    }

    fn extract_mapped_value(self) -> Value {
        // Likewise calls the inherent `Value::extract_mapped_value` (owned, no-clone unwrap).
        self.extract_mapped_value().into_inner()
    }

    fn tuple_proj_raw(&self, index: usize) -> &Self {
        self._tuple_proj(index)
    }

    fn record_proj_raw(&self, label: &str) -> &Self {
        self._record_proj(label)
    }

    fn get_sequence(&self) -> Option<ValueSeq<'_, Self>> {
        self.get_sequence()
    }

    fn collect_fields(fields: Vec<(Label, Self)>) -> Self {
        Value::record(fields)
    }

    fn lift_option(opt: Option<Self>) -> Self {
        Value::Option(opt.map(Box::new))
    }

    fn matches<'a>(&'a self, scope: &'a Scope<'a>, pattern: &Pattern) -> Option<MultiScope<'a>> {
        self.matches(scope, pattern)
    }
}

impl Value {
    pub const UNIT: Value = Value::Tuple(Vec::new());

    pub fn record<Name: IntoLabel>(fields: impl IntoIterator<Item = (Name, Value)>) -> Value {
        Value::Record(
            fields
                .into_iter()
                .map(|(label, value)| (label.into(), value))
                .collect(),
        )
    }

    pub fn variant(label: impl IntoLabel, value: impl Into<Box<Value>>) -> Value {
        Value::Variant(label.into(), value.into())
    }

    /// Converts any compatible numeric-typed `Value` to a `usize`, returning `Err` if the number is not
    /// representable as one (e.g. a negative or oversized `Numeric`).
    ///
    /// # Panics
    ///
    /// Panics if the value is not numeric at all, as this is an invariant enforced by the type-checker.
    pub(crate) fn try_as_usize(&self) -> Result<usize, EvalError> {
        Ok(match self {
            Value::U8(n) => usize::from(*n),
            Value::U16(n) => usize::from(*n),
            Value::U32(n) => usize::try_from(*n)?,
            Value::U64(n) => usize::try_from(*n)?,
            Value::Numeric(tc) => tc.as_usize()?,
            other => panic!("value is not a number: {other:?}"),
        })
    }

    /// The value of `Format::Pos` at buffer offset `offset`.
    ///
    /// This is an Auto Numeric, matching registration's `NumericHole` typing of `Pos`: it takes the type of
    /// whatever native operand it meets, rather than always being a native `U64`.
    pub(crate) fn from_pos(offset: usize) -> Value {
        Value::Numeric(Rc::new(TypedConst::new_auto(offset)))
    }

    /// The value of `Expr::SeqLength` for a sequence of `len` elements.
    ///
    /// Like [`Value::from_pos`], this is an Auto Numeric, matching registration's `NumericHole` typing of
    /// `SeqLength`.
    pub(crate) fn from_seq_len(len: usize) -> Value {
        Value::Numeric(Rc::new(TypedConst::new_auto(len)))
    }

    /// Takes two (borrowed) `Value`s and coerces any `Numeric` paired with a native integer into
    /// the same variant as its co-term, returning the pair in the original order.
    ///
    /// `(Numeric, Numeric)` is returned as-is since there is no unambiguous variant to collapse them to.
    ///
    /// Any term other than `Numeric` is returned as-is.
    ///
    /// # Errors
    ///
    /// Returns an error if `TypedConst::get_as_unsigned` errors, or if either term is not recognized
    /// as an integer-typed `Value`.
    pub(crate) fn to_uniform_integer_pair<'a, 'b>(
        left: &'a Value,
        right: &'b Value,
    ) -> Result<(Cow<'a, Value>, Cow<'b, Value>), anyhow::Error> {
        match (left, right) {
            (Value::U8(_), Value::U8(_))
            | (Value::U16(_), Value::U16(_))
            | (Value::U32(_), Value::U32(_))
            | (Value::U64(_), Value::U64(_))
            | (Value::Numeric(_), Value::Numeric(_)) => {
                Ok((Cow::Borrowed(left), Cow::Borrowed(right)))
            }
            (Value::U8(_), Value::Numeric(n)) => {
                let r = n.get_as_unsigned::<u8>()?;
                Ok((Cow::Borrowed(left), Cow::Owned(Value::U8(r))))
            }
            (Value::Numeric(n), Value::U8(_)) => {
                let l = n.get_as_unsigned::<u8>()?;
                Ok((Cow::Owned(Value::U8(l)), Cow::Borrowed(right)))
            }
            (Value::U16(_), Value::Numeric(n)) => {
                let r = n.get_as_unsigned::<u16>()?;
                Ok((Cow::Borrowed(left), Cow::Owned(Value::U16(r))))
            }
            (Value::Numeric(n), Value::U16(_)) => {
                let l = n.get_as_unsigned::<u16>()?;
                Ok((Cow::Owned(Value::U16(l)), Cow::Borrowed(right)))
            }
            (Value::U32(_), Value::Numeric(n)) => {
                let r = n.get_as_unsigned::<u32>()?;
                Ok((Cow::Borrowed(left), Cow::Owned(Value::U32(r))))
            }
            (Value::Numeric(n), Value::U32(_)) => {
                let l = n.get_as_unsigned::<u32>()?;
                Ok((Cow::Owned(Value::U32(l)), Cow::Borrowed(right)))
            }
            (Value::U64(_), Value::Numeric(n)) => {
                let r = n.get_as_unsigned::<u64>()?;
                Ok((Cow::Borrowed(left), Cow::Owned(Value::U64(r))))
            }
            (Value::Numeric(n), Value::U64(_)) => {
                let l = n.get_as_unsigned::<u64>()?;
                Ok((Cow::Owned(Value::U64(l)), Cow::Borrowed(right)))
            }
            _ => Err(anyhow::anyhow!(
                "to_uniform_integer pair called on pair with non-integer element: ({left:?}, {right:?})"
            )),
        }
    }

    /// Unwraps `Value::U8` and returns the contained value, or panics if the value is not `Value::U8`.
    pub(crate) fn get_as_u8(&self) -> u8 {
        match self {
            Value::U8(n) => *n,
            Value::U16(..) | Value::U32(..) | Value::U64(..) => panic!(
                "value is numeric but not u8 (this may be a soft error, or even success, in future)"
            ),
            Value::Numeric(tc) => tc.get_as_u8().unwrap(),
            _ => panic!("value is not a number"),
        }
    }

    /// Converts any fixed-width integer `Value` (including `Numeric`) to a `U8`, returning `Err`
    /// if the value does not fit. A `Numeric` operand converts purely by value, irrespective of
    /// its declared `NumRep` (see [`crate::numeric::core::TypedConst::as_native`]).
    ///
    /// # Panics
    ///
    /// Panics if the value is not an integer, as this is an invariant enforced by the type-checker.
    pub(crate) fn cast_to_u8(self) -> Result<Value, EvalError> {
        Ok(Value::U8(match self {
            Value::U8(x) => x,
            Value::U16(x) => u8::try_from(x)?,
            Value::U32(x) => u8::try_from(x)?,
            Value::U64(x) => u8::try_from(x)?,
            Value::Numeric(n) => n.as_native::<u8>()?,
            x => panic!("cannot convert {x:?} to U8"),
        }))
    }

    /// As [`Self::cast_to_u8`], but to `U16`.
    pub(crate) fn cast_to_u16(self) -> Result<Value, EvalError> {
        Ok(Value::U16(match self {
            Value::U8(x) => u16::from(x),
            Value::U16(x) => x,
            Value::U32(x) => u16::try_from(x)?,
            Value::U64(x) => u16::try_from(x)?,
            Value::Numeric(n) => n.as_native::<u16>()?,
            x => panic!("cannot convert {x:?} to U16"),
        }))
    }

    /// As [`Self::cast_to_u8`], but to `U32`.
    pub(crate) fn cast_to_u32(self) -> Result<Value, EvalError> {
        Ok(Value::U32(match self {
            Value::U8(x) => u32::from(x),
            Value::U16(x) => u32::from(x),
            Value::U32(x) => x,
            Value::U64(x) => u32::try_from(x)?,
            Value::Numeric(n) => n.as_native::<u32>()?,
            x => panic!("cannot convert {x:?} to U32"),
        }))
    }

    /// As [`Self::cast_to_u8`], but to `U64`.
    pub(crate) fn cast_to_u64(self) -> Result<Value, EvalError> {
        Ok(Value::U64(match self {
            Value::U8(x) => u64::from(x),
            Value::U16(x) => u64::from(x),
            Value::U32(x) => u64::from(x),
            Value::U64(x) => x,
            Value::Numeric(n) => n.as_native::<u64>()?,
            x => panic!("cannot convert {x:?} to U64"),
        }))
    }

    /// Converts any fixed-width integer `Value` (including `Numeric`) to a `Char`, substituting
    /// `char::REPLACEMENT_CHARACTER` for any value that is not a Unicode scalar value. Returns
    /// `Err` only if the value does not fit in a `u32`. As with the other `cast_to_*` methods, a
    /// `Numeric` operand converts purely by value, irrespective of its declared `NumRep`.
    ///
    /// # Panics
    ///
    /// Panics if the value is not an integer, as this is an invariant enforced by the type-checker.
    pub(crate) fn cast_to_char(self) -> Result<Value, EvalError> {
        let code_point = match self {
            Value::U8(x) => u32::from(x),
            Value::U16(x) => u32::from(x),
            Value::U32(x) => x,
            Value::U64(x) => u32::try_from(x)?,
            Value::Numeric(n) => n.as_native::<u32>()?,
            _ => panic!("AsChar: expected U8, U16, U32, U64, or Numeric"),
        };
        Ok(Value::Char(
            char::from_u32(code_point).unwrap_or(char::REPLACEMENT_CHARACTER),
        ))
    }

    /// Unwraps a `Value::Tuple` of exactly `N` `Value::U8`s into an array of bytes.
    ///
    /// `ctx` names the calling operation, for the panic message.
    ///
    /// # Panics
    ///
    /// Panics if the value is not a tuple of `N` `U8`s, as this is an invariant enforced by the type-checker.
    pub(crate) fn unwrap_byte_array<const N: usize>(self, ctx: &str) -> [u8; N] {
        match <[Value; N]>::try_from(self.unwrap_tuple()) {
            Ok(values) => values.map(|v| match v {
                Value::U8(b) => b,
                other => panic!("{ctx}: expected a tuple of {N} U8s, found element {other:?}"),
            }),
            Err(values) => panic!(
                "{ctx}: expected a tuple of {N} U8s, found {} elements",
                values.len()
            ),
        }
    }

    pub(crate) fn unwrap_tuple(self) -> Vec<Value> {
        match self {
            Value::Tuple(values) => values,
            _ => panic!("value is not a tuple"),
        }
    }

    pub(crate) fn unwrap_bool(&self) -> bool {
        match self {
            Value::Bool(b) => *b,
            _ => panic!("value is not a bool"),
        }
    }
}

fn __rel<T>(rel: IntRel, left: T, right: T) -> bool
where
    T: Eq + Ord,
{
    match rel {
        IntRel::Eq => left == right,
        IntRel::Ne => left != right,
        IntRel::Gt => left > right,
        IntRel::Gte => left >= right,
        IntRel::Lt => left < right,
        IntRel::Lte => left <= right,
    }
}

/// The operator that failed in an [`ArithError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithOp {
    Binary(Arith),
    Unary(UnaryOp),
}

/// Error produced when checked integer arithmetic underflows, overflows, or divides by zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithError {
    Arith {
        op: ArithOp,
        type_name: &'static str,
    },
    FailedConvert(std::num::TryFromIntError),
}

impl From<std::convert::Infallible> for ArithError {
    fn from(err: std::convert::Infallible) -> Self {
        match err {}
    }
}

impl From<std::num::TryFromIntError> for ArithError {
    fn from(err: std::num::TryFromIntError) -> Self {
        ArithError::FailedConvert(err)
    }
}

impl std::fmt::Display for ArithError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Arith { op, type_name } => {
                write!(
                    f,
                    "arithmetic error: {op:?} on {type_name} underflowed, overflowed, or divided by zero"
                )
            }
            Self::FailedConvert(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for ArithError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ArithError::Arith { .. } => None,
            ArithError::FailedConvert(err) => Some(err),
        }
    }
}

fn __arith<T>(arith: Arith, left: T, right: T) -> Result<T, ArithError>
where
    T: num_traits::CheckedAdd,
    T: num_traits::CheckedSub,
    T: num_traits::CheckedMul,
    T: num_traits::CheckedDiv,
    T: num_traits::CheckedRem,
    T: num_traits::CheckedShl,
    T: num_traits::CheckedShr,
    T: TryInto<u32>,
    ArithError: From<<T as TryInto<u32>>::Error>,
    T: std::ops::BitOr<Output = T>,
    T: std::ops::BitAnd<Output = T>,
{
    let err = || ArithError::Arith {
        op: ArithOp::Binary(arith),
        type_name: std::any::type_name::<T>(),
    };
    match arith {
        Arith::Add => left.checked_add(&right).ok_or_else(err),
        Arith::Sub => left.checked_sub(&right).ok_or_else(err),
        Arith::Mul => left.checked_mul(&right).ok_or_else(err),
        Arith::Div => left.checked_div(&right).ok_or_else(err),
        Arith::Rem => left.checked_rem(&right).ok_or_else(err),
        Arith::Shl => left.checked_shl(right.try_into()?).ok_or_else(err),
        Arith::Shr => left.checked_shr(right.try_into()?).ok_or_else(err),
        Arith::BitOr => Ok(left | right),
        Arith::BitAnd => Ok(left & right),
        Arith::BoolOr | Arith::BoolAnd => unreachable!("bool ops should be handled separately"),
    }
}

fn __unary<T>(op: UnaryOp, value: T) -> Result<T, ArithError>
where
    T: num_traits::CheckedAdd,
    T: num_traits::CheckedSub,
    T: num_traits::One,
{
    let err = || ArithError::Arith {
        op: ArithOp::Unary(op),
        type_name: std::any::type_name::<T>(),
    };
    match op {
        UnaryOp::IntPred => value.checked_sub(&T::one()).ok_or_else(err),
        UnaryOp::IntSucc => value.checked_add(&T::one()).ok_or_else(err),
        UnaryOp::BoolNot => unreachable!("bool ops should be handled separately"),
    }
}

/// Value-level counterpart of [`__arith`] for a pair of `NumRep::Auto` operands, whose result is also `Auto`.
///
/// No width is imposed here: the result is checked against a concrete width wherever it next meets one.
/// Division by zero and shift amounts outside `0..64` are errors, the latter mirroring the widest native
/// `checked_shl`/`checked_shr`.
fn __arith_auto(arith: Arith, left: &BigInt, right: &BigInt) -> Result<BigInt, ArithError> {
    use num_traits::Zero;

    let err = || ArithError::Arith {
        op: ArithOp::Binary(arith),
        type_name: "auto",
    };
    let shift = || match u32::try_from(right) {
        Ok(n) if n < u64::BITS => Ok(n),
        _ => Err(err()),
    };
    match arith {
        Arith::Add => Ok(left + right),
        Arith::Sub => Ok(left - right),
        Arith::Mul => Ok(left * right),
        Arith::Div if right.is_zero() => Err(err()),
        Arith::Div => Ok(left / right),
        Arith::Rem if right.is_zero() => Err(err()),
        Arith::Rem => Ok(left % right),
        Arith::Shl => Ok(left << shift()?),
        Arith::Shr => Ok(left >> shift()?),
        Arith::BitOr => Ok(left | right),
        Arith::BitAnd => Ok(left & right),
        Arith::BoolOr | Arith::BoolAnd => unreachable!("bool ops should be handled separately"),
    }
}

impl Value {
    pub fn int_rel(rel: IntRel, left: Value, right: Value) -> Result<Value, EvalError> {
        match (left, right) {
            (Value::U8(l), Value::U8(r)) => Ok(Value::Bool(__rel(rel, l, r))),
            (Value::U16(l), Value::U16(r)) => Ok(Value::Bool(__rel(rel, l, r))),
            (Value::U32(l), Value::U32(r)) => Ok(Value::Bool(__rel(rel, l, r))),
            (Value::U64(l), Value::U64(r)) => Ok(Value::Bool(__rel(rel, l, r))),
            (Value::Numeric(l), Value::Numeric(r)) => Ok(Value::Bool(TypedConst::rel(rel, &l, &r))),
            (Value::Numeric(ref num), Value::U8(r)) => {
                let l = num.as_native::<u8>()?;
                Ok(Value::Bool(__rel(rel, l, r)))
            }
            (Value::U8(l), Value::Numeric(ref num)) => {
                let r = num.as_native::<u8>()?;
                Ok(Value::Bool(__rel(rel, l, r)))
            }
            (Value::Numeric(ref num), Value::U16(r)) => {
                let l = num.as_native::<u16>()?;
                Ok(Value::Bool(__rel(rel, l, r)))
            }
            (Value::U16(l), Value::Numeric(ref num)) => {
                let r = num.as_native::<u16>()?;
                Ok(Value::Bool(__rel(rel, l, r)))
            }
            (Value::Numeric(ref num), Value::U32(r)) => {
                let l = num.as_native::<u32>()?;
                Ok(Value::Bool(__rel(rel, l, r)))
            }
            (Value::U32(l), Value::Numeric(ref num)) => {
                let r = num.as_native::<u32>()?;
                Ok(Value::Bool(__rel(rel, l, r)))
            }
            (Value::Numeric(ref num), Value::U64(r)) => {
                let l = num.as_native::<u64>()?;
                Ok(Value::Bool(__rel(rel, l, r)))
            }
            (Value::U64(l), Value::Numeric(ref num)) => {
                let r = num.as_native::<u64>()?;
                Ok(Value::Bool(__rel(rel, l, r)))
            }
            (left, right) => {
                panic!("cannot apply int-rel {rel:?} to (`{left:?}`, `{right:?}`)")
            }
        }
    }

    pub fn arith(arith: Arith, left: Value, right: Value) -> Result<Value, EvalError> {
        if matches!(arith, Arith::BoolOr | Arith::BoolAnd) {
            match (left, right) {
                (Value::Bool(l), Value::Bool(r)) => match arith {
                    Arith::BoolOr => Ok(Value::Bool(l || r)),
                    Arith::BoolAnd => Ok(Value::Bool(l && r)),
                    _ => unreachable!(),
                },
                (left, right) => {
                    panic!(
                        "cannot perform boolean operation on non-boolean operand-pair (`{left:?}`, `{right:?}`)"
                    );
                }
            }
        } else {
            match (left, right) {
                (Value::U8(l), Value::U8(r)) => Ok(__arith(arith, l, r).map(Value::U8)?),
                (Value::U16(l), Value::U16(r)) => Ok(__arith(arith, l, r).map(Value::U16)?),
                (Value::U32(l), Value::U32(r)) => Ok(__arith(arith, l, r).map(Value::U32)?),
                (Value::U64(l), Value::U64(r)) => Ok(__arith(arith, l, r).map(Value::U64)?),
                // `Arith`/`Unary` unify both operands' `ValueType` (see `TypedConst::get_as_unsigned`'s
                // doc comment), so a `Numeric` operand's declared `NumRep` is pinned to exactly its
                // sibling's concrete width in any sound tree - unlike `int_rel`/`AsCast`, which use
                // the rep-agnostic `as_native` instead. Extract via `get_as_unsigned`, then reuse the
                // existing checked `__arith` on the native pair.
                (Value::Numeric(ref n), Value::U8(r)) => {
                    let l = n.get_as_unsigned::<u8>()?;
                    Ok(__arith(arith, l, r).map(Value::U8)?)
                }
                (Value::U8(l), Value::Numeric(ref n)) => {
                    let r = n.get_as_unsigned::<u8>()?;
                    Ok(__arith(arith, l, r).map(Value::U8)?)
                }
                (Value::Numeric(ref n), Value::U16(r)) => {
                    let l = n.get_as_unsigned::<u16>()?;
                    Ok(__arith(arith, l, r).map(Value::U16)?)
                }
                (Value::U16(l), Value::Numeric(ref n)) => {
                    let r = n.get_as_unsigned::<u16>()?;
                    Ok(__arith(arith, l, r).map(Value::U16)?)
                }
                (Value::Numeric(ref n), Value::U32(r)) => {
                    let l = n.get_as_unsigned::<u32>()?;
                    Ok(__arith(arith, l, r).map(Value::U32)?)
                }
                (Value::U32(l), Value::Numeric(ref n)) => {
                    let r = n.get_as_unsigned::<u32>()?;
                    Ok(__arith(arith, l, r).map(Value::U32)?)
                }
                (Value::Numeric(ref n), Value::U64(r)) => {
                    let l = n.get_as_unsigned::<u64>()?;
                    Ok(__arith(arith, l, r).map(Value::U64)?)
                }
                (Value::U64(l), Value::Numeric(ref n)) => {
                    let r = n.get_as_unsigned::<u64>()?;
                    Ok(__arith(arith, l, r).map(Value::U64)?)
                }
                // Auto with Auto is computed by value, and the result stays Auto
                (Value::Numeric(l), Value::Numeric(r)) if l.is_abstract() && r.is_abstract() => {
                    let n = __arith_auto(arith, l.as_raw_value(), r.as_raw_value())?;
                    Ok(Value::Numeric(Rc::new(TypedConst::new_auto(n))))
                }
                (Value::Numeric(l), Value::Numeric(r)) => {
                    let x = l.get_rep();
                    let y = r.get_rep();
                    match x.unify(y) {
                        NumRep::Auto => {
                            panic!(
                                "cannot apply native-arith {arith:?} to mismatched (`{l:?}`, `{r:?}`)"
                            );
                        }
                        NumRep::Concrete(rep) => match rep {
                            MachineRep::U8 => Ok(__arith(
                                arith,
                                l.get_as_unsigned::<u8>()?,
                                r.get_as_unsigned::<u8>()?,
                            )
                            .map(Value::U8)?),
                            MachineRep::U16 => Ok(__arith(
                                arith,
                                l.get_as_unsigned::<u16>()?,
                                r.get_as_unsigned::<u16>()?,
                            )
                            .map(Value::U16)?),
                            MachineRep::U32 => Ok(__arith(
                                arith,
                                l.get_as_unsigned::<u32>()?,
                                r.get_as_unsigned::<u32>()?,
                            )
                            .map(Value::U32)?),
                            MachineRep::U64 => Ok(__arith(
                                arith,
                                l.get_as_unsigned::<u64>()?,
                                r.get_as_unsigned::<u64>()?,
                            )
                            .map(Value::U64)?),
                            MachineRep::I8
                            | MachineRep::I16
                            | MachineRep::I32
                            | MachineRep::I64 => {
                                panic!(
                                    "cannot apply native-arith {arith:?} to signed-rep (`{l:?}`, `{r:?}`)"
                                )
                            }
                        },
                    }
                }
                (left, right) => {
                    panic!("cannot apply arith {arith:?} to (`{left:?}`, `{right:?}`)")
                }
            }
        }
    }

    pub fn unary(op: UnaryOp, value: Value) -> Result<Value, EvalError> {
        match op {
            UnaryOp::BoolNot => match value {
                Value::Bool(b) => Ok(Value::Bool(!b)),
                _ => panic!("cannot apply bool-not to non-boolean operand (`{value:?}`)"),
            },
            op => match value {
                Value::U8(i) => Ok(Value::U8(__unary(op, i)?)),
                Value::U16(i) => Ok(Value::U16(__unary(op, i)?)),
                Value::U32(i) => Ok(Value::U32(__unary(op, i)?)),
                Value::U64(i) => Ok(Value::U64(__unary(op, i)?)),
                // Unlike `arith`, there's no sibling native operand to pin the target width from, so dispatch on `n`'s own declared `NumRep` instead.
                Value::Numeric(ref n) => match n.get_rep() {
                    NumRep::Concrete(MachineRep::U8) => {
                        Ok(Value::U8(__unary(op, n.get_as_unsigned::<u8>()?)?))
                    }
                    NumRep::Concrete(MachineRep::U16) => {
                        Ok(Value::U16(__unary(op, n.get_as_unsigned::<u16>()?)?))
                    }
                    NumRep::Concrete(MachineRep::U32) => {
                        Ok(Value::U32(__unary(op, n.get_as_unsigned::<u32>()?)?))
                    }
                    NumRep::Concrete(MachineRep::U64) => {
                        Ok(Value::U64(__unary(op, n.get_as_unsigned::<u64>()?)?))
                    }
                    // Auto is incremented/decremented by value, and the result stays Auto
                    NumRep::Auto => {
                        let n = match op {
                            UnaryOp::IntSucc => n.as_raw_value() + BigInt::from(1u8),
                            UnaryOp::IntPred => n.as_raw_value() - BigInt::from(1u8),
                            UnaryOp::BoolNot => {
                                unreachable!("bool ops should be handled separately")
                            }
                        };
                        Ok(Value::Numeric(Rc::new(TypedConst::new_auto(n))))
                    }
                    // There is no first-class Value for signed ints, and registration rejects signed operands
                    // to native IntSucc/IntPred.
                    // NOTE[epic=eval-panic] - this panic is tolerable because it cannot be triggered by data, only by misimplemented format definitions.
                    NumRep::Concrete(
                        MachineRep::I8 | MachineRep::I16 | MachineRep::I32 | MachineRep::I64,
                    ) => {
                        panic!(
                            "top-level unary operations should not be performed on raw-numeric with signed representation ({value:?})"
                        );
                    }
                },
                _ => panic!("cannot apply unary {op:?} to non-numeric operand (`{value:?}`)"),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::numeric::core::{MachineRep, NumRep};

    const ALL_RELS: [IntRel; 6] = [
        IntRel::Eq,
        IntRel::Ne,
        IntRel::Lt,
        IntRel::Gt,
        IntRel::Lte,
        IntRel::Gte,
    ];

    fn numeric<N>(n: N, rep: NumRep) -> Value
    where
        BigInt: From<N>,
    {
        Value::Numeric(Rc::new(TypedConst::new(n, rep)))
    }

    fn numeric_auto<N>(n: N) -> Value
    where
        BigInt: From<N>,
    {
        Value::Numeric(Rc::new(TypedConst::new_auto(n)))
    }

    fn int_rel_ok(rel: IntRel, left: Value, right: Value) -> Value {
        Value::int_rel(rel, left, right).unwrap()
    }

    /// Checks that `Value::int_rel` agrees, for every `IntRel` variant and both operand
    /// orderings, with the natural `i128` comparison of `l` and `r`.
    fn check_all_rels(left: &Value, right: &Value, l: i128, r: i128) {
        for &rel in &ALL_RELS {
            assert_eq!(
                int_rel_ok(rel, left.clone(), right.clone()),
                Value::Bool(__rel(rel, l, r)),
                "int_rel({rel:?}, {left:?}, {right:?})"
            );
            assert_eq!(
                int_rel_ok(rel, right.clone(), left.clone()),
                Value::Bool(__rel(rel, r, l)),
                "int_rel({rel:?}, {right:?}, {left:?})"
            );
        }
    }

    // ---- historically-supported, same-variant pairs ----

    #[test]
    fn u8_vs_u8() {
        check_all_rels(&Value::U8(5), &Value::U8(10), 5, 10);
        check_all_rels(&Value::U8(7), &Value::U8(7), 7, 7);
    }

    #[test]
    fn u16_vs_u16() {
        check_all_rels(&Value::U16(5), &Value::U16(1000), 5, 1000);
    }

    #[test]
    fn u32_vs_u32() {
        check_all_rels(&Value::U32(5), &Value::U32(100_000), 5, 100_000);
    }

    #[test]
    fn u64_vs_u64() {
        check_all_rels(
            &Value::U64(5),
            &Value::U64(10_000_000_000),
            5,
            10_000_000_000,
        );
    }

    #[test]
    fn numeric_vs_numeric_pure_value_comparison() {
        // Numeric vs Numeric compares raw values irrespective of `NumRep`, even when an
        // operand's value is not representable within its own nominal rep.
        check_all_rels(
            &numeric(5u8, NumRep::Concrete(MachineRep::U8)),
            &numeric_auto(10u64),
            5,
            10,
        );
        check_all_rels(
            &numeric(300i32, NumRep::Concrete(MachineRep::U8)),
            &numeric_auto(300i32),
            300,
            300,
        );
    }

    // ---- newly-supported: Numeric vs grammar-native machine ints ----

    #[test]
    fn numeric_u8_concrete_rep_vs_machine_u8() {
        check_all_rels(
            &numeric(5u8, NumRep::Concrete(MachineRep::U8)),
            &Value::U8(10),
            5,
            10,
        );
    }

    #[test]
    fn numeric_u16_concrete_rep_vs_machine_u16() {
        check_all_rels(
            &numeric(5u16, NumRep::Concrete(MachineRep::U16)),
            &Value::U16(1000),
            5,
            1000,
        );
    }

    #[test]
    fn numeric_u32_concrete_rep_vs_machine_u32() {
        check_all_rels(
            &numeric(5u32, NumRep::Concrete(MachineRep::U32)),
            &Value::U32(100_000),
            5,
            100_000,
        );
    }

    #[test]
    fn numeric_u64_concrete_rep_vs_machine_u64() {
        check_all_rels(
            &numeric(5u64, NumRep::Concrete(MachineRep::U64)),
            &Value::U64(10_000_000_000),
            5,
            10_000_000_000,
        );
    }

    #[test]
    fn numeric_auto_rep_vs_any_machine_width() {
        check_all_rels(&numeric_auto(5u8), &Value::U8(10), 5, 10);
        check_all_rels(&numeric_auto(5u8), &Value::U16(1000), 5, 1000);
        check_all_rels(&numeric_auto(5u8), &Value::U32(100_000), 5, 100_000);
        check_all_rels(
            &numeric_auto(5u8),
            &Value::U64(10_000_000_000),
            5,
            10_000_000_000,
        );
    }

    /// Regression test: `Lt`/`Gt`/`Lte`/`Gte` must not be evaluated with swapped operands
    /// when the `Numeric` value appears as the left-hand operand.
    #[test]
    fn numeric_left_operand_ordering_is_not_reversed() {
        let small = numeric(5u8, NumRep::Concrete(MachineRep::U8));
        let large = Value::U8(10);

        assert_eq!(
            int_rel_ok(IntRel::Lt, small.clone(), large.clone()),
            Value::Bool(true)
        );
        assert_eq!(
            int_rel_ok(IntRel::Gt, small.clone(), large.clone()),
            Value::Bool(false)
        );
        assert_eq!(
            int_rel_ok(IntRel::Lte, small.clone(), large.clone()),
            Value::Bool(true)
        );
        assert_eq!(
            int_rel_ok(IntRel::Gte, small.clone(), large.clone()),
            Value::Bool(false)
        );

        assert_eq!(
            int_rel_ok(IntRel::Lt, large.clone(), small.clone()),
            Value::Bool(false)
        );
        assert_eq!(
            int_rel_ok(IntRel::Gt, large.clone(), small.clone()),
            Value::Bool(true)
        );
    }

    // ---- error cases ----

    #[test]
    fn numeric_with_mismatched_concrete_rep_still_compares_by_value() {
        // Declared as U16-rep, but the raw value 5 fits fine in a u8: `int_rel` is purely
        // value-based (like `as_native`) and ignores the declared `NumRep` entirely. Regression
        // test: this used to error when `int_rel` called `get_as_unsigned`, which required the
        // declared rep to match the native operand's width.
        let left = numeric(5u8, NumRep::Concrete(MachineRep::U16));
        let right = Value::U8(5);
        assert_eq!(
            Value::int_rel(IntRel::Eq, left, right).unwrap(),
            Value::Bool(true)
        );
    }

    #[test]
    fn numeric_out_of_range_for_native_width_errs() {
        // 300 does not fit in u8 - a pure value/range failure, irrespective of the (irrelevant)
        // declared rep.
        let left = numeric(300i32, NumRep::Concrete(MachineRep::U8));
        let right = Value::U8(5);
        assert!(matches!(
            Value::int_rel(IntRel::Eq, left, right),
            Err(EvalError::NumericConvert(_))
        ));
    }

    #[test]
    fn numeric_auto_negative_vs_u8_errs() {
        // -1 cannot be converted to u8, even under `NumRep::Auto`
        let left = numeric_auto(-1i32);
        let right = Value::U8(5);
        assert!(matches!(
            Value::int_rel(IntRel::Eq, left, right),
            Err(EvalError::NumericConvert(_))
        ));
    }

    #[test]
    #[should_panic(expected = "cannot apply int-rel")]
    fn fully_unsupported_combination_panics() {
        int_rel_ok(IntRel::Eq, Value::Bool(true), Value::U8(1));
    }

    // ---- As*-cast support for Numeric (TypedConst) operands ----

    #[test]
    fn numeric_as_u8_ignores_declared_rep() {
        // Declared as U32-rep, but the value 0 fits fine in every native width - mirrors how
        // AsU8(Expr::U32(0)) already succeeds for native-grammar values regardless of source
        // width; the As*-casts are purely value-based, unlike int_rel's rep-aware coercion.
        let v = numeric(0u32, NumRep::Concrete(MachineRep::U32));
        assert_eq!(v.cast_to_u8().unwrap(), Value::U8(0));
    }

    #[test]
    fn numeric_as_u8_out_of_range_errs() {
        let v = numeric(300i32, NumRep::Concrete(MachineRep::U8));
        assert!(matches!(v.cast_to_u8(), Err(EvalError::NumericConvert(_))));
    }

    #[test]
    fn numeric_auto_as_u32_widens() {
        let v = numeric_auto(9u8);
        assert_eq!(v.cast_to_u32().unwrap(), Value::U32(9));
    }

    #[test]
    fn numeric_as_char_valid_codepoint() {
        let v = numeric_auto(65u8); // 'A'
        assert_eq!(v.cast_to_char().unwrap(), Value::Char('A'));
    }

    #[test]
    fn numeric_as_char_invalid_surrogate_uses_replacement() {
        let v = numeric_auto(0xD800u32);
        assert_eq!(
            v.cast_to_char().unwrap(),
            Value::Char(char::REPLACEMENT_CHARACTER)
        );
    }

    #[test]
    fn numeric_as_char_out_of_u32_range_errs() {
        let v = numeric(u64::MAX, NumRep::Concrete(MachineRep::U64));
        assert!(matches!(
            v.cast_to_char(),
            Err(EvalError::NumericConvert(_))
        ));
    }

    // ---- Arith support for Numeric (TypedConst) operands ----

    #[test]
    fn numeric_arith_matching_concrete_rep_both_orders() {
        let n = numeric(5u8, NumRep::Concrete(MachineRep::U8));
        assert_eq!(
            Value::arith(Arith::Add, n.clone(), Value::U8(10)).unwrap(),
            Value::U8(15)
        );
        assert_eq!(
            Value::arith(Arith::Add, Value::U8(10), n).unwrap(),
            Value::U8(15)
        );
    }

    #[test]
    fn numeric_arith_auto_rep_widens() {
        let n = numeric_auto(5u8);
        assert_eq!(
            Value::arith(Arith::Add, n, Value::U32(10)).unwrap(),
            Value::U32(15)
        );
    }

    #[test]
    fn numeric_arith_mismatched_concrete_rep_errs() {
        // Unlike `int_rel`/As-casts (value-only, via `as_native`), `arith` uses the rep-checking
        // `get_as_unsigned`: a declared U16-rep is incompatible with a native U8 operand even though
        // the raw value 5 would fit.
        let n = numeric(5u8, NumRep::Concrete(MachineRep::U16));
        assert!(matches!(
            Value::arith(Arith::Add, n, Value::U8(10)),
            Err(EvalError::NumericConvert(_))
        ));
    }

    #[test]
    fn numeric_arith_unrepresentable_errs() {
        // Declared as U8-rep, but the raw value doesn't fit in a u8 - caught by
        // `get_as_unsigned`'s representability check even though the rep nominally matches.
        let n = numeric(300i32, NumRep::Concrete(MachineRep::U8));
        assert!(matches!(
            Value::arith(Arith::Add, n, Value::U8(10)),
            Err(EvalError::NumericConvert(_))
        ));
    }

    #[test]
    fn numeric_arith_overflow_errs() {
        let n = numeric(250u8, NumRep::Concrete(MachineRep::U8));
        assert!(matches!(
            Value::arith(Arith::Add, n, Value::U8(10)),
            Err(EvalError::Arith(_))
        ));
    }

    #[test]
    fn numeric_arith_same_rep_resolves_to_native() {
        let l = numeric(1u8, NumRep::Concrete(MachineRep::U8));
        let r = numeric(2u8, NumRep::Concrete(MachineRep::U8));
        let res = Value::arith(Arith::Add, l, r);
        assert!(matches!(res, Ok(Value::U8(3))))
    }

    // ---- Unary support for Numeric (TypedConst) operands ----

    #[test]
    fn numeric_unary_concrete_rep_dispatches_on_own_width() {
        let n = numeric(5u8, NumRep::Concrete(MachineRep::U8));
        assert_eq!(Value::unary(UnaryOp::IntSucc, n).unwrap(), Value::U8(6));
    }

    #[test]
    fn numeric_unary_overflow_errs() {
        let n = numeric(u32::MAX, NumRep::Concrete(MachineRep::U32));
        assert!(matches!(
            Value::unary(UnaryOp::IntSucc, n),
            Err(EvalError::Arith(_))
        ));
    }

    #[test]
    fn numeric_unary_auto_rep_by_value() {
        assert_eq!(
            Value::unary(UnaryOp::IntSucc, numeric_auto(5u8)).unwrap(),
            numeric_auto(6u8)
        );
        // no width is imposed on Auto, so this is not an underflow
        assert_eq!(
            Value::unary(UnaryOp::IntPred, numeric_auto(0u8)).unwrap(),
            numeric_auto(-1i8)
        );
    }

    #[test]
    fn numeric_arith_auto_auto_by_value() {
        assert_eq!(
            Value::arith(Arith::Add, numeric_auto(5u8), numeric_auto(5u8)).unwrap(),
            numeric_auto(10u8)
        );
        assert_eq!(
            Value::arith(Arith::Add, numeric_auto(250u8), numeric_auto(10u8)).unwrap(),
            numeric_auto(260u16)
        );
        // the width is checked where the Auto result next meets a concrete type
        let sum = Value::arith(Arith::Add, numeric_auto(250u8), numeric_auto(10u8)).unwrap();
        assert!(matches!(
            Value::arith(Arith::Add, sum, Value::U8(0)),
            Err(EvalError::NumericConvert(_))
        ));
    }

    #[test]
    fn numeric_arith_auto_auto_errors() {
        assert!(matches!(
            Value::arith(Arith::Div, numeric_auto(5u8), numeric_auto(0u8)),
            Err(EvalError::Arith(_))
        ));
        assert!(matches!(
            Value::arith(Arith::Shl, numeric_auto(1u8), numeric_auto(64u8)),
            Err(EvalError::Arith(_))
        ));
        assert!(matches!(
            Value::arith(Arith::Shr, numeric_auto(1u8), numeric_auto(-1i8)),
            Err(EvalError::Arith(_))
        ));
    }

    #[test]
    fn numeric_auto_matches_u8_pattern_by_value() {
        assert!(numeric_auto(5u8).matches_numeric_literal(&Pattern::U8(5)));
        assert!(!numeric_auto(6u8).matches_numeric_literal(&Pattern::U8(5)));
        // a concrete rep must still match the pattern's width exactly
        let n = numeric(5u8, NumRep::Concrete(MachineRep::U16));
        assert!(!n.matches_numeric_literal(&Pattern::U8(5)));
    }

    #[test]
    #[should_panic(expected = "signed representation")]
    fn numeric_unary_signed_rep_panics() {
        let n = numeric(5i32, NumRep::Concrete(MachineRep::I32));
        let _ = Value::unary(UnaryOp::IntSucc, n);
    }
}
