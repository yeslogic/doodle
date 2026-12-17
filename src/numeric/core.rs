use std::collections::HashSet;
use std::marker::PhantomData;
use std::{borrow::Cow, cmp::Ordering};

use anyhow::{Result as AResult, anyhow};
use num_bigint::BigInt;
use num_traits::{One as _, Signed, ToPrimitive, Zero};
use serde::Serialize;

use crate::error::UnknownVarError;
use crate::scope::{EvalScope, VoidScope};
use crate::{IntRel, ValueType};
use crate::{Label, bounds::Bounds as UBounds};

pub type Number = BigInt;

pub const VOID: &'static VoidScope = &VoidScope;

/// Standalone ground operations on two numeric arguments
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BasicBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl BasicBinOp {
    pub const fn to_static_str(self) -> &'static str {
        match self {
            BasicBinOp::Add => "+",
            BasicBinOp::Sub => "-",
            BasicBinOp::Mul => "*",
            BasicBinOp::Div => "/",
            BasicBinOp::Rem => "%",
        }
    }
}

impl std::fmt::Display for BasicBinOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.to_static_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BasicUnaryOp {
    /// Arithmetic negation
    Negate,
    /// Absolute value
    AbsVal,
    /// The successor function over any integral type (behavior unspecified when applied to max_val)
    IntSucc,
    /// The predecessor function over any integral type (behavior unspecified when applied to min_val)
    IntPred,
}

impl BasicUnaryOp {
    pub const fn to_static_str(self) -> &'static str {
        match self {
            BasicUnaryOp::Negate => "~",
            BasicUnaryOp::AbsVal => "abs",
            BasicUnaryOp::IntSucc => "succ",
            BasicUnaryOp::IntPred => "pred",
        }
    }
}

impl std::fmt::Display for BasicUnaryOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.to_static_str())
    }
}

#[derive(Clone, Copy, PartialEq, PartialOrd, Eq, Ord, Debug, Hash)]
pub enum BitWidth {
    Bits8,
    Bits16,
    Bits32,
    Bits64,
}

macro_rules! from_proxy {
    ( $($t:ty => $v:ident),* $(,)? ) => {
        $(
            impl From<std::marker::PhantomData<$t>> for MachineRep {
                fn from(_: std::marker::PhantomData<$t>) -> Self {
                    Self::$v
                }
            }

            impl From<std::marker::PhantomData<$t>> for NumRep {
                fn from(_: std::marker::PhantomData<$t>) -> Self {
                    Self::$v
                }
            }
        )*
    };
}

// NOTE - Signed impls are currently unused but there is no reason to remove them
from_proxy! {
    i8 => I8,
    i16 => I16,
    i32 => I32,
    i64 => I64,
    u8 => U8,
    u16 => U16,
    u32 => U32,
    u64 => U64,
}

/// Machine-representation of a numeric value, consisting of its signedness
/// and its bit-width.
#[derive(Clone, Copy, PartialEq, PartialOrd, Eq, Ord, Debug, Hash)]
pub struct MachineRep {
    pub is_signed: bool,
    pub bit_width: BitWidth,
}

impl MachineRep {
    pub const I8: Self = MachineRep {
        is_signed: true,
        bit_width: BitWidth::Bits8,
    };
    pub const I16: Self = MachineRep {
        is_signed: true,
        bit_width: BitWidth::Bits16,
    };
    pub const I32: Self = MachineRep {
        is_signed: true,
        bit_width: BitWidth::Bits32,
    };
    pub const I64: Self = MachineRep {
        is_signed: true,
        bit_width: BitWidth::Bits64,
    };

    pub const U8: Self = MachineRep {
        is_signed: false,
        bit_width: BitWidth::Bits8,
    };
    pub const U16: Self = MachineRep {
        is_signed: false,
        bit_width: BitWidth::Bits16,
    };
    pub const U32: Self = MachineRep {
        is_signed: false,
        bit_width: BitWidth::Bits32,
    };
    pub const U64: Self = MachineRep {
        is_signed: false,
        bit_width: BitWidth::Bits64,
    };
}

impl MachineRep {
    /// Outputs a string representation of this machine-representation,
    /// suitable for value suffixing of numeric consts in Rust.
    pub const fn to_static_str(self) -> &'static str {
        if self.is_signed {
            match self.bit_width {
                BitWidth::Bits8 => "i8",
                BitWidth::Bits16 => "i16",
                BitWidth::Bits32 => "i32",
                BitWidth::Bits64 => "i64",
            }
        } else {
            match self.bit_width {
                BitWidth::Bits8 => "u8",
                BitWidth::Bits16 => "u16",
                BitWidth::Bits32 => "u32",
                BitWidth::Bits64 => "u64",
            }
        }
    }

    /// Returns `true` if every value of `other` is a valid value of `self`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use doodle::numeric::core::MachineRep;
    ///
    /// assert!(MachineRep::U32.is_superset(MachineRep::U32));
    /// assert!(MachineRep::U32.is_superset(MachineRep::U16));
    /// assert!(MachineRep::I32.is_superset(MachineRep::U16));
    /// assert!(!MachineRep::I32.is_superset(MachineRep::U32));
    /// assert!(MachineRep::I32.is_superset(MachineRep::I8));
    /// assert!(!MachineRep::U32.is_superset(MachineRep::I8));
    /// ```
    pub fn is_superset(self, other: MachineRep) -> bool {
        match (
            self.is_signed,
            other.is_signed,
            self.bit_width.cmp(&other.bit_width),
        ) {
            (true, false, Ordering::Greater) => true,
            (a, b, Ordering::Equal | Ordering::Greater) if a == b => true,
            _ => false,
        }
    }

    pub const fn const_eq(self, other: MachineRep) -> bool {
        self.is_signed == other.is_signed && (self.bit_width as u8) == (other.bit_width as u8)
    }
}

impl std::fmt::Display for MachineRep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.to_static_str())
    }
}

/// Marker-type for the intended representation fo a numeric value,
/// which an either be an explicit, concrete `MachineRep` or `Auto`.
///
/// Using `Auto` may not always work, but whenever there is a single
/// intuitive choice for what representation is natural, it should
/// yield the same result as using the concrete representation of that expected
/// interpretation.
#[derive(Clone, Copy, PartialEq, PartialOrd, Eq, Ord, Debug, Hash)]
pub enum NumRep {
    Auto,
    Concrete(MachineRep),
}

impl From<MachineRep> for NumRep {
    fn from(value: MachineRep) -> Self {
        NumRep::Concrete(value)
    }
}

impl NumRep {
    /// Outputs a string representation of this numeric representation.
    ///
    /// When concrete, this is the same as [`MachineRep::to_static_str`].
    ///
    /// For `Auto`, outputs the notation chosen for auto-value suffixing
    /// (and auto-output-type for arithmetic operations), namely `?`.
    pub const fn to_static_str(self) -> &'static str {
        match self {
            NumRep::Auto => "?",
            NumRep::Concrete(machine) => machine.to_static_str(),
        }
    }

    /// Attempts to unify `self` with `other`.
    ///
    /// If both are `Auto`, or they are distinct concrete reps, returns `Auto`.
    /// Otherwise, returns a common concrete rep (i.e. if they are the same, or only one is `Auto`).
    pub const fn unify(self, other: Self) -> Self {
        match (self, other) {
            (Self::Auto, x) | (x, Self::Auto) => x,
            (Self::Concrete(a), Self::Concrete(b)) => {
                if a.const_eq(b) {
                    self
                } else {
                    Self::Auto
                }
            }
        }
    }
}

impl std::fmt::Display for NumRep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.to_static_str())
    }
}

impl NumRep {
    pub const I8: NumRep = NumRep::Concrete(MachineRep::I8);
    pub const I16: NumRep = NumRep::Concrete(MachineRep::I16);
    pub const I32: NumRep = NumRep::Concrete(MachineRep::I32);
    pub const I64: NumRep = NumRep::Concrete(MachineRep::I64);

    pub const U8: NumRep = NumRep::Concrete(MachineRep::U8);
    pub const U16: NumRep = NumRep::Concrete(MachineRep::U16);
    pub const U32: NumRep = NumRep::Concrete(MachineRep::U32);
    pub const U64: NumRep = NumRep::Concrete(MachineRep::U64);

    pub const AUTO: NumRep = NumRep::Auto;
}

macro_rules! into_bounds {
    ( $($t:ty),+ ) => {
        $(
            impl From<$t> for Bounds {
                fn from(x: $t) -> Self {
                    Bounds {
                        min: BigInt::from(x),
                        max: BigInt::from(x),
                    }
                }
            }

            impl From<std::ops::RangeInclusive<$t>> for Bounds {
                fn from(x: std::ops::RangeInclusive<$t>) -> Self {
                    let (min, max) = x.into_inner();
                    Bounds {
                        min: BigInt::from(min),
                        max: BigInt::from(max),
                    }
                }
            }

            impl From<std::ops::RangeFrom<$t>> for Bounds {
                fn from(x: std::ops::RangeFrom<$t>) -> Self {
                    let min = x.start;
                    let max = <$t>::MAX;
                    Bounds { min: BigInt::from(min), max: BigInt::from(max) }
                }
            }

            impl From<std::ops::RangeToInclusive<$t>> for Bounds {
                fn from(x: std::ops::RangeToInclusive<$t>) -> Self {
                    let min = <$t>::MIN;
                    let max = x.end;
                    Bounds { min: BigInt::from(min), max: BigInt::from(max) }
                }
            }
        )+
    };
}

