use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Result as AResult, anyhow};
use serde::Serialize;

use crate::codegen::rust_ast::MachineSint;
use crate::{
    Label,
    numeric::{
        core::{MachineRep, NumRep},
        elaborator::{IntType, PrimInt},
    },
    typecheck::error::UnificationError,
};

// ANCHOR - basetype-enum
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Hash, PartialOrd, Ord)]
pub enum BaseType {
    Bool,
    U8,
    U16,
    U32,
    U64,
    Char,
}

impl BaseType {
    pub const fn to_static_str(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::Char => "char",
        }
    }
}

impl std::fmt::Display for BaseType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.to_static_str())
    }
}

impl BaseType {
    pub(crate) fn is_numeric(&self) -> bool {
        matches!(self, Self::U8 | Self::U16 | Self::U32 | Self::U64)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Hash, PartialOrd, Ord)]
pub enum SignedIntType {
    I8,
    I16,
    I32,
    I64,
}

impl SignedIntType {
    pub const fn to_static_str(self) -> &'static str {
        match self {
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::I64 => "i64",
        }
    }
}

impl std::fmt::Display for SignedIntType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.to_static_str())
    }
}

macro_rules! from_signed_int {
    ( $( $tgt:ident ),+ ) => {
        $(
            impl From<SignedIntType> for $tgt {
                fn from(s: SignedIntType) -> Self {
                    match s {
                        SignedIntType::I8 => $tgt::I8,
                        SignedIntType::I16 => $tgt::I16,
                        SignedIntType::I32 => $tgt::I32,
                        SignedIntType::I64 => $tgt::I64,
                    }
                }
            }
        )+
    }
}

from_signed_int!(MachineRep, PrimInt, MachineSint);

impl From<SignedIntType> for IntType {
    fn from(s: SignedIntType) -> Self {
        IntType::Prim(PrimInt::from(s))
    }
}

impl From<SignedIntType> for NumRep {
    fn from(s: SignedIntType) -> Self {
        NumRep::Concrete(MachineRep::from(s))
    }
}

/// Narrow sum of [`BaseType`] and [`SignedIntType`], mirroring [`crate::codegen::rust_ast::NumType`]'s
/// `{U(MachineUint), I(MachineSint)}` shape -- used as the target of `BaseKind -> ..` conversions
/// so they stay total without routing through all of [`ValueType`]'s unrelated variants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Hash, PartialOrd, Ord)]
pub enum BaseNumType {
    Unsigned(BaseType),
    Signed(SignedIntType),
}

impl From<BaseNumType> for ValueType {
    fn from(value: BaseNumType) -> Self {
        match value {
            BaseNumType::Unsigned(bt) => ValueType::Base(bt),
            BaseNumType::Signed(sit) => ValueType::Signed(sit),
        }
    }
}

/// Hint attached to Sequence-types to indicate how they are constructed.
///
/// The ordering of hints is significant, and affects how the type is unified with other types.
/// In particular, when two sequences are unified, the lesser-valued of the two hints is retained
/// for the type-outcome. Therefore, if a new hint is added, it should be defined after all hints that
/// supercede it but before any hints that it itself supercedes.
// TODO - refactor into a richer type of format-dictated sequence-properties, which (among other things) records
// whether the producing format can yield `[]` (e.g. `Repeat`, `RepeatUntil*`) or must yield at least one element
// (e.g. a fixed `seq([...])`, `Repeat1`). `TypeChecker::is_empty_var` currently treats every `Seq(Empty)` as void,
// which is wrong for `Repeat(Fail)` (which yields `[]` without failing) and would allow it to prune live variants.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Eq, Ord, Hash, Default, Serialize)]
pub enum SeqBorrowHint {
    #[default]
    /// Hint for arbitrary sequences that may either be constructed synthetically or dynamically,
    /// whether requiring variable-width or context-dependent decoding of a section of
    /// buffer-data, or whose source-bytes are non-contiguous.
    Constructed,
    /// Hint specific to [`ViewFormat::ReadArray`](crate::ViewFormat::ReadArray), which is backed by a fixed slice of the source-buffer
    /// and interpreted dynamically as a series of fixed-width values with a common type and unambiguous
    /// mapping from bytes to values (e.g. `U16Be`).
    ReadArray,
    /// Hint for an implied view (slice) of the buffer-data, e.g. `ViewFormat::CaptureBytes`.
    BufferView,
    /// Hint generated for empty sequences, that is always dropped in favor of any other SeqBorrowHint, and never fails to unify against them.
    Empty,
}

