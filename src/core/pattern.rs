use crate::alt::{FormatExt, FormatModuleExt, ValueTypeExt};
use crate::bounds::Bounds;
use crate::numeric::core::Bounds as NumBounds;
use crate::{BaseType, Expr, Format, FormatModule, IntoLabel, Label, TypeScope, ValueType};
use anyhow::{Result as AResult, anyhow};
use num_bigint::BigInt;
use serde::Serialize;
use std::collections::HashSet;
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "tag", content = "data")]
pub enum Pattern {
    Binding(Label),
    Wildcard,
    Bool(bool),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    /// Contiguous value-ranges over unsigned integer types.
    ///
    /// The actual value-type of the pattern is inferred from context. A minimum is always required,
    /// but a maximum value may be implicit from this type.
    ///
    /// # Note
    ///
    /// Only works for unsigned-int expression-types. For signed-int expression-types, use [`Pattern::ZRange`]
    /// instead.
    Int(Bounds),
    /// Constant numeric value of arbitrary size and sign, for matching against any numeric type.
    ///
    /// Primarily useful for matching signed-integer types, as negative values cannot be expressed
    /// with any other variant (though [`Pattern::ZConst`] can be used for value-ranges that include negative
    /// values).
    ///
    /// # Note
    ///
    /// Unlike fixed-type patterns (e.g. `U8`), this pattern constructor can accidentally overflow/underflow
    /// the range of the value-type the pattern is applied to, so it should be avoided when there is such
    /// an alternative.
    ZConst(#[serde(serialize_with = "crate::numeric::core::ser_bigint")] BigInt),
    /// Analogue of [`Pattern::Int`] that covers closed ranges over arbitrary-precision integers.
    ///
    /// Primarily used as a replacement for `Pattern::Int` when dealing with signed-int value-types,
    /// which would not otherwise be supported.
    ///
    /// # Note
    ///
    /// On account of the larger memory-footprint, more expensive clones, and the elevated risk of
    /// overflow/underflow, this variant should only be used when [`Pattern::Int`] is ineligible
    /// (namely, when applying to expressions with signed-integer value-types).
    ZRange(NumBounds),
    Char(char),
    Tuple(Vec<Pattern>),
    Variant(Label, Box<Pattern>),
    Seq(Vec<Pattern>),
    Option(Option<Box<Pattern>>),
}

/// Returns `true` if `bounds` is exactly the value range of the unsigned-integer type `b`.
///
/// A range reaching past the type's maximum is not counted, as codegen's `is_pattern_irrefutable`
/// does not count it either (and cannot print it as a pattern over the type).
fn bounds_cover_base(bounds: &Bounds, b: BaseType) -> bool {
    // compared in `u64`: on a 32-bit target, `u64::MAX as usize` would truncate to `u32::MAX`
    let type_max = match b {
        BaseType::U8 => u8::MAX as u64,
        BaseType::U16 => u16::MAX as u64,
        BaseType::U32 => u32::MAX as u64,
        BaseType::U64 => u64::MAX,
        BaseType::Bool | BaseType::Char => return false,
    };
    bounds.min() == 0 && bounds.max().is_none_or(|max| max as u64 == type_max)
}

impl Pattern {
    pub const UNIT: Pattern = Pattern::Tuple(Vec::new());

    /// Helper for [`Pattern::ZConst`] over polymorphic integer literals.
    ///
    /// Can be used to constructing a pattern that matches against a literal integer value, regardless of
    /// the type being matched against. The type `N` is erased and does not need to agree with the
    /// `ValueType` of the match.
    ///
    /// This supports both positive and negative values of signed and unsigned integer types.
    ///
    /// # Notes
    ///
    /// The type of the integer is forced by the type of the expression being matched against,
    /// and may lead to errors if the given `n` is not representable in that type.
    ///
    /// For exampe, `Pattern::z_const(-1)` will match against `ValueType::Int` but will not match against `ValueType::U8`.
    pub fn z_const<N>(n: N) -> Pattern
    where
        BigInt: From<N>,
    {
        Pattern::ZConst(BigInt::from(n))
    }