into_bounds! {
    u8, u16, u32, u64, i8, i16, i32, i64
}

/// Representative min and max bounds for a numeric type
///
/// Both ends are inclusive, and `min <= max`.
#[derive(Clone, Debug, PartialEq, PartialOrd, Eq, Ord, Hash, Serialize)]
pub struct Bounds {
    #[serde(serialize_with = "ser_bigint")]
    pub min: Number,
    #[serde(serialize_with = "ser_bigint")]
    pub max: Number,
}

impl std::fmt::Display for Bounds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{},{}]", &self.min, &self.max)
    }
}

impl Bounds {
    pub fn new(min: Number, max: Number) -> Self {
        Self { min, max }
    }

    pub fn singleton(n: Number) -> Self {
        Self {
            min: n.clone(),
            max: n,
        }
    }

    /// Returns `true` if every value in `sub_range` is also within `self`.
    ///
    /// If `inferior` has inverted bounds, will panic.
    pub fn encompasses(&self, inferior: &Self) -> bool {
        assert!(inferior.min <= inferior.max);
        self.min <= inferior.min && self.max >= inferior.max
    }

    /// Dual to [`encompasses`](Self::encompasses).
    ///
    /// Returns `true` if every value in `self` is also within `superior`.
    ///
    /// If `superior` has inverted bounds, will panic.
    pub fn is_encompassed_by(&self, superior: &Self) -> bool {
        assert!(superior.min <= superior.max);
        self.min >= superior.min && self.max <= superior.max
    }

    pub(crate) fn unify<'a>(&'a self, bs2: &'a Bounds) -> Cow<'a, Bounds> {
        if self.is_encompassed_by(bs2) {
            Cow::Borrowed(bs2)
        } else if self.encompasses(bs2) {
            Cow::Borrowed(self)
        } else {
            Cow::Owned(Bounds {
                min: Ord::min(&self.min, &bs2.min).clone(),
                max: Ord::max(&self.max, &bs2.max).clone(),
            })
        }
    }

    pub(crate) fn contains(&self, val: &BigInt) -> bool {
        self.min <= *val && self.max >= *val
    }
}

/// Macro for constructing the (min, max) bounds-pair of any numeric type `T` for which:
///   - Associated `MIN` and `MAX` consts are defined
///   - `BigInt` has a `From<T>` impl
macro_rules! bounds_of {
    ( $t:ty ) => {
        (Number::from(<$t>::MIN), Number::from(<$t>::MAX))
    };
}

impl MachineRep {
    pub fn as_bounds(self) -> Bounds {
        let (min, max) = match self {
            Self::U8 => bounds_of!(u8),
            Self::U16 => bounds_of!(u16),
            Self::U32 => bounds_of!(u32),
            Self::U64 => bounds_of!(u64),
            Self::I8 => bounds_of!(i8),
            Self::I16 => bounds_of!(i16),
            Self::I32 => bounds_of!(i32),
            Self::I64 => bounds_of!(i64),
        };
        Bounds { min, max }
    }

    /// Returns `true` if `self` represents a signed type.
    pub const fn is_signed(self) -> bool {
        self.is_signed
    }

    /// Returns a comparison between `self.bit_width` and `other.bit_width`.
    pub fn compare_width(self, other: Self) -> std::cmp::Ordering {
        self.bit_width.cmp(&other.bit_width)
    }

    /// Returns `true` if every value that is representable within `other` is also representable
    /// as a value within `self`.
    pub fn encompasses(self, other: Self) -> bool {
        self.as_bounds().encompasses(&other.as_bounds())
    }
}

impl NumRep {
    /// Returns `Some(bounds)` if `self` is a concrete machine-rep, or `None` if `self` is `Auto`.
    pub fn as_bounds(self) -> Option<Bounds> {
        match self {
            NumRep::Auto => None,
            NumRep::Concrete(mr) => Some(mr.as_bounds()),
        }
    }

    pub const fn is_auto(self) -> bool {
        matches!(self, NumRep::Auto)
    }
}

/// Value-level numeric constant with an accompanying representation.
///
/// If the representation is `Auto`, the exact choice of concrete representation
/// that will be assumed is determined contextually based on the operation the value is
/// involved in. Top-level TypedConst values (i.e. those that where no further arithmetic is to
/// be performed on) should not be `Auto`-representation.
#[derive(Debug, Clone, Eq, PartialEq, Hash, Serialize)]
pub struct TypedConst(
    #[serde(serialize_with = "ser_bigint")] pub BigInt,
    #[serde(serialize_with = "ser_num_rep")] pub NumRep,
);

pub(crate) fn ser_bigint<S>(value: &BigInt, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(&value.to_string())
}

fn ser_num_rep<S>(value: &NumRep, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(value.to_static_str())
}

impl std::fmt::Display for TypedConst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = &self.0;
        let r = &self.1;
        write!(f, "{n}{r}")
    }
}

impl TypedConst {
    /// Constructs a new `TypedConst` from a value and a representation.
    pub fn new<N>(n: N, rep: NumRep) -> Self
    where
        BigInt: From<N>,
    {
        Self(BigInt::from(n), rep)
    }

    /// Constructs a new `TypedConst` from a value, with an `Auto` representation.
    pub fn new_auto<N>(n: N) -> Self
    where
        BigInt: From<N>,
    {
        Self(BigInt::from(n), NumRep::Auto)
    }

    /// Returns `true` if `self` has an abstracted representation, i.e. if its rep is [`NumRep::Auto`].
    pub fn is_abstract(&self) -> bool {
        self.1.is_auto()
    }

    /// Returns `true` if `self` is 'representable', i.e. if its value is representable within the
    /// implicit bounds of the `NumRep` it is associated with. This always true when for `NumRep::Auto`,
    /// and otherwise is true when the value is in the bounds of the concrete `NumRep`.
    pub fn is_representable(&self) -> bool {
        let TypedConst(n, rep) = self;
        if let Some(bounds) = rep.as_bounds() {
            n >= &bounds.min && n <= &bounds.max
        } else {
            debug_assert!(rep.is_auto());
            true
        }
    }

    /// Returns the inner `BigInt` of a `TypedConst`.
    pub fn as_raw_value(&self) -> &BigInt {
        &self.0
    }

    /// Attempts to perform a one-to-one value conversion mapping the value of `self` into `usize`.
    ///
    /// Does not check if `self` is properly representable, only if its nominal
    /// value fits within the bounds of `usize`.
    ///
    /// Returns an error if the conversion fails.
    pub fn as_usize(&self) -> Result<usize, anyhow::Error> {
        match (&self.0).try_into() {
            Ok(n) => Ok(n),
            Err(e) => Err(anyhow!(
                "TypedConst::as_usize: unable to convert typed-const {self:?} to usize: {e}"
            )),
        }
    }

    /// Attempts to perform a one-to-one value conversion mapping the value of `self` into native integer-type `U`.
    ///
    /// Generalizes [`Self::as_usize`] to an arbitrary target width, as well as for native signed-integer target-types.
    ///
    /// This method succeeds if and only if the value of `self` fits within `U`'s range.
    ///
    /// This ignores both compatibility between the declared `NumRep` and the target `U` type,
    /// as well as the representability of `self` within its own `NumRep`.
    ///
    /// # Notes
    ///
    /// Used both by the `AsU8`/`AsU16`/`AsU32`/`AsU64` casts and by `Value::int_rel`'s
    /// `Numeric`-vs-native-integer arms. For such purposes, the cast/comparison operation is treated
    /// as part of the `numeric` sub-model, where sub-terms are exempted from operation-specific
    /// type-constraints as long as the result-type is unambiguous. This allows both `Auto`, as well
    /// as positive-valued Signed-rep to be compared against or native-cast into `U8`/`U16`/`U32`/`U64`.
    ///
    /// This is in contrast to the convention adopted for matching against static-typed `Pattern`s, in which the declared
    /// type/rep must be nominally compatible with the pattern being matched on (auto, or the analogous NumRep for a
    /// given `Pattern::U*`). For such purposes, [`Self::get_as_unsigned`] is preferable, as it ensures that
    /// the nominal typing of the pattern and scrutinee-value agree.
    pub fn as_native<U>(&self) -> Result<U, anyhow::Error>
    where
        for<'a> &'a BigInt: TryInto<U, Error: std::error::Error + Send + Sync + 'static>,
    {
        (&self.0).try_into().map_err(|e| {
            anyhow!(
                "TypedConst::as_native: unable to convert typed-const {self:?} to target width: {e}"
            )
        })
    }