impl SeqBorrowHint {
    /// Returns `true` if the hint is [`SeqBorrowHint::Constructed`].
    pub fn is_constructed(&self) -> bool {
        matches!(self, Self::Constructed)
    }

    /// Returns `true` if the hint is [`SeqBorrowHint::BufferView`].
    pub fn is_buffer_view(&self) -> bool {
        matches!(self, Self::BufferView)
    }

    /// Returns `true` if the hint is [`SeqBorrowHint::ReadArray`].
    pub fn is_read_array(&self) -> bool {
        matches!(self, Self::ReadArray)
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
pub enum ValueType {
    /// Polymorphic hole used for unconstrained parameter types (e.g. the element type for an empty sequence)
    Any,
    /// Bottom type representing value-less modes of failure (e.g. `Format::Fail`)
    Empty,
    /// Model-level type for whatever object type is used to represent the `View` abstraction
    ViewObj,
    /// Place-holding marker type to associate a selectively deferred parse with its proper type
    PhantomData(Box<ValueType>),
    Base(BaseType),
    /// Like [`Any`](Self::Any), but for polymorphic numeric nodes or embedded NumTrees with an `Auto` rep.
    NumericHole,
    Signed(SignedIntType),
    Tuple(Vec<ValueType>),
    Record(Vec<(Label, ValueType)>),
    Union(BTreeMap<Label, ValueType>),
    Seq(Box<ValueType>),
    Option(Box<ValueType>),
    /// Reference to the registered type of the format at the given level of a `FormatModule`.
    ///
    /// Only occurs within the type of a recursive-batch member (see
    /// `FormatModule::define_batch_recvar`), at the point where that type refers back to a
    /// batch level whose type is still being expanded, which no finite `ValueType` could otherwise
    /// express. The referenced type always has a structural head (never another `Rec`, nor a base
    /// or numeric type). Resolved via [`ValueType::unify_with`] and `TypeScope`'s unfolding.
    Rec(usize),
}

impl From<BaseType> for ValueType {
    fn from(b: BaseType) -> Self {
        ValueType::Base(b)
    }
}

impl From<SignedIntType> for ValueType {
    fn from(s: SignedIntType) -> Self {
        ValueType::Signed(s)
    }
}

mod __impl {
    use super::{BaseType, SignedIntType, ValueType};
    use crate::numeric::{MachineRep, NumRep, PrimInt, elaborator::IntType};

    macro_rules! from_uin {
        ( $( $src:ident ),+ ) => {
            $(
                impl From<$src> for ValueType {
                    fn from(value: $src) -> Self {
                        match value {
                            $src::U8 => ValueType::Base(BaseType::U8),
                            $src::U16 => ValueType::Base(BaseType::U16),
                            $src::U32 => ValueType::Base(BaseType::U32),
                            $src::U64 => ValueType::Base(BaseType::U64),
                            $src::I8 => ValueType::Signed(SignedIntType::I8),
                            $src::I16 => ValueType::Signed(SignedIntType::I16),
                            $src::I32 => ValueType::Signed(SignedIntType::I32),
                            $src::I64 => ValueType::Signed(SignedIntType::I64),
                        }
                    }
                }
            )+
        }
    }

    from_uin!(PrimInt, MachineRep);

    impl From<NumRep> for ValueType {
        fn from(value: NumRep) -> Self {
            match value {
                NumRep::Auto => ValueType::NumericHole,
                NumRep::Concrete(m) => m.into(),
            }
        }
    }

    impl From<IntType> for ValueType {
        fn from(value: IntType) -> Self {
            let IntType::Prim(prim) = value;
            prim.into()
        }
    }
}

impl ValueType {
    pub const BOOL: ValueType = ValueType::Base(BaseType::Bool);
    pub const UNIT: ValueType = ValueType::Tuple(Vec::new());

    pub const U8: ValueType = ValueType::Base(BaseType::U8);
    pub const U16: ValueType = ValueType::Base(BaseType::U16);
    pub const U32: ValueType = ValueType::Base(BaseType::U32);
    pub const U64: ValueType = ValueType::Base(BaseType::U64);

    pub const I8: ValueType = ValueType::Signed(SignedIntType::I8);
    pub const I16: ValueType = ValueType::Signed(SignedIntType::I16);
    pub const I32: ValueType = ValueType::Signed(SignedIntType::I32);
    pub const I64: ValueType = ValueType::Signed(SignedIntType::I64);

    /// Helper function for constructing `ValueType::Option`.
    pub fn option(ty: Self) -> ValueType {
        ValueType::Option(Box::new(ty))
    }

    /// Given a `ValueType::Record` as `self` along with an identifier `label` that is a field of `self`,
    /// returns the corresponding type for said field.
    ///
    /// # Panics
    ///
    /// Will panic if `self` is not a record type, or if `label` is not a field of `self`.
    pub(crate) fn record_proj(&self, label: &str) -> ValueType {
        match self {
            ValueType::Record(fields) => match fields.iter().find(|(l, _)| label == l) {
                Some((_, t)) => t.clone(),
                None => panic!(
                    "ValueType::record_proj: field `{label}` not found in record type: {self:?}"
                ),
            },
            _ => panic!("projection `_.{label}` failed: expected record type, found {self:?}"),
        }
    }

    /// Deconstructs a `ValueType::Tuple` into its component types, preserving the original order.
    ///
    /// Returns `Err` if `self` is not a tuple type.
    pub(crate) fn try_into_tuple_type(self) -> AResult<Vec<ValueType>> {
        match self {
            ValueType::Tuple(ts) => Ok(ts),
            t => Err(anyhow!("type is not a tuple: {t:?}")),
        }
    }

    /// Returns a borrowed slice of the component types of a `ValueType::Tuple`.
    ///
    /// Returns `Err` if `self` is not a tuple type.`
    pub(crate) fn try_as_tuple_type(&self) -> AResult<&[ValueType]> {
        match self {
            ValueType::Tuple(ts) => Ok(ts.as_slice()),
            t => Err(anyhow!("type is not a tuple: {t:?}")),
        }
    }

    /// Performs standalone unification between `self` and `other`.
    ///
    /// A [`ValueType::Rec`] unifies only with an identical `Rec`; use [`Self::unify_with`] to
    /// resolve one against the types it refers to.
    pub fn unify(&self, other: &ValueType) -> Result<ValueType, UnificationError<ValueType>> {
        self.unify_with(other, &[])
    }

    /// Unifies `self` and `other`, resolving each [`ValueType::Rec(level)`](ValueType::Rec) to
    /// `rec_types[level]` (typically a `FormatModule`'s registered format types).
    pub fn unify_with(
        &self,
        other: &ValueType,
        rec_types: &[ValueType],
    ) -> Result<ValueType, UnificationError<ValueType>> {
        let t = self.unify_rec(other, rec_types, &mut HashMap::new())?;
        match (self, other, &t) {
            // nothing was unfolded
            (ValueType::Rec(_), ValueType::Any | ValueType::Empty, _)
            | (ValueType::Any | ValueType::Empty, ValueType::Rec(_), _) => Ok(t),
            (ValueType::Rec(l1), ValueType::Rec(l2), _) if l1 == l2 => Ok(t),
            // `unify_rec` folds its result where it can, but the outermost type is left unfolded
            (_, _, ValueType::Rec(level)) => Ok(rec_types[*level].clone()),
            _ => Ok(t),
        }
    }

    /// Low-level helper for [`Self::unify_with`]. `memo` holds the pairs of types, at least one of
    /// them a `Rec`, that have been met so far. Pairs already being unified further up the
    /// call-stack (`None`) are taken to unify (coinductively), so that unifying two recursive
    /// types terminates. Pairs that have already been unified (`Some`), as in an earlier field of
    /// the same tuple, reuse that result.
    ///
    /// Pairs with only one `Rec` side are recorded too, not just pairs of `Rec` levels. Members of
    /// a recursive batch are expanded to different depths, so the walk can alternate between
    /// unfolding the left side and unfolding the right side without ever meeting two `Rec`s at
    /// once (e.g. a member's `Rec(v)` against another member's expansion of `v`, which refers back
    /// to that other member). Every type in a recorded pair is one of the inputs, or a part of one
    /// of them or of `rec_types`, so there are finitely many such pairs.
    fn unify_rec(
        &self,
        other: &ValueType,
        rec_types: &[ValueType],
        memo: &mut HashMap<(ValueType, ValueType), Option<ValueType>>,
    ) -> Result<ValueType, UnificationError<ValueType>> {
        match (self, other) {
            (ValueType::Empty, ValueType::Empty) => Ok(ValueType::Empty),

            // NOTE - we have to specify these patterns before the similar cases for Empty because we want (Empty, Any) in either order to yield Empty
            (ValueType::Any, rhs) => Ok(rhs.clone()),
            (lhs, ValueType::Any) => Ok(lhs.clone()),

            (ValueType::Empty, rhs) => Ok(rhs.clone()),
            (lhs, ValueType::Empty) => Ok(lhs.clone()),

            (ValueType::NumericHole, rhs) if rhs.is_numeric() => Ok(rhs.clone()),
            (lhs, ValueType::NumericHole) if lhs.is_numeric() => Ok(lhs.clone()),

            (ValueType::Rec(l1), ValueType::Rec(l2)) if l1 == l2 => Ok(ValueType::Rec(*l1)),
            (ValueType::Rec(level), _) | (_, ValueType::Rec(level)) => {
                let pair = (self.clone(), other.clone());
                match memo.get(&pair) {
                    Some(Some(t)) => return Ok(t.clone()),
                    Some(None) => return Ok(ValueType::Rec(*level)),
                    None => {}
                }
                memo.insert(pair.clone(), None);

                let unfold = |t| match t {
                    &ValueType::Rec(level) => rec_types.get(level).ok_or_else(|| {
                        UnificationError::Unsatisfiable(self.clone(), other.clone())
                    }),
                    _ => Ok(t),
                };
                let (lhs, rhs) = (unfold(self)?, unfold(other)?);
                let t = lhs.unify_rec(rhs, rec_types, memo)?;

                // If one side is a `Rec` that the other adds nothing to, the result is that `Rec`:
                // expanding it everywhere it occurs can be exponential in the depth of the type.
                let t = match (self, other) {
                    (ValueType::Rec(_), _) if t == *lhs => self.clone(),
                    (_, ValueType::Rec(_)) if t == *rhs => other.clone(),
                    _ => t,
                };
                memo.insert(pair, Some(t.clone()));
                Ok(t)
            }

            (ValueType::ViewObj, ValueType::ViewObj) => Ok(ValueType::ViewObj),
            (ValueType::Base(b1), ValueType::Base(b2)) => {
                if b1 == b2 {
                    Ok(ValueType::Base(*b1))
                } else {
                    Err(UnificationError::Unsatisfiable(self.clone(), other.clone()))
                }
            }
            (ValueType::Signed(s1), ValueType::Signed(s2)) => {
                if s1 == s2 {
                    Ok(ValueType::Signed(*s1))
                } else {
                    Err(UnificationError::Unsatisfiable(self.clone(), other.clone()))
                }
            }
            (ValueType::Tuple(ts1), ValueType::Tuple(ts2)) => {
                if ts1.len() != ts2.len() {
                    // tuple arity mismatch
                    return Err(UnificationError::Unsatisfiable(self.clone(), other.clone()));
                }
                let mut ts = Vec::new();
                for (t1, t2) in Iterator::zip(ts1.iter(), ts2.iter()) {
                    ts.push(t1.unify_rec(t2, rec_types, memo)?);
                }
                Ok(ValueType::Tuple(ts))
            }
            (ValueType::Record(fs1), ValueType::Record(fs2)) => {
                if fs1.len() != fs2.len() {
                    // field count mismatch
                    return Err(UnificationError::Unsatisfiable(self.clone(), other.clone()));
                }
                // NOTE - because fields are parsed in declared order, two records with conflicting field orders are not operationally equivalent
                let mut fs = Vec::new();
                for ((l1, t1), (l2, t2)) in Iterator::zip(fs1.iter(), fs2.iter()) {
                    if l1 != l2 {
                        // field label mismatch
                        return Err(UnificationError::Unsatisfiable(self.clone(), other.clone()));
                    }
                    fs.push((l1.clone(), t1.unify_rec(t2, rec_types, memo)?));
                }
                Ok(ValueType::Record(fs))
            }
            (ValueType::Union(bs1), ValueType::Union(bs2)) => {
                let mut bs: BTreeMap<Label, ValueType> = BTreeMap::new();

                // NOTE - ordered, as the result can depend on which position meets a pair first
                let keys = bs1.keys().chain(bs2.keys()).collect::<BTreeSet<_>>();

                for key in keys {
                    match (bs1.get(key), bs2.get(key)) {
                        (Some(t1), Some(t2)) => {
                            let t = t1.unify_rec(t2, rec_types, memo)?;
                            bs.insert(key.clone(), t);
                        }
                        (Some(t), None) | (None, Some(t)) => {
                            bs.insert(key.clone(), t.clone());
                        }
                        (None, None) => unreachable!("key must appear in at least one operand"),
                    }
                }

                Ok(ValueType::Union(bs))
            }
            (ValueType::Seq(t1), ValueType::Seq(t2)) => {
                Ok(ValueType::Seq(Box::new(t1.unify_rec(t2, rec_types, memo)?)))
            }
            (ValueType::Option(t1), ValueType::Option(t2)) => Ok(ValueType::Option(Box::new(
                t1.unify_rec(t2, rec_types, memo)?,
            ))),
            (ValueType::PhantomData(t1), ValueType::PhantomData(t2)) => Ok(ValueType::PhantomData(
                Box::new(t1.unify_rec(t2, rec_types, memo)?),
            )),
            (t1, t2) => Err(UnificationError::Unsatisfiable(t1.clone(), t2.clone())),
        }
    }

    pub(crate) fn is_numeric(&self) -> bool {
        match self {
            ValueType::Base(b) => b.is_numeric(),
            ValueType::NumericHole | ValueType::Signed(_) => true,
            _ => false,
        }
    }

    /// Returns `true` for unsigned machine-integer types and for `NumericHole` (Auto), but not for signed types.
    ///
    /// This is the registration-side counterpart of the TypeChecker's `BaseSet::UAny` and `BaseSet::UAny32`
    /// (which differ only in their default width when no unique solution is otherwise determined).
    pub(crate) fn is_unsigned_or_auto(&self) -> bool {
        match self {
            ValueType::Base(b) => b.is_numeric(),
            ValueType::NumericHole => true,
            _ => false,
        }
    }
}

/// Alias to reduce the number of code-sites we need to update if we pick a different Smart-Pointer type
/// as the backer of `TypeHint`
pub(crate) type Container<T> = std::rc::Rc<T>; // Box<T>;

#[repr(transparent)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TypeHint(Container<ValueType>);

impl TypeHint {
    pub fn into_inner(&self) -> &Container<ValueType> {
        &self.0
    }
}

impl AsRef<ValueType> for TypeHint {
    fn as_ref(&self) -> &ValueType {
        self.0.as_ref()
    }
}

impl Serialize for TypeHint {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.0.serialize(serializer)
    }
}

impl From<ValueType> for TypeHint {
    fn from(t: ValueType) -> Self {
        Self(Container::new(t))
    }
}

pub(crate) mod augmented {
    use super::*;
    use crate::numeric::elaborator::PrimInt;