    ///
    pub fn z_range<N>(min: N, max: N) -> Pattern
    where
        BigInt: From<N>,
    {
        let min = BigInt::from(min);
        let max = BigInt::from(max);
        assert!(min <= max, "invalid range: {min}..{max}");
        Pattern::ZRange(NumBounds::new(min.into(), max.into()))
    }

    /// Constructs a pattern that matches against literal sequence of bytes.
    pub fn from_bytes(bs: &[u8]) -> Pattern {
        Pattern::Seq(bs.iter().copied().map(Pattern::U8).collect())
    }

    pub fn variant(label: impl IntoLabel, value: impl Into<Box<Self>>) -> Self {
        Pattern::Variant(label.into(), value.into())
    }

    /// Constructs a [`Pattern`] represnting a named capture with identifier `name`.
    ///
    #[cfg_attr(
        feature = "underscore_as_pattern_wildcard",
        doc = r#"Special-cases a name of `"_"` to emit [`Pattern::Wildcard`] instead of an identifier-binding."#
    )]
    pub fn binding<Name>(name: Name) -> Pattern
    where
        Name: IntoLabel + AsRef<str>,
    {
        #[cfg(feature = "underscore_as_pattern_wildcard")]
        if name.as_ref() == "_" {
            return Pattern::Wildcard;
        }
        let name = name.into();
        Pattern::Binding(name)
    }

    /// The variables bound by `self`, in order.
    fn binding_names(&self) -> Vec<&Label> {
        match self {
            Pattern::Binding(name) => vec![name],
            Pattern::Tuple(ps) | Pattern::Seq(ps) => {
                ps.iter().flat_map(Pattern::binding_names).collect()
            }
            Pattern::Variant(_, p) => p.binding_names(),
            Pattern::Option(Some(p)) => p.binding_names(),
            Pattern::Wildcard
            | Pattern::Bool(_)
            | Pattern::U8(_)
            | Pattern::U16(_)
            | Pattern::U32(_)
            | Pattern::U64(_)
            | Pattern::Int(_)
            | Pattern::ZConst(_)
            | Pattern::ZRange(_)
            | Pattern::Char(_)
            | Pattern::Option(None) => Vec::new(),
        }
    }

    pub(crate) fn build_scope(&self, scope: &mut TypeScope<'_>, t: Rc<ValueType>) -> AResult<()> {
        let t = match t.as_ref() {
            ValueType::Rec(_) => Rc::new(scope.unfold(ValueType::clone(&t))),
            _ => t,
        };
        match (self, t.as_ref()) {
            (Pattern::Binding(name), t) => {
                // FIXME - do we want to store an Rc<ValueType> in the scope instead, perhaps...?
                scope.push(name.clone(), t.clone());
            }
            (Pattern::Wildcard, _) => {}
            (Pattern::Bool(..), ValueType::Base(BaseType::Bool)) => {}
            (Pattern::U8(..), &ValueType::U8) => {}
            (Pattern::U16(..), &ValueType::U16) => {}
            (Pattern::U32(..), &ValueType::U32) => {}
            (Pattern::U64(..), &ValueType::U64) => {}
            // NOTE - an Auto scrutinee is matched against `U8(n)`..`U64(n)` by value
            (
                Pattern::U8(..) | Pattern::U16(..) | Pattern::U32(..) | Pattern::U64(..),
                ValueType::NumericHole,
            ) => {}
            // REVIEW - should we allow `Pattern::Int` to yield matches for ValueType::Signed(..)?
            (
                Pattern::Int(..),
                ValueType::Base(BaseType::U8 | BaseType::U16 | BaseType::U32 | BaseType::U64)
                | ValueType::NumericHole,
            ) => {}
            // NOTE - a reversed range would be emitted as a range pattern that rustc rejects (E0030)
            (Pattern::ZRange(bounds), _) if bounds.min > bounds.max => {
                return Err(anyhow!(
                    "invalid range pattern: {}..={} (min exceeds max)",
                    bounds.min,
                    bounds.max
                ));
            }
            (Pattern::ZConst(..) | Pattern::ZRange(..), t) if t.is_numeric() => {}
            (Pattern::Tuple(ps), ValueType::Tuple(ts)) if ps.len() == ts.len() => {
                for (p, t) in Iterator::zip(ps.iter(), ts.iter()) {
                    p.build_scope(scope, Rc::new(t.clone()))?;
                }
            }
            (Pattern::Seq(ps), ValueType::Seq(t)) => {
                for p in ps {
                    p.build_scope(scope, Rc::new((**t).clone()))?;
                }
            }
            (Pattern::Option(None), ValueType::Option(_)) => {
                // do nothing
            }
            (Pattern::Option(Some(p)), ValueType::Option(t)) => {
                p.build_scope(scope, Rc::new((**t).clone()))?;
            }
            (Pattern::Variant(label, p), ValueType::Union(branches)) => {
                let Some(t) = branches.get(label) else {
                    return Err(anyhow!("pattern variant {label} not found in {branches:?}"));
                };
                // FIXME - this is pretty bad, but it is hard to do better without more destructive changes
                let tmp = Rc::new(t.clone());
                p.build_scope(scope, tmp)?;
            }
            // `Any` is the placeholder type of a recursive-batch member that registration's
            // first pass has not reached yet (see `FormatModule::infer_batch_types`), which
            // `ValueType::unify` already accepts as-is; the batch is then type-checked
            // properly. So a pattern matches it, with each variable it binds also `Any`.
            (p, ValueType::Any) => {
                for name in p.binding_names() {
                    scope.push(name.clone(), ValueType::Any);
                }
            }
            // `Empty` is the type of a value that never exists (e.g. that of `Format::Fail`),
            // so a pattern matches it vacuously, with each variable it binds also `Empty`.
            // (Registration's `Any` placeholder meeting `Empty` gives `Empty`, so this is also
            // how a placeholder that a match has joined with a `Fail` arm comes to be matched.)
            (p, ValueType::Empty) => {
                for name in p.binding_names() {
                    scope.push(name.clone(), ValueType::Empty);
                }
            }
            (l, r) => return Err(anyhow!("pattern {l:?} does not match type {r:?}")),
        }
        Ok(())
    }

    pub(crate) fn build_scope_ext(
        &self,
        scope: &mut TypeScope<'_, ValueTypeExt>,
        t: Rc<ValueTypeExt>,
    ) -> AResult<()> {
        match (self, t.as_ref()) {
            (Pattern::Binding(name), t) => {
                scope.push(name.clone(), t.clone());
            }
            (Pattern::Wildcard, _) => {}
            (Pattern::Bool(..), ValueTypeExt::Base(BaseType::Bool)) => {}
            (Pattern::U8(..), ValueTypeExt::Base(BaseType::U8)) => {}
            (Pattern::U16(..), ValueTypeExt::Base(BaseType::U16)) => {}
            (Pattern::U32(..), ValueTypeExt::Base(BaseType::U32)) => {}
            (Pattern::U64(..), ValueTypeExt::Base(BaseType::U64)) => {}
            // NOTE - an Auto scrutinee is matched against `U8(n)`..`U64(n)` by value
            (
                Pattern::U8(..) | Pattern::U16(..) | Pattern::U32(..) | Pattern::U64(..),
                ValueTypeExt::NumericHole,
            ) => {}
            (
                Pattern::Int(..),
                ValueTypeExt::Base(BaseType::U8 | BaseType::U16 | BaseType::U32 | BaseType::U64)
                | ValueTypeExt::NumericHole,
            ) => {}
            // NOTE - a reversed range would be emitted as a range pattern that rustc rejects (E0030)
            (Pattern::ZRange(bounds), _) if bounds.min > bounds.max => {
                return Err(anyhow!(
                    "invalid range pattern: {}..={} (min exceeds max)",
                    bounds.min,
                    bounds.max
                ));
            }
            (Pattern::ZConst(..) | Pattern::ZRange(..), t) if t.is_numeric() => {}
            (Pattern::Tuple(ps), ValueTypeExt::Tuple(ts)) if ps.len() == ts.len() => {
                for (p, t) in Iterator::zip(ps.iter(), ts.iter()) {
                    p.build_scope_ext(scope, Rc::new(t.clone()))?;
                }
            }
            (Pattern::Seq(ps), ValueTypeExt::Seq(t)) => {
                for p in ps {
                    p.build_scope_ext(scope, Rc::new((**t).clone()))?;
                }
            }
            (Pattern::Option(None), ValueTypeExt::Option(_)) => {
                // do nothing
            }
            (Pattern::Option(Some(p)), ValueTypeExt::Option(t)) => {
                p.build_scope_ext(scope, Rc::new((**t).clone()))?;
            }
            (Pattern::Variant(label, p), ValueTypeExt::Union(branches)) => {
                let Some(t) = branches.get(label) else {
                    return Err(anyhow!("pattern variant {label} not found in {branches:?}"));
                };
                // FIXME - this is pretty bad, but it is hard to do better without more destructive changes
                let tmp = Rc::new(t.clone());
                p.build_scope_ext(scope, tmp)?;
            }
            // As in `build_scope`
            (p, ValueTypeExt::Any) => {
                for name in p.binding_names() {
                    scope.push(name.clone(), ValueTypeExt::Any);
                }
            }
            (p, ValueTypeExt::Empty) => {
                for name in p.binding_names() {
                    scope.push(name.clone(), ValueTypeExt::Empty);
                }
            }
            (l, r) => return Err(anyhow!("pattern {l:?} does not match type {r:?}")),
        }
        Ok(())
    }

    /// Returns `true` if `self` matches every value of type `t`, as required of the pattern of an
    /// [`Expr::Destructure`].
    ///
    /// Conservative: a pattern other than a binding or wildcard is deemed refutable against a
    /// `NumericHole`, and every `Seq` pattern is refutable, as no `ValueType` fixes the length of a
    /// sequence. A union type is taken as the exact set of variants a value of that type may take,
    /// so a variant pattern is irrefutable against a single-variant union.
    ///
    /// Any pattern passes against `Any` and `Empty`, as in the other checks of registration's own
    /// inference (see "`Any` in registration" in `lib.rs`). `Any` there is a batch member's type
    /// not known yet; `FormatModule::infer_batch_types` repeats this check once it is.
    pub(crate) fn is_irrefutable_for(&self, scope: &TypeScope<'_>, t: &ValueType) -> bool {
        let t = scope.unfold(t.clone());
        match (self, &t) {
            (Pattern::Binding(_) | Pattern::Wildcard, _) => true,
            (_, ValueType::Any | ValueType::Empty) => true,
            (Pattern::Tuple(ps), ValueType::Tuple(ts)) => {
                ps.len() == ts.len()
                    && Iterator::zip(ps.iter(), ts.iter())
                        .all(|(p, t)| p.is_irrefutable_for(scope, t))
            }
            (Pattern::Variant(label, p), ValueType::Union(branches)) => match branches.get(label) {
                Some(t) if branches.len() == 1 => p.is_irrefutable_for(scope, t),
                _ => false,
            },
            (Pattern::Int(bounds), ValueType::Base(b)) => bounds_cover_base(bounds, *b),
            _ => false,
        }
    }

    /// As [`Pattern::is_irrefutable_for`], but over [`ValueTypeExt`].
    pub(crate) fn is_irrefutable_for_ext(&self, t: &ValueTypeExt) -> bool {
        match (self, t) {
            (Pattern::Binding(_) | Pattern::Wildcard, _) => true,
            (_, ValueTypeExt::Any | ValueTypeExt::Empty) => true,
            (Pattern::Tuple(ps), ValueTypeExt::Tuple(ts)) => {
                ps.len() == ts.len()
                    && Iterator::zip(ps.iter(), ts.iter()).all(|(p, t)| p.is_irrefutable_for_ext(t))
            }
            (Pattern::Variant(label, p), ValueTypeExt::Union(branches)) => {
                match branches.get(label) {
                    Some(t) if branches.len() == 1 => p.is_irrefutable_for_ext(t),
                    _ => false,
                }
            }
            (Pattern::Int(bounds), ValueTypeExt::Base(b)) => bounds_cover_base(bounds, *b),
            _ => false,
        }
    }

    pub(crate) fn infer_expr_branch_type(
        &self,
        scope: &TypeScope<'_>,
        head_type: Rc<ValueType>,
        expr: &Expr,
    ) -> AResult<ValueType> {
        let mut pattern_scope = TypeScope::child(scope);
        self.build_scope(&mut pattern_scope, head_type)?;
        expr.infer_type(&pattern_scope)
    }

    pub(crate) fn infer_expr_branch_type_ext(
        &self,
        scope: &TypeScope<'_, ValueTypeExt>,
        head_type: Rc<ValueTypeExt>,
        expr: &Expr,
    ) -> AResult<ValueTypeExt> {
        let mut pattern_scope = TypeScope::child(scope);
        self.build_scope_ext(&mut pattern_scope, head_type)?;
        expr.infer_type_ext(&pattern_scope)
    }
    pub(crate) fn infer_format_branch_type(
        &self,
        scope: &TypeScope<'_>,
        head_type: Rc<ValueType>,
        module: &FormatModule,
        format: &Format,
    ) -> AResult<ValueType> {
        let mut pattern_scope = TypeScope::child(scope);
        self.build_scope(&mut pattern_scope, head_type)?;
        module.infer_format_type(&pattern_scope, format)
    }

    pub(crate) fn infer_format_branch_type_ext(
        &self,
        scope: &TypeScope<'_, ValueTypeExt>,
        head_type: Rc<ValueTypeExt>,
        module: &FormatModuleExt,
        format: &FormatExt,
    ) -> AResult<ValueTypeExt> {
        let mut pattern_scope = TypeScope::child(scope);
        self.build_scope_ext(&mut pattern_scope, head_type)?;
        module.infer_format_ext_type(&pattern_scope, format)
    }

    /// Returns `true` if the pattern introduces a binding that uses the given identifier.
    pub(crate) fn binds_var(&self, name: &str) -> bool {
        match self {
            Pattern::Binding(n) => n == name,
            Pattern::Wildcard => false,
            Pattern::Bool(_)
            | Pattern::U8(_)
            | Pattern::U16(_)
            | Pattern::U32(_)
            | Pattern::U64(_)
            | Pattern::Int(_)
            | Pattern::ZConst(_)
            | Pattern::ZRange(_)
            | Pattern::Char(_) => false,
            Pattern::Tuple(ts) => ts.iter().any(|p| p.binds_var(name)),
            Pattern::Variant(_, p) => p.binds_var(name),
            Pattern::Seq(ps) => ps.iter().any(|p| p.binds_var(name)),
            Pattern::Option(opt_p) => opt_p.as_ref().is_some_and(|p| p.binds_var(name)),
        }
    }

    pub(crate) fn collect_vars(&self, vars: &mut HashSet<Label>) {
        match self {
            Pattern::Binding(name) => {
                vars.insert(name.clone());
            }
            Pattern::Wildcard
            | Pattern::Option(None)
            | Pattern::Bool(_)
            | Pattern::U8(_)
            | Pattern::U16(_)
            | Pattern::U32(_)
            | Pattern::U64(_)
            | Pattern::Int(_)
            | Pattern::ZConst(_)
            | Pattern::ZRange(_)
            | Pattern::Char(_) => {}
            Pattern::Seq(pats) | Pattern::Tuple(pats) => {
                pats.iter().for_each(|p| p.collect_vars(vars))
            }
            Pattern::Option(Some(p)) | Pattern::Variant(_, p) => p.collect_vars(vars),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::helper::{
        bind, chain, compute, expr_destruct, expr_match, fmt_match, i8, var, variant,
    };
    use crate::numeric::core::{Bounds as NumBounds, Number};
    use crate::{Bounds, Expr, FormatModule, Pattern};

    fn register(value: Expr, pattern: Pattern) {
        let mut module = FormatModule::new();
        module.define_format(
            "destructure",
            compute(expr_destruct(value, pattern, Expr::U8(0))),
        );
    }

    #[test]
    #[should_panic(expected = "is refutable")]
    fn refutable_literal_destructure_is_rejected_at_registration() {
        register(Expr::U8(1), Pattern::U8(2));
    }

    #[test]
    #[should_panic(expected = "is refutable")]
    fn seq_destructure_is_rejected_at_registration() {
        register(Expr::Seq(vec![Expr::U8(1)]), Pattern::Seq(vec![bind("x")]));
    }

    #[test]
    fn tuple_destructure_is_accepted() {
        register(
            Expr::Tuple(vec![Expr::U8(1), Expr::U16(2)]),
            Pattern::Tuple(vec![bind("x"), Pattern::Wildcard]),
        );
    }

    #[test]
    fn single_variant_destructure_is_accepted() {
        register(variant("A", Expr::U8(1)), Pattern::variant("A", bind("x")));
    }

    #[test]
    fn full_range_int_destructure_is_accepted() {
        register(Expr::U8(1), Pattern::Int(Bounds::new(0, u8::MAX as usize)));
        register(Expr::U8(1), Pattern::Int(Bounds::at_least(0)));
    }

    /// A range reaching past the type's maximum is refutable, as in codegen, which cannot print
    /// such a range as a pattern over the type.
    #[test]
    #[should_panic(expected = "is refutable")]
    fn int_destructure_past_type_max_is_rejected_at_registration() {
        register(Expr::U8(1), Pattern::Int(Bounds::new(0, 1000)));
    }

    /// `0..=usize::MAX` covers `u64` only where `usize` is 64 bits wide. On a 32-bit target it
    /// misses everything above `u32::MAX`, and before the comparison was done in `u64` it was
    /// counted as covering. It always covers `u32`.
    #[test]
    fn usize_max_bound_covers_u64_only_on_64_bit() {
        use crate::BaseType;
        let full = Bounds::new(0, usize::MAX);
        assert_eq!(
            super::bounds_cover_base(&full, BaseType::U64),
            usize::BITS == 64
        );
        assert!(super::bounds_cover_base(
            &Bounds::new(0, u32::MAX as usize),
            BaseType::U32
        ));
    }

    /// `ZRange` from `min` to `max`, built directly so that no constructor checks the bounds.
    fn raw_z_range(min: i32, max: i32) -> Pattern {
        Pattern::ZRange(NumBounds::new(Number::from(min), Number::from(max)))
    }

    #[test]
    #[should_panic(expected = "invalid range: 0..-128")]
    fn z_range_rejects_reversed_bounds() {
        Pattern::z_range(0, -128);
    }

    #[test]
    #[should_panic(expected = "invalid range pattern: 0..=-128")]
    fn reversed_z_range_in_format_match_is_rejected_at_registration() {
        let mut module = FormatModule::new();
        let format = chain(
            i8(),
            "n",
            fmt_match(var("n"), [(raw_z_range(0, -128), compute(Expr::U8(0)))]),
        );
        module.define_format("test.reversed_zrange", format);
    }

    #[test]
    #[should_panic(expected = "invalid range pattern: 0..=-128")]
    fn reversed_z_range_in_expr_match_is_rejected_at_registration() {
        let mut module = FormatModule::new();
        let expr = expr_match(
            var("n"),
            [
                (raw_z_range(0, -128), Expr::U8(0)),
                (Pattern::Wildcard, Expr::U8(1)),
            ],
        );
        module.define_format("test.reversed_zrange", chain(i8(), "n", compute(expr)));
    }

    #[test]
    fn single_value_z_range_is_accepted() {
        let mut module = FormatModule::new();
        let expr = expr_match(
            var("n"),
            [
                (Pattern::z_range(-1, -1), Expr::U8(0)),
                (Pattern::Wildcard, Expr::U8(1)),
            ],
        );
        module.define_format("test.zrange", chain(i8(), "n", compute(expr)));
    }
}