    /// Rep-checked coercion of `self` to a native unsigned integer type `U`.
    ///
    /// Like [`Self::as_native`], with an additional guard requiring that `self` have a declared `NumRep` that
    /// is compatible with `U` (i.e. that it is either `NumRep::Auto` or exactly the `NumRep` corresponding to `U`).
    ///
    /// Further requires that `self` is representable, which is not directly checked by `as_native`;
    /// values are only required to be representable in the *native target type*, not their own `NumRep`.
    ///
    /// # Notes
    ///
    /// This method is preferred over [`Self::as_native`] whenever there is already a strict guard
    /// enforced by type-inference or type-checking that restricts `self` to the `ValueType` corresponding
    /// with `U`. For example, `Expr::Arith`/`Expr::IntRel` require their terms to be homogenously-typed
    /// *a priori*, regardless of whether they are native-grammar integers or part of the `numeric` sub-model.
    pub fn get_as_unsigned<U>(&self) -> Result<U, anyhow::Error>
    where
        U: num_traits::PrimInt + num_traits::Unsigned,
        NumRep: From<PhantomData<U>>,
        for<'a> &'a BigInt: TryInto<U, Error: std::error::Error + Send + Sync + 'static>,
    {
        // turn the type parameter U into a value-level NumRep we can test equality against
        let tgt = NumRep::from(PhantomData::<U>);
        match self.1 {
            n if n == tgt => {
                if self.is_representable() {
                    // REVIEW[epic=log-err-panic] - should the Err case be `unreachable!` instead?
                    self.get_unsigned_unchecked::<U>().inspect_err(|e| {
                        log::error!(
                            "TypedConst::get_as_unsigned: `{self:?}` supposedly representable (as {n:?}), but conversion failed: {e}"
                        );
                    })
                } else {
                    Err(anyhow!(
                        "TypedConst::get_as_unsigned: `{self:?}` not representable (as {n:?})"
                    ))
                }
            }
            NumRep::Auto => self.get_unsigned_unchecked::<U>(),
            other => Err(anyhow!(
                "TypedConst::get_as_unsigned: `{self:?}` has incompatible representation ({other:?} instead of {tgt:?})"
            )),
        }
    }

    /// Internal helper for [`Self::get_as_unsigned`], called only once the `NumRep` is known to be compatible.
    fn get_unsigned_unchecked<U>(&self) -> Result<U, anyhow::Error>
    where
        for<'a> &'a BigInt: TryInto<U, Error: std::error::Error + Send + Sync + 'static>,
    {
        Ok((&self.0).try_into()?)
    }

    /// Attempts to coerce the value of `self` to a `u8`, checking that it is both representable,
    /// and has a representation that is compatible with `u8` (i.e. `NumRep::U8` or `NumRep::Auto`).
    ///
    /// Returns an error if the coercion fails, or if the `NumRep` is incompatible.
    pub fn get_as_u8(&self) -> Result<u8, anyhow::Error> {
        match self.1 {
            NumRep::U8 => {
                if self.is_representable() {
                    // REVIEW[epic=log-err-panic] - should the Err case be `unreachable!` instead?
                    self.get_u8_unchecked().inspect_err(|e| {
                    log::error!(
                        "TypedConst::get_as_u8: `{self:?}` supposedly u8-representable, but conversion failed: {e}"
                    );
                })
                } else {
                    return Err(anyhow!("unrepresentable typed-const {self:?}"));
                }
            }
            NumRep::Auto => {
                log::warn!(
                    "TypedConst::get_as_u8: encountered auto-rep, attempting coercion to u8"
                );
                self.get_u8_unchecked()
            }
            _ => {
                return Err(anyhow!(
                    "u8-coercion not supported for non-u8 typed-const {self:?}"
                ));
            }
        }
    }

    /// Internal method used by [`TypedConst::get_as_u8`].
    ///
    /// Does not validate the `NumRep` of `self`, which may lead to undesired behavior if used incorrectly.
    ///
    /// However, this method is not expected to ever panic, and its only caveat is that it will silently
    /// ignore a `NumRep` that is not inherently compatible with `ValueType::U8` (i.e. other than `NumRep::U8` or `NumRep::Auto`).
    fn get_u8_unchecked(&self) -> Result<u8, anyhow::Error> {
        Ok((&self.0).try_into()?)
    }

    /// Type-agnostic equality on a pure mathematical level.
    ///
    /// This check will return `true` if `self` and `other` have the same value,
    /// regardless of their individual representations, even in cases where either
    /// value is not representable (see [`TypedConst::is_representable`]).
    pub fn eq_val(&self, other: &TypedConst) -> bool {
        &self.0 == &other.0
    }

    /// Numeric equality test on `self`, that the value it holds is equal to `other` regardless of the
    /// `NumRep` chosen.
    ///
    /// Saves the construction of a new TypedConst compared to [`eq_val`](Self::eq_val) if the query is made starting with a BigInt in mind.
    pub fn eq_num(&self, other: &BigInt) -> bool {
        &self.0 == other
    }

    /// Returns `true` if and only if `self` is notionally equivalent to the `M`-value `other` and
    /// has a nominal representation that is compatible with `rep`.
    ///
    /// # Notes
    ///
    /// A `NumRep::Auto` value is compatible with every `rep`, and so is compared by value alone. A concrete
    /// `NumRep` must be exactly `rep`.
    pub fn pat_matches<M>(&self, other: M, rep: MachineRep) -> bool
    where
        BigInt: From<M>,
    {
        (self.is_abstract() || self.1 == NumRep::Concrete(rep)) && self.0 == BigInt::from(other)
    }

    /// Returns true if `self` can be considered to match `Pattern::U8(other)`.
    pub fn matches_u8(&self, other: u8) -> bool {
        self.pat_matches(other, MachineRep::U8)
    }

    /// Returns true if `self` can be considered to match `Pattern::U16(other)`.
    pub fn matches_u16(&self, other: u16) -> bool {
        self.pat_matches(other, MachineRep::U16)
    }

    /// Returns true if `self` can be considered to match `Pattern::U32(other)`.
    pub fn matches_u32(&self, other: u32) -> bool {
        self.pat_matches(other, MachineRep::U32)
    }

    /// Returns true if `self` can be considered to match `Pattern::U64(other)`.
    pub fn matches_u64(&self, other: u64) -> bool {
        self.pat_matches(other, MachineRep::U64)
    }

    /// Returns `true` if the raw value of `self` falls within the bounds of `bounds`.
    fn falls_within(&self, bounds: UBounds) -> bool {
        use num_bigint::BigUint;

        if self.0.is_negative() {
            return false;
        }
        let this = self.0.magnitude();

        this >= &BigUint::from(bounds.min())
            && bounds
                .max
                .map(|max| this <= &BigUint::from(max))
                .unwrap_or(true)
    }

    /// Returns `true` if `self` should be considered a match for pattern `Pattern::Int(bounds)`
    pub fn matches_int_range(&self, bounds: UBounds) -> bool {
        // REVIEW - what should the correct behavior be when `Pattern::Int` is matching on a `U8` with `bounds.max == None`, but `self.0` is greater than 255, and so forth?
        self.falls_within(bounds)
    }

    /// Returns the NumRep of a `TypedConst`.
    pub fn get_rep(&self) -> NumRep {
        self.1
    }

    /// Returns `true` if `l <rel> r` holds, based on general arithmetic value and
    /// irrespective of either `NumRep`.
    ///
    /// In particular, neither `l` nor `r` need be representable.
    pub(crate) fn rel(rel: IntRel, l: &Self, r: &Self) -> bool {
        let x = &l.0;
        let y = &r.0;
        let ord = x.cmp(y);
        match rel {
            IntRel::Eq => matches!(ord, Ordering::Equal),
            IntRel::Ne => !matches!(ord, Ordering::Equal),
            IntRel::Lt => matches!(ord, Ordering::Less),
            IntRel::Gt => matches!(ord, Ordering::Greater),
            IntRel::Lte => matches!(ord, Ordering::Less | Ordering::Equal),
            IntRel::Gte => matches!(ord, Ordering::Greater | Ordering::Equal),
        }
    }

    pub(crate) fn get_type(&self) -> ValueType {
        ValueType::from(self.1)
    }
}

impl TypedConst {
    pub fn from_u8(value: u8) -> TypedConst {
        TypedConst(BigInt::from(value), NumRep::Concrete(MachineRep::U8))
    }

    pub fn from_u16(value: u16) -> TypedConst {
        TypedConst(BigInt::from(value), NumRep::Concrete(MachineRep::U16))
    }

    pub fn from_u32(value: u32) -> TypedConst {
        TypedConst(BigInt::from(value), NumRep::Concrete(MachineRep::U32))
    }

    pub fn from_u64(value: u64) -> TypedConst {
        TypedConst(BigInt::from(value), NumRep::Concrete(MachineRep::U64))
    }

    pub fn from_i8(value: i8) -> TypedConst {
        TypedConst(BigInt::from(value), NumRep::Concrete(MachineRep::I8))
    }

    pub fn from_i16(value: i16) -> TypedConst {
        TypedConst(BigInt::from(value), NumRep::Concrete(MachineRep::I16))
    }

    pub fn from_i32(value: i32) -> TypedConst {
        TypedConst(BigInt::from(value), NumRep::Concrete(MachineRep::I32))
    }

    pub fn from_i64(value: i64) -> TypedConst {
        TypedConst(BigInt::from(value), NumRep::Concrete(MachineRep::I64))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    /// Replaces the rep of a TypedConst.
    fn replace_rep(self, rep: MachineRep) -> TypedConst {
        TypedConst(self.0, NumRep::Concrete(rep))
    }
}

mod __impl {
    use super::TypedConst;