    #[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
    pub enum AugValueType {
        Any,
        Empty,
        ViewObj,
        NumericHole,
        Bool,
        Char,
        Int(PrimInt),
        Tuple(Vec<AugValueType>),
        Record(Vec<(Label, AugValueType)>),
        Union(BTreeMap<Label, AugValueType>),
        Seq(Box<AugValueType>, SeqBorrowHint),
        Option(Box<AugValueType>),
        PhantomData(Box<AugValueType>),
    }

    impl AugValueType {
        pub const UNIT: Self = AugValueType::Tuple(Vec::new());
    }

    impl From<BaseType> for AugValueType {
        fn from(t: BaseType) -> Self {
            match t {
                BaseType::Bool => AugValueType::Bool,
                BaseType::Char => AugValueType::Char,
                BaseType::U8 => AugValueType::Int(PrimInt::U8),
                BaseType::U16 => AugValueType::Int(PrimInt::U16),
                BaseType::U32 => AugValueType::Int(PrimInt::U32),
                BaseType::U64 => AugValueType::Int(PrimInt::U64),
            }
        }
    }

    impl From<ValueType> for AugValueType {
        fn from(t: ValueType) -> Self {
            match t {
                ValueType::NumericHole => AugValueType::NumericHole,
                ValueType::Any => AugValueType::Any,
                ValueType::Empty => AugValueType::Empty,
                ValueType::ViewObj => AugValueType::ViewObj,
                ValueType::Base(BaseType::Bool) => AugValueType::Bool,
                ValueType::Base(BaseType::Char) => AugValueType::Char,
                ValueType::Base(BaseType::U8) => AugValueType::Int(PrimInt::U8),
                ValueType::Base(BaseType::U16) => AugValueType::Int(PrimInt::U16),
                ValueType::Base(BaseType::U32) => AugValueType::Int(PrimInt::U32),
                ValueType::Base(BaseType::U64) => AugValueType::Int(PrimInt::U64),
                ValueType::Signed(s) => AugValueType::Int(PrimInt::from(s)),
                ValueType::Tuple(ts) => {
                    AugValueType::Tuple(ts.into_iter().map(From::from).collect())
                }
                ValueType::Record(fs) => {
                    AugValueType::Record(fs.into_iter().map(|(l, t)| (l, From::from(t))).collect())
                }
                ValueType::Union(bs) => {
                    AugValueType::Union(bs.into_iter().map(|(l, t)| (l, From::from(t))).collect())
                }
                ValueType::Seq(t) => {
                    AugValueType::Seq(Box::new(From::from(*t)), SeqBorrowHint::default())
                }
                ValueType::Option(t) => AugValueType::Option(Box::new(From::from(*t))),
                ValueType::PhantomData(t) => AugValueType::PhantomData(Box::new(From::from(*t))),
                // Only converted from type annotations, never from a registered format type
                ValueType::Rec(level) => {
                    panic!("ValueType::Rec({level}) is not a valid type annotation")
                }
            }
        }
    }