    macro_rules! tc_from {
        ($($ty:ty => $fn:ident),*) => {
            $(
                impl From<$ty> for TypedConst {
                    fn from(value: $ty) -> Self {
                        TypedConst::$fn(value)
                    }
                }
            )*
        }
    }

    tc_from! {
        u8 => from_u8,
        u16 => from_u16,
        u32 => from_u32,
        u64 => from_u64,
        i8 => from_i8,
        i16 => from_i16,
        i32 => from_i32,
        i64 => from_i64
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Value {
    Const(TypedConst),
    // Opt(Option<Box<Value>>),
}

impl Value {
    /// Returns `true` if `self` is representable:
    ///   - If `self` is a constant value, it must itself be representable
    pub fn is_representable(&self) -> bool {
        match self {
            Value::Const(c) => c.is_representable(),
            // Value::Opt(value) => value.as_deref().map_or(true, Value::is_representable),
        }
    }

    /// Extracts a reference to the `TypedConst` held within a Value, irrespective of its numeric representative.
    pub fn as_const(&self) -> Option<&TypedConst> {
        match self {
            Value::Const(c) => Some(c),
            // Value::Opt(value) => value.as_deref().and_then(Value::as_const),
        }
    }

    pub fn as_usize(&self) -> Option<usize> {
        match self {
            Value::Const(tc) => tc.as_raw_value().to_usize(),
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Const(num) => write!(f, "{num}"),
            // Value::Opt(None) => write!(f, "None"),
            // Value::Opt(Some(x)) => write!(f, "Some({})", x),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq, Hash)]
pub struct BinOp {
    #[serde(serialize_with = "ser_basic_binop")]
    pub op: BasicBinOp,
    // If None: op(T, T | auto) -> T, op(T0, T1) { T0 != T1 } -> ambiguous; otherwise, forces rep for `Some(rep)``
    #[serde(serialize_with = "ser_opt_machine_rep")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out_rep: Option<MachineRep>,
}

impl BinOp {
    #[cfg_attr(not(test), allow(dead_code))]
    fn replace_rep(self, rep: MachineRep) -> Self {
        BinOp {
            op: self.op,
            out_rep: Some(rep),
        }
    }
}

fn ser_basic_binop<S>(op: &BasicBinOp, s: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    s.serialize_str(op.to_static_str())
}

fn ser_opt_machine_rep<S>(rep: &Option<MachineRep>, s: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match rep {
        None => s.serialize_none(),
        Some(rep) => ser_machine_rep(rep, s),
    }
}

fn ser_machine_rep<S>(rep: &MachineRep, s: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    s.serialize_str(rep.to_static_str())
}

impl std::fmt::Display for BinOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.out_rep {
            None => write!(f, "{}", self.op),
            Some(rep) => write!(f, "{}{}", self.op, rep),
        }
    }
}

impl BinOp {
    pub const fn new(op: BasicBinOp, out_rep: Option<MachineRep>) -> Self {
        Self { op, out_rep }
    }

    /// Returns the target machine-representation of the result of this operation,
    /// if it is specified.
    ///
    /// When `None`, the operation will infer the output representation based on the inputs,
    /// provided that there is a natural choice, according to the following rules:
    /// - `(Auto, Auto) => Auto`
    /// - `(Auto, X) | (X, Auto) => X`
    /// - `(X, X) => X`
    /// - `(X, Y)` fails due to ambiguity
    pub fn cast_rep(&self) -> Option<MachineRep> {
        self.out_rep
    }

    pub fn is_cast_and(&self, predicate: impl Fn(MachineRep) -> bool) -> bool {
        self.out_rep.is_some_and(predicate)
    }

    pub fn get_op(&self) -> BasicBinOp {
        self.op
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct UnaryOp {
    #[serde(serialize_with = "ser_basic_unaryop")]
    pub op: BasicUnaryOp,
    // If None, will pick the same type as the input (even if this produces a temporary unrepresentable)
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(serialize_with = "ser_opt_machine_rep")]
    pub out_rep: Option<MachineRep>,
}

fn ser_basic_unaryop<S>(op: &BasicUnaryOp, s: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    s.serialize_str(op.to_static_str())
}

impl std::fmt::Display for UnaryOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.out_rep {
            None => write!(f, "{}", self.op),
            Some(rep) => write!(f, "{}{}", self.op, rep),
        }
    }
}

impl UnaryOp {
    #[cfg_attr(not(test), allow(dead_code))]
    fn replace_rep(self, rep: MachineRep) -> Self {
        UnaryOp {
            op: self.op,
            out_rep: Some(rep),
        }
    }
}

impl UnaryOp {
    pub const fn new(op: BasicUnaryOp, out_rep: Option<MachineRep>) -> Self {
        Self { op, out_rep }
    }

    pub fn cast_rep(&self) -> Option<MachineRep> {
        self.out_rep
    }

    pub fn is_cast_and(&self, predicate: fn(MachineRep) -> bool) -> bool {
        self.out_rep.is_some_and(predicate)
    }

    pub fn get_op(&self) -> BasicUnaryOp {
        self.op
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct CastOp {
    #[serde(serialize_with = "ser_machine_rep")]
    pub out_rep: MachineRep,
    #[serde(skip_serializing_if = "CastSemantics::is_arithmetic")]
    pub cast_semantics: CastSemantics,
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Eq, Ord, Hash, Default, Serialize)]
pub enum CastSemantics {
    #[default]
    Arithmetic,
    Bitwise,
}

impl CastSemantics {
    pub const fn is_arithmetic(&self) -> bool {
        matches!(self, CastSemantics::Arithmetic)
    }
}

impl CastOp {
    #[cfg_attr(not(test), allow(dead_code))]
    fn replace_rep(self, rep: MachineRep) -> Self {
        CastOp {
            out_rep: rep,
            cast_semantics: self.cast_semantics,
        }
    }

    /// Constructs a `CastOp` with `Arithmetic` semantics, where the abstract mathematical value of the inner expression is preserved as much as possible within the bounds of the target representation.
    pub fn arith(out_rep: MachineRep) -> Self {
        CastOp {
            out_rep,
            cast_semantics: CastSemantics::Arithmetic,
        }
    }

    /// Constructs a `CastOp` with `Bitwise` semantics, i.e. a natural Rust `as`-keyword cast between the machine-integer types corresponding to the original and target representations.
    pub fn bitwise(out_rep: MachineRep) -> Self {
        CastOp {
            out_rep,
            cast_semantics: CastSemantics::Bitwise,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "tag", content = "data")]
pub enum Expr {
    Const(TypedConst),
    BinOp(BinOp, Box<Expr>, Box<Expr>),
    UnaryOp(UnaryOp, Box<Expr>),
    Cast(CastOp, Box<Expr>),
    /// Numerically-typed variable reference
    NumVar(Label),
}

impl Expr {
    /// Static type inference method to determine the type of `self`.
    ///
    /// Explores as much of the tree as is necessary to infer the nominal
    /// type of the root-node, which is returned as a [`ValueType`].
    ///
    /// As long as the type of the root can be determined before any
    /// unsound subtrees or invalid variable-references are encountered,
    /// this method is guaranteed to terminate and return a valid result.
    /// This result will always match the type determination performed
    /// by `TypeChecker`, provided the latter does not yield an error.
    pub(crate) fn infer_type(&self, scope: &crate::TypeScope<'_, ValueType>) -> AResult<ValueType> {
        match self {
            Expr::Const(c) => Ok(c.get_type()),
            Expr::BinOp(op, lhs, rhs) => {
                if let Some(rep) = op.cast_rep() {
                    return Ok(ValueType::from(rep));
                } else {
                    let lhs = lhs.infer_type(scope)?;
                    let rhs = rhs.infer_type(scope)?;
                    Ok(lhs.unify(&rhs)?)
                }
            }
            Expr::UnaryOp(op, inner) => {
                if let Some(rep) = op.cast_rep() {
                    return Ok(ValueType::from(rep));
                } else {
                    inner.infer_type(scope)
                }
            }
            Expr::Cast(op, _) => Ok(op.out_rep.into()),
            Expr::NumVar(name) => match scope.get_type_by_name(name) {
                crate::ValueKind::View => Err(anyhow!("variable {} is a view", name)),
                crate::ValueKind::Value(vt) => Ok(vt.clone()),
                crate::ValueKind::Format(_) => Err(anyhow!("variable {} is a format", name)),
            },
        }
    }

    // Helper for [`crate::Expr::collect_vars`](crate::Expr::collect_vars)
    pub(crate) fn collect_vars(&self, vars: &mut HashSet<Cow<'static, str>>) {
        match self {
            Expr::NumVar(label) => {
                vars.insert(label.clone());
            }
            Self::Const(_) => {}
            Self::BinOp(_, lhs, rhs) => {
                lhs.collect_vars(vars);
                rhs.collect_vars(vars)
            }
            Self::UnaryOp(_, inner) | Self::Cast(_, inner) => inner.collect_vars(vars),
        }
    }
}

impl Expr {
    #[cfg_attr(not(test), expect(dead_code))]
    fn replace_rep(self, rep: MachineRep) -> Self {
        match self {
            Self::Cast(c, inner) => Self::Cast(c.replace_rep(rep), inner),
            Self::BinOp(op, lhs, rhs) => Self::BinOp(op.replace_rep(rep), lhs, rhs),
            Self::UnaryOp(op, inner) => Self::UnaryOp(op.replace_rep(rep), inner),
            Self::Const(c) => Self::Const(c.replace_rep(rep)),
            Self::NumVar(_) => self,
        }
    }

    pub(crate) fn iter_vars(&self) -> impl '_ + Iterator<Item = &'_ str> {
        match self {
            Self::NumVar(label) => {
                Box::new(std::iter::once(label.as_ref())) as Box<dyn Iterator<Item = &'_ str>>
            }
            Self::Const(_) => Box::new(std::iter::empty()),
            Self::BinOp(_, lhs, rhs) => Box::new(lhs.iter_vars().chain(rhs.iter_vars())),
            Self::UnaryOp(_, inner) => inner.iter_vars(),
            Self::Cast(_, inner) => inner.iter_vars(),
        }
    }
}

impl std::fmt::Debug for Expr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Const(arg0) => write!(f, "{}", arg0),
            Self::BinOp(op, lhs, rhs) => write!(f, "({:?} {} {:?})", lhs, op, rhs),
            Self::UnaryOp(op, inner) => write!(f, "{}({:?})", op, inner),
            Self::Cast(rep, inner) => write!(f, "Cast({:?}, {:?})", inner, rep),
            Self::NumVar(lab) => write!(f, "NumVar({})", lab),
        }
    }
}

// SECTION - errors that can happen during `NumExpr::eval{,_strict}`

/// Error-type returned by [`Expr::eval`] and [`Expr::eval_strict`]
#[derive(Debug)]
pub enum EvalError {
    /// Evaluating an expression involving division-by-zero
    DivideByZero,
    /// Evaluating an expression where a remainder modulus was either a negative value, or zero
    RemainderNonPositive,
    /// Untagged binary operator called over LHS and RHS with clashing `NumRep`s
    // FIXME - Auto is precluded at the value-level so we can replace NumRep -> MachineRep freely
    Ambiguous(NumRep, NumRep),
    /// Referenced variable does not exist in scope
    UnknownVar(UnknownVarError),
    /// Referenced variable bound in-scope, but to a non-numeric value
    BadVariable(CoerceValueError),
}

impl From<UnknownVarError> for EvalError {
    fn from(value: UnknownVarError) -> Self {
        EvalError::UnknownVar(value)
    }
}

impl From<CoerceValueError> for EvalError {
    fn from(value: CoerceValueError) -> Self {
        EvalError::BadVariable(value)
    }
}

impl std::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EvalError::DivideByZero => write!(f, "attempted division by zero"),
            EvalError::RemainderNonPositive => write!(f, "remainder rhs must be positive"),
            EvalError::Ambiguous(rep0, rep1) => {
                write!(
                    f,
                    "operation over {rep0} and {rep1} must have an explicit output representation to be evaluated"
                )
            }
            EvalError::UnknownVar(var_err) => write!(f, "{var_err}"),
            EvalError::BadVariable(val_err) => write!(f, "{val_err}"),
        }
    }
}

impl std::error::Error for EvalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            EvalError::UnknownVar(err) => Some(err),
            EvalError::BadVariable(err) => Some(err),
            EvalError::DivideByZero
            | EvalError::RemainderNonPositive
            | EvalError::Ambiguous(..) => None,
        }
    }
}
// !SECTION

// SECTION - conversions from doodle-native `Value` types to numeric-core `Value`

/// Error returned when a variable identifier used within [`Expr::NumVar`] is scope-bound
/// to a `Value` that is not numeric.
#[derive(Debug)]
pub struct CoerceValueError {
    bad_value: crate::decoder::Value,
}

impl std::fmt::Display for CoerceValueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "coerce-to-numeric failed for non-numeric value: {}",
            self.bad_value
        )
    }
}

impl std::error::Error for CoerceValueError {}

impl<'a> TryFrom<&'a crate::decoder::Value> for StrictValue {
    type Error = CoerceValueError;

    fn try_from(value: &'a crate::decoder::Value) -> Result<Self, Self::Error> {
        use crate::decoder::Value as Raw;
        match value {
            Raw::Permit(Ok(v) | Err(Some(v))) | Raw::Mapped(_, v) | Raw::Branch(_, v) => {
                Self::try_from(&**v)
            }
            Raw::Numeric(typed_const) => {
                Ok(StrictValue::new(Value::Const((&**typed_const).clone())))
            }
            Raw::U8(i) => Ok(StrictValue::from_u8(*i)),
            Raw::U16(i) => Ok(StrictValue::from_u16(*i)),
            Raw::U32(i) => Ok(StrictValue::from_u32(*i)),
            Raw::U64(i) => Ok(StrictValue::from_u64(*i)),
            Raw::Bool(..)
            | Raw::Char(..)
            | Raw::View { .. }
            | Raw::PhantomData
            | Raw::Permit(Err(None))
            | Raw::EnumFromTo(..)
            | Raw::Option(..)
            | Raw::Tuple(..)
            | Raw::Record(..)
            | Raw::Variant(..)
            | Raw::Seq(..) => Err(CoerceValueError {
                bad_value: value.clone(),
            }),
        }
    }
}

impl<'a> TryFrom<&'a crate::loc_decoder::ParsedValue> for StrictValue {
    type Error = CoerceValueError;

    fn try_from(value: &'a crate::loc_decoder::ParsedValue) -> Result<Self, Self::Error> {
        use crate::loc_decoder::{Parsed, ParsedValue as Raw};

        match value {
            Raw::Flat(Parsed { inner, .. }) => Self::try_from(inner),
            Raw::Mapped(_, v) | Raw::Branch(_, v) => Self::try_from(&**v),
            Raw::Permit(Ok(v) | Err(Some(v))) => Self::try_from(&**v),
            Raw::Tuple(..)
            | Raw::Record(..)
            | Raw::Variant(..)
            | Raw::Seq(..)
            | Raw::Permit(Err(None))
            | Raw::Option(..) => Err(CoerceValueError {
                bad_value: value.clone_into_value(),
            }),
        }
    }
}
// !SECTION

// SECTION - errors when converting `StrictValue` to `crate::decoder::Value`

// !SECTION

#[derive(Debug, Clone)]
pub struct Strict<T> {
    pub value: T,
    pub is_valid: bool,
}

pub type StrictValue = Strict<Value>;

impl<'a> TryFrom<&'a std::convert::Infallible> for StrictValue {
    type Error = CoerceValueError;

    fn try_from(_value: &'a std::convert::Infallible) -> Result<Self, Self::Error> {
        match *_value {}
    }
}

impl StrictValue {
    pub fn new(value: Value) -> Self {
        let is_valid = value.is_representable();
        Self { value, is_valid }
    }

    pub fn is_valid(&self) -> bool {
        self.is_valid
    }

    /// Maps a function over the inner `Value` of `self`, returning a new `StrictValue` with the mapped value and an updated validity flag.
    ///
    /// If self already had an invalid value, the resulting `StrictValue` will also be invalid regardless of the output of `f`.
    /// Otherwise, the validity of the resulting `StrictValue` will depend on whether the output of `f` is representable.
    pub fn map<E>(self, f: impl FnOnce(Value) -> Result<Value, E>) -> Result<Self, E> {
        let value = f(self.value)?;
        let is_valid = self.is_valid && value.is_representable();
        Ok(Strict { value, is_valid })
    }

    pub fn map2<E>(
        self,
        other: Self,
        f: impl FnOnce(Value, Value) -> Result<Value, E>,
    ) -> Result<Self, E> {
        let value = f(self.value, other.value)?;
        let is_valid = self.is_valid && other.is_valid && value.is_representable();
        Ok(Strict { value, is_valid })
    }

    pub fn get_strict_or_else<E>(
        self,
        fallback: impl FnOnce(Value) -> Result<Value, E>,
    ) -> Result<Value, E> {
        if self.is_valid {
            Ok(self.value)
        } else {
            fallback(self.value)
        }
    }
}

impl StrictValue {
    pub fn from_u8(i: u8) -> Self {
        let value = Value::Const(TypedConst::from_u8(i));
        Self {
            value,
            is_valid: true,
        }
    }

    pub fn from_u16(i: u16) -> Self {
        let value = Value::Const(TypedConst::from_u16(i));
        Self {
            value,
            is_valid: true,
        }
    }

    pub fn from_u32(i: u32) -> Self {
        let value = Value::Const(TypedConst::from_u32(i));
        Self {
            value,
            is_valid: true,
        }
    }

    pub fn from_u64(i: u64) -> Self {
        let value = Value::Const(TypedConst::from_u64(i));
        Self {
            value,
            is_valid: true,
        }
    }

    // STUB - from_i* are not yet implemented, but they wouldn't have an immediate use-case
}

#[expect(dead_code)]
pub(crate) type EvalResult<T> = std::result::Result<T, EvalError>;

macro_rules! bigint_as {
    ($x:expr, $in:ty, $out:ty) => {{
        let raw_in: $in = $x
            .try_into()
            .expect("failed to coerce value for cast operation");
        let raw_out = raw_in as $out;
        raw_out.into()
    }};
}