    impl From<AugValueType> for ValueType {
        fn from(t: AugValueType) -> Self {
            match t {
                AugValueType::Any => ValueType::Any,
                AugValueType::Empty => ValueType::Empty,
                AugValueType::ViewObj => ValueType::ViewObj,
                AugValueType::Int(int_t) => ValueType::from(int_t),
                AugValueType::NumericHole => ValueType::NumericHole,
                AugValueType::Bool => ValueType::Base(BaseType::Bool),
                AugValueType::Char => ValueType::Base(BaseType::Char),
                AugValueType::Tuple(ts) => {
                    ValueType::Tuple(ts.into_iter().map(From::from).collect())
                }
                AugValueType::Record(fs) => {
                    ValueType::Record(fs.into_iter().map(|(l, t)| (l, From::from(t))).collect())
                }
                AugValueType::Union(bs) => {
                    ValueType::Union(bs.into_iter().map(|(l, t)| (l, From::from(t))).collect())
                }
                AugValueType::Seq(t, _) => ValueType::Seq(Box::new(From::from(*t))),
                AugValueType::Option(t) => ValueType::Option(Box::new(From::from(*t))),
                AugValueType::PhantomData(t) => ValueType::PhantomData(Box::new(From::from(*t))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn union(branches: impl IntoIterator<Item = (&'static str, ValueType)>) -> ValueType {
        ValueType::Union(
            branches
                .into_iter()
                .map(|(l, t)| (Label::Borrowed(l), t))
                .collect(),
        )
    }

    fn seq(t: ValueType) -> ValueType {
        ValueType::Seq(Box::new(t))
    }

    /// Unifying a `Rec` against a batch member's expansion of the same type terminates when the
    /// two are unrolled to different depths, so that the walk never has a `Rec` on both sides.
    ///
    /// Level 0 is `value = arr: [value] | dict: [value]`, and level 1 is `dict`, expanded one
    /// step further, as `[arr: [value] | dict: dict]`. Unifying `Rec(0)` with the element of
    /// level 1 unfolds level 0, then (in the `dict` branch) level 1, and returns to the start.
    #[test]
    fn unify_misaligned_rec_terminates() {
        let value = union([
            ("arr", seq(ValueType::Rec(0))),
            ("dict", seq(ValueType::Rec(0))),
        ]);
        let dict_elem = union([("arr", seq(ValueType::Rec(0))), ("dict", ValueType::Rec(1))]);
        let rec_types = [value, seq(dict_elem.clone())];

        // The two types are equal up to unfolding, so unification succeeds in either order
        // (the exact unrolling of the result depends on the order).
        assert!(ValueType::Rec(0).unify_with(&dict_elem, &rec_types).is_ok());
        assert!(dict_elem.unify_with(&ValueType::Rec(0), &rec_types).is_ok());
    }

    /// The coinductive assumption doesn't make unequal recursive types unify.
    #[test]
    fn unify_misaligned_rec_mismatch_fails() {
        let value = union([
            ("arr", seq(ValueType::Rec(0))),
            ("dict", seq(ValueType::Rec(0))),
        ]);
        let other = union([
            ("arr", seq(ValueType::Base(BaseType::U8))),
            ("dict", ValueType::Rec(1)),
        ]);
        let rec_types = [value, seq(other.clone())];
        assert!(ValueType::Rec(0).unify_with(&other, &rec_types).is_err());
    }

    /// The same pair of types unifies to the same type at each position, whichever side of it is
    /// a `Rec`, with the variants of both sides.
    #[test]
    fn unify_rec_siblings_agree() {
        let pair = |t: &ValueType| ValueType::Tuple(vec![t.clone(), t.clone()]);
        let (a, b) = (
            union([("A", ValueType::UNIT)]),
            union([("B", ValueType::UNIT)]),
        );
        let both = union([("A", ValueType::UNIT), ("B", ValueType::UNIT)]);
        let rec_types = [a, b.clone()];
        let cases = [
            (ValueType::Rec(0), b.clone()),
            (b, ValueType::Rec(0)),
            (ValueType::Rec(0), ValueType::Rec(1)),
        ];
        for (lhs, rhs) in cases {
            let t = pair(&lhs).unify_with(&pair(&rhs), &rec_types).unwrap();
            assert_eq!(t, pair(&both), "{lhs:?} with {rhs:?}");
        }
    }

    /// Where every position holds a `Rec` whose type the other side adds nothing to, unification
    /// doesn't expand that type at each of them, which would be exponential in the depth.
    #[test]
    fn unify_rec_siblings_stay_folded() {
        const DEPTH: usize = 64;
        // `rec_types[i]` refers to `rec_types[i + 1]` twice
        let node = |t: ValueType| union([("node", ValueType::Tuple(vec![t.clone(), t]))]);
        let mut rec_types: Vec<ValueType> = (1..DEPTH).map(|i| node(ValueType::Rec(i))).collect();
        rec_types.push(union([("leaf", ValueType::UNIT)]));
        // the same types again, `DEPTH` levels up
        rec_types.extend((1..DEPTH).map(|i| node(ValueType::Rec(DEPTH + i))));
        rec_types.push(union([("leaf", ValueType::UNIT)]));

        let t = ValueType::Rec(0)
            .unify_with(&ValueType::Rec(DEPTH), &rec_types)
            .unwrap();
        assert_eq!(t, rec_types[0]);
    }
}