/// Performs a bitwise cast from `rep_in` to `rep_out` on the value `num`, assuming that `num` is representable within `rep_in`.
///
/// # Examples
///
/// ```
/// # use num_bigint::BigInt;
/// use doodle::numeric::core::{NumRep, MachineRep, bitwise_cast};
/// let num = BigInt::from(255);
/// let rep_in = NumRep::Concrete(MachineRep::U8);
/// let rep_out = MachineRep::I8;
/// assert_eq!(bitwise_cast(num, rep_in, rep_out), BigInt::from(-1));
/// ```
pub fn bitwise_cast(num: BigInt, rep_in: NumRep, rep_out: MachineRep) -> BigInt {
    match (rep_in, rep_out) {
        (NumRep::Auto, _) => {
            log::warn!(
                "Bitwise cast from auto-rep, assuming output rep for representability check..."
            );
            num
        }
        (NumRep::Concrete(r0), r1) => match (r0, r1) {
            // SECTION - Same-size casts - C.f. https://doc.rust-lang.org/reference/expressions/operator-expr.html#r-expr.as.numeric.int-same-size
            (MachineRep::U8, MachineRep::I8) => bigint_as!(num, u8, i8),
            (MachineRep::I8, MachineRep::U8) => bigint_as!(num, i8, u8),
            (MachineRep::U16, MachineRep::I16) => bigint_as!(num, u16, i16),
            (MachineRep::I16, MachineRep::U16) => bigint_as!(num, i16, u16),
            (MachineRep::U32, MachineRep::I32) => bigint_as!(num, u32, i32),
            (MachineRep::I32, MachineRep::U32) => bigint_as!(num, i32, u32),
            (MachineRep::U64, MachineRep::I64) => bigint_as!(num, u64, i64),
            (MachineRep::I64, MachineRep::U64) => bigint_as!(num, i64, u64),
            // !SECTION
            // SECTION - Truncating casts - C.f https://doc.rust-lang.org/reference/expressions/operator-expr.html#r-expr.as.numeric.int-truncation
            (MachineRep::U16, MachineRep::U8) => bigint_as!(num, u16, u8),
            (MachineRep::U32, MachineRep::U8) => bigint_as!(num, u32, u8),
            (MachineRep::U32, MachineRep::U16) => bigint_as!(num, u32, u16),
            (MachineRep::U64, MachineRep::U8) => bigint_as!(num, u64, u8),
            (MachineRep::U64, MachineRep::U16) => bigint_as!(num, u64, u16),
            (MachineRep::U64, MachineRep::U32) => bigint_as!(num, u64, u32),
            (MachineRep::I16, MachineRep::I8) => bigint_as!(num, i16, i8),
            (MachineRep::I32, MachineRep::I8) => bigint_as!(num, i32, i8),
            (MachineRep::I32, MachineRep::I16) => bigint_as!(num, i32, i16),
            (MachineRep::I64, MachineRep::I8) => bigint_as!(num, i64, i8),
            (MachineRep::I64, MachineRep::I16) => bigint_as!(num, i64, i16),
            (MachineRep::I64, MachineRep::I32) => bigint_as!(num, i64, i32),

            (MachineRep::U16, MachineRep::I8) => bigint_as!(num, u16, i8),
            (MachineRep::U32, MachineRep::I8) => bigint_as!(num, u32, i8),
            (MachineRep::U32, MachineRep::I16) => bigint_as!(num, u32, i16),
            (MachineRep::U64, MachineRep::I8) => bigint_as!(num, u64, i8),
            (MachineRep::U64, MachineRep::I16) => bigint_as!(num, u64, i16),
            (MachineRep::U64, MachineRep::I32) => bigint_as!(num, u64, i32),

            (MachineRep::I16, MachineRep::U8) => bigint_as!(num, i16, u8),
            (MachineRep::I32, MachineRep::U8) => bigint_as!(num, i32, u8),
            (MachineRep::I32, MachineRep::U16) => bigint_as!(num, i32, u16),
            (MachineRep::I64, MachineRep::U8) => bigint_as!(num, i64, u8),
            (MachineRep::I64, MachineRep::U16) => bigint_as!(num, i64, u16),
            (MachineRep::I64, MachineRep::U32) => bigint_as!(num, i64, u32),
            // !SECTION
            // SECTION - Sign-extending casts - C.f. https://doc.rust-lang.org/reference/expressions/operator-expr.html#r-expr.as.numeric.int-extension
            (MachineRep::I8, MachineRep::U16) => bigint_as!(num, i8, u16),
            (MachineRep::I8, MachineRep::U32) => bigint_as!(num, i8, u32),
            (MachineRep::I8, MachineRep::U64) => bigint_as!(num, i8, u64),
            (MachineRep::I16, MachineRep::U32) => bigint_as!(num, i16, u32),
            (MachineRep::I16, MachineRep::U64) => bigint_as!(num, i16, u64),
            (MachineRep::I32, MachineRep::U64) => bigint_as!(num, i32, u64),
            // !SECTION
            // SECTION - No-op casts, for identity and zero-extension
            | (MachineRep::U8, _) // ~I8
            | (MachineRep::I8, _) // ~(U8 | U16 | U32 | U64)
            | (MachineRep::U16, _) // ~(U8 | I8 | I16)
            | (MachineRep::I16, _) // ~(U8 | I8 | U16 | U32 | U64)
            | (MachineRep::U32, _) // ~(U8 | I8 | U16 | I16 | I32)
            | (MachineRep::I32, _) // ~(U8 | I8 | U16 | I16 | U32 | I64)
            | (MachineRep::U64, MachineRep::U64)
            | (MachineRep::I64, MachineRep::I64)
            => num,
            // !SECTION

        },
    }
}

impl Expr {
    /// Like [`Expr::eval`], except that the representability of every individual sub-term is also checked,
    /// and if any term is unrepresentable, the validity flag of the return-value will be `false`.
    pub fn eval_strict<'a, S, V>(&self, scope: &'a S) -> Result<Strict<Value>, EvalError>
    where
        S: 'a + EvalScope<'a, Output = &'a V, Error = UnknownVarError>,
        V: 'static,
        StrictValue: for<'x> TryFrom<&'x V, Error = CoerceValueError>,
    {
        match self {
            Expr::Const(typed_const) => Ok(Strict::new(Value::Const(typed_const.clone()))),
            Expr::BinOp(bin_op, lhs, rhs) => {
                let lhs = lhs.eval_strict(scope)?;
                let rhs = rhs.eval_strict(scope)?;
                let BinOp { op, out_rep } = *bin_op;
                lhs.map2(rhs, |lhs: Value, rhs: Value| {
                    let (raw, rep0, rep1) = match (op, lhs, rhs) {
                        (BasicBinOp::Add, Value::Const(lhs), Value::Const(rhs)) => {
                            (lhs.0 + rhs.0, lhs.1, rhs.1)
                        }
                        (BasicBinOp::Sub, Value::Const(lhs), Value::Const(rhs)) => {
                            (lhs.0 - rhs.0, lhs.1, rhs.1)
                        }
                        (BasicBinOp::Mul, Value::Const(lhs), Value::Const(rhs)) => {
                            (lhs.0 * rhs.0, lhs.1, rhs.1)
                        }
                        (BasicBinOp::Div, Value::Const(lhs), Value::Const(rhs)) => {
                            if rhs.0.is_zero() {
                                return Err(EvalError::DivideByZero);
                            }
                            (lhs.0 / rhs.0, lhs.1, rhs.1)
                        }
                        (BasicBinOp::Rem, Value::Const(lhs), Value::Const(rhs)) => {
                            if rhs.0.is_positive() {
                                (lhs.0 % rhs.0, lhs.1, rhs.1)
                            } else {
                                return Err(EvalError::RemainderNonPositive);
                            }
                        } // (_, Value::Opt(..), _) | (_, _, Value::Opt(..)) => {
                          //     return Err(EvalError::ArithOrCastOption)
                          // }
                    };
                    let rep_out = match out_rep {
                        Some(rep) => NumRep::Concrete(rep),
                        None => {
                            if rep0 == rep1 || rep1.is_auto() {
                                rep0
                            } else if rep0.is_auto() {
                                rep1
                            } else {
                                return Err(EvalError::Ambiguous(rep0, rep1));
                            }
                        }
                    };
                    Ok(Value::Const(TypedConst(raw, rep_out)))
                })
            }
            Expr::UnaryOp(unary_op, expr) => {
                expr.eval_strict(scope)?
                    .map(|expr| match (unary_op.op, expr) {
                        (BasicUnaryOp::Negate, Value::Const(TypedConst(n, rep))) => {
                            let rep_out = match unary_op.out_rep {
                                Some(rep) => NumRep::Concrete(rep),
                                None => rep,
                            };
                            Ok(Value::Const(TypedConst(-n, rep_out)))
                        }
                        (BasicUnaryOp::AbsVal, Value::Const(TypedConst(n, rep))) => {
                            let rep_out = match unary_op.out_rep {
                                Some(rep) => NumRep::Concrete(rep),
                                None => rep,
                            };
                            Ok(Value::Const(TypedConst(n.abs(), rep_out)))
                        }
                        (BasicUnaryOp::IntSucc, Value::Const(TypedConst(n, rep))) => {
                            let rep_out = match unary_op.out_rep {
                                Some(rep) => NumRep::Concrete(rep),
                                None => rep,
                            };
                            Ok(Value::Const(TypedConst(n + BigInt::one(), rep_out)))
                        }
                        (BasicUnaryOp::IntPred, Value::Const(TypedConst(n, rep))) => {
                            let rep_out = match unary_op.out_rep {
                                Some(rep) => NumRep::Concrete(rep),
                                None => rep,
                            };
                            Ok(Value::Const(TypedConst(n - BigInt::one(), rep_out)))
                        }
                    })
            }
            Expr::Cast(cast_op, expr) => expr.eval_strict(scope)?.map(|val| match val {
                Value::Const(TypedConst(num, rep)) => {
                    let num0 = if cast_op.cast_semantics.is_arithmetic() {
                        num
                    } else {
                        bitwise_cast(num, rep, cast_op.out_rep)
                    };
                    Ok(Value::Const(TypedConst(
                        num0,
                        NumRep::Concrete(cast_op.out_rep),
                    )))
                }
            }),
            Expr::NumVar(lbl) => {
                let raw = scope.lookup_var(lbl)?;
                let val = raw.try_into()?;
                Ok(val)
            }
        }
    }

    /// Attempts to evaluate `self` in a given scope, returning `Err` when:
    /// - A referenced variable is not found in-scope
    /// - Division by zero is attempted
    /// - Remainder with a non-positive divisor is attempted
    /// - A binary operation with ambiguous output representation is attempted (i.e. terms have different non-auto reps and operator itself isn't rep-tagged)
    /// - Conversion from [`doodle::Value`](crate::decoder::value::Value) to [`numeric::Value`](Value) fails (i.e. a NumVar is scoped to a non-numeric value)
    pub fn eval<'a, S, V>(&self, scope: &'a S) -> Result<Value, EvalError>
    where
        S: 'a + EvalScope<'a, Output = &'a V, Error = UnknownVarError>,
        V: 'static,
        StrictValue: for<'x> TryFrom<&'x V, Error = CoerceValueError>,
    {
        match self {
            Expr::Const(typed_const) => Ok(Value::Const(typed_const.clone())),
            Expr::BinOp(bin_op, lhs, rhs) => {
                let lhs = lhs.eval(scope)?;
                let rhs = rhs.eval(scope)?;
                let BinOp { op, out_rep } = *bin_op;
                let (raw, rep0, rep1) = match (op, lhs, rhs) {
                    (BasicBinOp::Add, Value::Const(lhs), Value::Const(rhs)) => {
                        (lhs.0 + rhs.0, lhs.1, rhs.1)
                    }
                    (BasicBinOp::Sub, Value::Const(lhs), Value::Const(rhs)) => {
                        (lhs.0 - rhs.0, lhs.1, rhs.1)
                    }
                    (BasicBinOp::Mul, Value::Const(lhs), Value::Const(rhs)) => {
                        (lhs.0 * rhs.0, lhs.1, rhs.1)
                    }
                    (BasicBinOp::Div, Value::Const(lhs), Value::Const(rhs)) => {
                        if rhs.0.is_zero() {
                            return Err(EvalError::DivideByZero);
                        }
                        (lhs.0 / rhs.0, lhs.1, rhs.1)
                    }
                    (BasicBinOp::Rem, Value::Const(lhs), Value::Const(rhs)) => {
                        if rhs.0.is_positive() {
                            (lhs.0 % rhs.0, lhs.1, rhs.1)
                        } else {
                            return Err(EvalError::RemainderNonPositive);
                        }
                    }
                };
                let rep_out = match out_rep {
                    Some(rep) => NumRep::Concrete(rep),
                    None => {
                        if rep0 == rep1 || rep1.is_auto() {
                            rep0
                        } else if rep0.is_auto() {
                            rep1
                        } else {
                            return Err(EvalError::Ambiguous(rep0, rep1));
                        }
                    }
                };
                Ok(Value::Const(TypedConst(raw, rep_out)))
            }
            Expr::UnaryOp(unary_op, expr) => {
                let expr = expr.eval(scope)?;
                match (unary_op.op, expr) {
                    (BasicUnaryOp::Negate, Value::Const(TypedConst(n, rep))) => {
                        let rep_out = match unary_op.out_rep {
                            Some(rep) => NumRep::Concrete(rep),
                            None => rep,
                        };
                        Ok(Value::Const(TypedConst(-n, rep_out)))
                    }
                    (BasicUnaryOp::AbsVal, Value::Const(TypedConst(n, rep))) => {
                        let rep_out = match unary_op.out_rep {
                            Some(rep) => NumRep::Concrete(rep),
                            None => rep,
                        };
                        Ok(Value::Const(TypedConst(n.abs(), rep_out)))
                    }
                    (BasicUnaryOp::IntSucc, Value::Const(TypedConst(n, rep))) => {
                        let rep_out = match unary_op.out_rep {
                            Some(rep) => NumRep::Concrete(rep),
                            None => rep,
                        };
                        Ok(Value::Const(TypedConst(n + BigInt::one(), rep_out)))
                    }
                    (BasicUnaryOp::IntPred, Value::Const(TypedConst(n, rep))) => {
                        let rep_out = match unary_op.out_rep {
                            Some(rep) => NumRep::Concrete(rep),
                            None => rep,
                        };
                        Ok(Value::Const(TypedConst(n - BigInt::one(), rep_out)))
                    }
                }
            }
            Expr::Cast(cast_op, expr) => {
                let val = expr.eval(scope)?;
                let num0 = match val {
                    Value::Const(TypedConst(num, rep)) => {
                        if cast_op.cast_semantics.is_arithmetic() {
                            num
                        } else {
                            bitwise_cast(num, rep, cast_op.out_rep)
                        }
                    }
                };
                Ok(Value::Const(TypedConst(
                    num0,
                    NumRep::Concrete(cast_op.out_rep),
                )))
            }
            Expr::NumVar(lbl) => {
                let raw = scope.lookup_var(lbl)?;
                let val: StrictValue = raw.try_into()?;
                Ok(val.value)
            }
        }
    }
}

#[cfg(test)]
pub mod strategy {
    use super::*;
    use proptest::prelude::*;

    pub fn unsigned_rep_strategy() -> impl Strategy<Value = NumRep> {
        machine_uint_strategy().prop_map(NumRep::Concrete)
    }

    pub fn signed_rep_strategy() -> impl Strategy<Value = NumRep> {
        machine_sint_strategy().prop_map(NumRep::Concrete)
    }

    fn concrete_rep_strategy() -> impl Strategy<Value = NumRep> {
        machine_strategy().prop_map(NumRep::Concrete)
    }

    pub fn numrep_strategy() -> BoxedStrategy<NumRep> {
        prop_oneof![Just(NumRep::Auto), concrete_rep_strategy()].boxed()
    }

    fn machine_uint_strategy() -> impl Strategy<Value = MachineRep> {
        prop_oneof![
            Just(MachineRep::U8),
            Just(MachineRep::U16),
            Just(MachineRep::U32),
            Just(MachineRep::U64),
        ]
    }

    fn machine_sint_strategy() -> impl Strategy<Value = MachineRep> {
        prop_oneof![
            Just(MachineRep::I8),
            Just(MachineRep::I16),
            Just(MachineRep::I32),
            Just(MachineRep::I64),
        ]
    }

    pub fn machine_strategy() -> impl Strategy<Value = MachineRep> {
        prop_oneof![machine_uint_strategy(), machine_sint_strategy(),]
    }

    pub fn small_positive() -> impl Strategy<Value = TypedConst> {
        (1..=64u8).prop_map(|val| TypedConst::from_u8(val))
    }

    pub fn small_negative() -> impl Strategy<Value = TypedConst> {
        (-64..=-1i8).prop_map(|val| TypedConst::from_i8(val))
    }

    pub fn arb_const_from_rep(rep: MachineRep) -> BoxedStrategy<TypedConst> {
        match rep {
            MachineRep::U8 => any::<u8>().prop_map(TypedConst::from_u8).boxed(),
            MachineRep::U16 => any::<u16>().prop_map(TypedConst::from_u16).boxed(),
            MachineRep::U32 => any::<u32>().prop_map(TypedConst::from_u32).boxed(),
            MachineRep::U64 => any::<u64>().prop_map(TypedConst::from_u64).boxed(),
            MachineRep::I8 => any::<i8>().prop_map(TypedConst::from_i8).boxed(),
            MachineRep::I16 => any::<i16>().prop_map(TypedConst::from_i16).boxed(),
            MachineRep::I32 => any::<i32>().prop_map(TypedConst::from_i32).boxed(),
            MachineRep::I64 => any::<i64>().prop_map(TypedConst::from_i64).boxed(),
        }
    }

    pub fn unary_with_rep(rep: MachineRep, term: &BoxedStrategy<Expr>) -> BoxedStrategy<Expr> {
        fn expr_pred(x: Expr, rep: MachineRep) -> Expr {
            Expr::UnaryOp(
                UnaryOp {
                    op: BasicUnaryOp::IntPred,
                    out_rep: Some(rep),
                },
                Box::new(x),
            )
        }
        fn expr_succ(x: Expr, rep: MachineRep) -> Expr {
            Expr::UnaryOp(
                UnaryOp {
                    op: BasicUnaryOp::IntSucc,
                    out_rep: Some(rep),
                },
                Box::new(x),
            )
        }
        fn expr_negate(x: Expr, rep: MachineRep) -> Expr {
            Expr::UnaryOp(
                UnaryOp {
                    op: BasicUnaryOp::Negate,
                    out_rep: Some(rep),
                },
                Box::new(x),
            )
        }
        fn expr_abs(x: Expr, rep: MachineRep) -> Expr {
            Expr::UnaryOp(
                UnaryOp {
                    op: BasicUnaryOp::AbsVal,
                    out_rep: Some(rep),
                },
                Box::new(x),
            )
        }

        // TODO - swap in arb_expr_with_rep once all shallow constructions are tested
        let strat = Strategy::prop_union(
            term.clone().prop_map(move |x| expr_pred(x, rep)).boxed(),
            term.clone().prop_map(move |x| expr_succ(x, rep)).boxed(),
        );

        if rep.is_signed() {
            prop_oneof![
                strat,
                term.clone().prop_map(move |x| expr_negate(x, rep)),
                term.clone().prop_map(move |x| expr_abs(x, rep)),
            ]
            .boxed()
        } else {
            prop_oneof![strat, term.clone().prop_map(move |x| expr_abs(x, rep)),].boxed()
        }
    }

    fn subset_rep(rep: MachineRep) -> BoxedStrategy<MachineRep> {
        machine_strategy()
            .prop_filter(
                "sub-expression reps must fit into output rep",
                move |rep1| rep.is_superset(*rep1),
            )
            .boxed()
    }

    pub fn binary_with_rep(rep: MachineRep, term: &BoxedStrategy<Expr>) -> BoxedStrategy<Expr> {
        fn expr_add(x: Expr, y: Expr, rep: MachineRep) -> Expr {
            Expr::BinOp(
                BinOp {
                    op: BasicBinOp::Add,
                    out_rep: Some(rep),
                },
                Box::new(x),
                Box::new(y),
            )
        }
        fn expr_sub(x: Expr, y: Expr, rep: MachineRep) -> Expr {
            Expr::BinOp(
                BinOp {
                    op: BasicBinOp::Sub,
                    out_rep: Some(rep),
                },
                Box::new(x),
                Box::new(y),
            )
        }
        fn expr_mul(x: Expr, y: Expr, rep: MachineRep) -> Expr {
            Expr::BinOp(
                BinOp {
                    op: BasicBinOp::Mul,
                    out_rep: Some(rep),
                },
                Box::new(x),
                Box::new(y),
            )
        }
        fn expr_div(x: Expr, y: Expr, rep: MachineRep) -> Expr {
            Expr::BinOp(
                BinOp {
                    op: BasicBinOp::Div,
                    out_rep: Some(rep),
                },
                Box::new(x),
                Box::new(y),
            )
        }
        fn expr_rem(x: Expr, y: Expr, rep: MachineRep) -> Expr {
            Expr::BinOp(
                BinOp {
                    op: BasicBinOp::Rem,
                    out_rep: Some(rep),
                },
                Box::new(x),
                Box::new(y),
            )
        }

        prop_compose! {
            fn term_pair(rep: MachineRep, term1: BoxedStrategy<Expr>, term2: BoxedStrategy<Expr>)
                        (rep1 in subset_rep(rep), rep2 in subset_rep(rep), tc1 in term1, tc2 in term2) -> (Expr, Expr) {
                            (tc1.replace_rep(rep1), tc2.replace_rep(rep2))
            }
        }

        prop_oneof![
            term_pair(rep, term.clone(), term.clone()).prop_map(move |(l, r)| expr_add(l, r, rep)),
            term_pair(rep, term.clone(), term.clone()).prop_map(move |(l, r)| expr_sub(l, r, rep)),
            term_pair(rep, term.clone(), term.clone()).prop_map(move |(l, r)| expr_mul(l, r, rep)),
            term_pair(rep, term.clone(), term.clone()).prop_map(move |(l, r)| expr_div(l, r, rep)),
            term_pair(rep, term.clone(), term.clone()).prop_map(move |(l, r)| expr_rem(l, r, rep)),
        ]
        .boxed()
    }

    prop_compose! {
        fn cast_to_rep(rep: MachineRep, term: &BoxedStrategy<Expr>)
                       (x in term.clone(), r in subset_rep(rep)) -> Expr {
            if r == rep {
                return x.replace_rep(r);
            }
            Expr::Cast(CastOp::arith(rep), Box::new(x.replace_rep(r)))
        }
    }

    pub fn arb_expr_with_rep<const N: usize>(
        rep: MachineRep,
        vars: [(&'static str, MachineRep); N],
    ) -> BoxedStrategy<Expr> {
        let depth = 8;
        let max_nodes = 64;

        let leaf = if vars.is_empty() {
            arb_const_from_rep(rep).prop_map(Expr::Const).boxed()
        } else {
            prop_oneof![
                arb_const_from_rep(rep).prop_map(Expr::Const),
                prop::sample::select(vars.to_vec()).prop_map(move |(s, r)| {
                    if r == rep {
                        Expr::NumVar((*s).into())
                    } else {
                        Expr::Cast(CastOp::arith(rep), Box::new(Expr::NumVar((*s).into())))
                    }
                }),
            ]
            .boxed()
        };

        leaf.prop_recursive(depth, max_nodes, 2, move |inner| {
            let term = inner.boxed();
            prop_oneof![
                unary_with_rep(rep, &term),
                binary_with_rep(rep, &term),
                cast_to_rep(rep, &term),
            ]
        })
        .boxed()
    }

    pub fn any_expr() -> impl Strategy<Value = Expr> {
        machine_strategy()
            .prop_flat_map(|rep| arb_expr_with_rep(rep, []))
            .prop_filter("exprs must be well-typed", |x| {
                let mut ie = crate::typecheck::inference::InferenceEngine::new();
                let Ok((v, _)) = ie.infer_var_expr(x) else {
                    return false;
                };
                ie.reify(v.into()).is_some() && x.eval_strict(VOID).is_ok_and(|x| x.is_valid())
            })
    }

    pub fn any_expr_with_vars<const N: usize>(
        vars: [(&'static str, MachineRep); N],
    ) -> impl Strategy<Value = Expr> {
        machine_strategy()
            .prop_flat_map(move |rep| arb_expr_with_rep(rep, vars))
            .prop_filter("expr must contain a var if any", move |x| {
                if vars.is_empty() {
                    return true;
                }
                let mut it = x.iter_vars();
                it.next().is_some()
            })
    }

    pub fn unsigned_expr() -> impl Strategy<Value = Expr> {
        machine_uint_strategy()
            .prop_flat_map(|rep| arb_expr_with_rep(rep, []))
            .prop_filter("exprs must be well-typed", |x| {
                let mut ie = crate::typecheck::inference::InferenceEngine::new();
                let Ok((v, _)) = ie.infer_var_expr(x) else {
                    return false;
                };
                ie.reify(v.into()).is_some_and(|t| !t.to_prim().is_signed())
                    && x.eval_strict(VOID).is_ok_and(|x| x.is_valid())
            })
    }

    pub fn unsigned_expr_with_vars<const N: usize>(
        vars: [(&'static str, MachineRep); N],
    ) -> impl Strategy<Value = Expr> {
        machine_uint_strategy()
            .prop_flat_map(move |rep| arb_expr_with_rep(rep, vars))
            .prop_filter("expr must contain a var if any", move |x| {
                if vars.is_empty() {
                    return true;
                }
                let mut it = x.iter_vars();
                it.next().is_some()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::VOID;
    use super::strategy::*;
    use crate::numeric::core::*;
    use num_traits::One;
    use proptest::prelude::*;

    #[test]
    fn one_plus_one_is_two() -> Result<(), EvalError> {
        let one = TypedConst(BigInt::one(), NumRep::AUTO);
        let should_be_two = Expr::BinOp(
            BinOp {
                op: BasicBinOp::Add,
                out_rep: None,
            },
            Box::new(Expr::Const(one.clone())),
            Box::new(Expr::Const(one)),
        );
        assert!(
            should_be_two
                .eval(VOID)?
                .as_const()
                .unwrap()
                .eq_num(&BigInt::from(2))
        );
        Ok(())
    }

    proptest! {
        #[test]
        fn cast_works(orig in numrep_strategy(), tgt in machine_strategy()) {
            let one = TypedConst(BigInt::one(), orig);
            let casted_one = Expr::Cast(CastOp::arith(tgt), Box::new(Expr::Const(one)));
            let val = casted_one.eval(VOID).unwrap();
            let rep = val.as_const().unwrap().get_rep();
            prop_assert_eq!(rep, NumRep::Concrete(tgt));
        }

        #[test]
        fn auto_is_eagerly_erased(rep in numrep_strategy()) {
            let one = TypedConst(BigInt::one(), NumRep::AUTO);
            let rep_one = TypedConst(BigInt::one(), rep);
            let two_should_be_rep = Expr::BinOp(
                BinOp {
                    op: BasicBinOp::Add,
                    out_rep: None,
                },
                Box::new(Expr::Const(one)),
                Box::new(Expr::Const(rep_one)),
            );
            let actual = two_should_be_rep.eval(VOID).unwrap().as_const().unwrap().get_rep();
            prop_assert_eq!(actual, rep);
        }
    }
}
