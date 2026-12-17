use anyhow::{Result as AResult, anyhow};
use serde::Serialize;

use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

use crate::bounds::Bounds;
use crate::numeric::core::{Expr as NumExpr, VOID};
use crate::{
    BaseType, IntoLabel, Label, Pattern, TypeHint, TypeScope, ValueKind, ValueType, alt, numeric,
};

pub(crate) fn mk_value_expr(vt: &ValueType) -> Option<Expr> {
    match vt {
        ValueType::Any | ValueType::Empty => None,
        ValueType::ViewObj | ValueType::PhantomData(..) => None,
        ValueType::Base(b) => Some(match b {
            BaseType::Bool => Expr::Bool(false),
            BaseType::U8 => Expr::U8(0),
            BaseType::U16 => Expr::U16(0),
            BaseType::U32 => Expr::U32(0),
            BaseType::U64 => Expr::U64(0),
            BaseType::Char => Expr::AsChar(Box::new(Expr::U32(0))),
        }),
        ValueType::NumericHole => Some(Expr::Numeric(Box::new(NumExpr::Const(
            numeric::TypedConst::from_u8(0),
        )))),
        ValueType::Signed(t) => Some(Expr::Numeric(Box::new(NumExpr::Const(
            numeric::TypedConst::new(-1, (*t).into()),
        )))),
        ValueType::Tuple(ts) => {
            let mut xs = Vec::with_capacity(ts.len());
            for t in ts {
                xs.push(mk_value_expr(t)?);
            }
            Some(Expr::Tuple(xs))
        }
        ValueType::Record(fs) => {
            let mut xs = Vec::with_capacity(fs.len());
            for (lbl, t) in fs {
                xs.push((lbl.clone(), mk_value_expr(t)?));
            }
            Some(Expr::Record(xs))
        }
        ValueType::Union(branches) => {
            let (lbl, branch) = branches.first_key_value()?;
            Some(Expr::Variant(lbl.clone(), Box::new(mk_value_expr(branch)?)))
        }
        ValueType::Seq(t) => Some(Expr::Seq(vec![mk_value_expr(t.as_ref())?])),
        ValueType::Option(t) => Some(Expr::LiftOption(Some(Box::new(mk_value_expr(t)?)))),
        ValueType::Rec(_) => None,
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug, Serialize)]
pub enum IntRel {
    Eq,
    Ne,
    Lt,
    Gt,
    Lte,
    Gte,
}

#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug, Serialize)]
pub enum Arith {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    BitAnd,
    BitOr,
    Shl,
    Shr,
    BoolOr,
    BoolAnd,
}

#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug, Serialize)]
pub enum UnaryOp {
    /// BoolNot models the Rust-native operation `!`
    BoolNot,
    /// The successor function over any integral type (behavior unspecified when applied to max_val)
    IntSucc,
    /// The predecessor function over any integral type (behavior unspecified when applied to min_val)
    IntPred,
}

/// How [`Expr::FindByKey`] searches its sequence, and so which element it returns when several
/// have the query key.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize)]
pub enum KeySearch {
    /// Binary search, for a sequence sorted by key (ascending). Of several matches, the first
    /// (leftmost) is returned.
    Sorted,
    /// Linear search from the start: the first match is returned.
    First,
    /// Linear search from the end: the last match is returned (as when a later entry overrides an
    /// earlier one, e.g. a PDF dictionary key).
    Last,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
#[serde(tag = "tag", content = "data")]
pub enum Expr {
    Var(Label),
    Bool(bool),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    Tuple(Vec<Expr>),
    TupleProj(Box<Expr>, usize),
    Record(Vec<(Label, Expr)>),
    RecordProj(Box<Expr>, Label),
    Variant(Label, Box<Expr>),
    Seq(Vec<Expr>),

    Numeric(Box<NumExpr>),

    Match(Box<Expr>, Vec<(Pattern, Expr)>),
    /// Destructure: binds an expression to an irrefutable pattern; used for destructuring tuples or single-variant enums.
    ///
    /// Irrefutability is checked against the head's inferred type when the enclosing format is registered.
    Destructure(Box<Expr>, Pattern, Box<Expr>),

    Lambda(Label, Box<Expr>),

    IntRel(IntRel, Box<Expr>, Box<Expr>),
    Arith(Arith, Box<Expr>, Box<Expr>),
    Unary(UnaryOp, Box<Expr>),

    AsU8(Box<Expr>),
    AsU16(Box<Expr>),
    AsU32(Box<Expr>),
    AsU64(Box<Expr>),
    AsChar(Box<Expr>),

    U16Be(Box<Expr>),
    U16Le(Box<Expr>),
    U32Be(Box<Expr>),
    U32Le(Box<Expr>),
    U64Be(Box<Expr>),
    U64Le(Box<Expr>),

    SeqLength(Box<Expr>),
    /// SubSeq :: \[T\] -> start:U32 -> length:U32 -> \[T\] (start >= 0, length >= 0, start + length <= length of sequence)
    SubSeq(Box<Expr>, Box<Expr>, Box<Expr>),
    /// SeqIx :: \[T\] -> ix:U32 -> T (panic on unguarded OOB index)
    SeqIx(Box<Expr>, Box<Expr>),
    /// SubSeqInflate :: \[T\] -> start:U32 -> length:U32 -> \[T\] (start >= 0, length >= 0)
    SubSeqInflate(Box<Expr>, Box<Expr>, Box<Expr>),
    /// FlatMap :: (T -> \[U\]) -> \[T\] -> \[U\]
    FlatMap(Box<Expr>, Box<Expr>),
    /// FlatMapAccum :: ((Acc, T) -> (Acc, \[U\])) -> Acc -> TypeRep Acc -> \[T\] -> \[U\]
    FlatMapAccum(Box<Expr>, Box<Expr>, TypeHint, Box<Expr>),
    /// FlatMapList :: ((\[U\], T) -> \[U\]) -> TypeRep U -> \[T\] -> \[U\] (lambda call yields a run of values to append to the final list)
    FlatMapList(Box<Expr>, TypeHint, Box<Expr>),
    /// FindByKey :: KeySearch -> (T -> K) -> K -> \[T\] -> Option(T), returning the element whose key
    /// (by the keying function) equals the query, as chosen by the [`KeySearch`] mode. A key is an
    /// unsigned integer or a byte string (`Seq(U8)`, ordered lexicographically for `Sorted`).
    FindByKey(KeySearch, Box<Expr>, Box<Expr>, Box<Expr>),

    /// EnumFromTo :: (Num, Num) -> \[Num\]
    EnumFromTo(Box<Expr>, Box<Expr>),
    /// LeftFold :: ((Acc, T) -> Acc) -> Acc -> \[T\] -> Acc
    LeftFold(Box<Expr>, Box<Expr>, TypeHint, Box<Expr>),

    /// `Dup :: U32 -> T -> [T]`
    Dup(Box<Expr>, Box<Expr>),

    LiftOption(Option<Box<Expr>>),
    /// `[T] -> [T] -> [T]` (append operation)
    Append(Box<Expr>, Box<Expr>),
}

impl Expr {
    pub const UNIT: Self = Expr::Tuple(Vec::new());
    pub const NIL: Self = Expr::Seq(Vec::new());

    pub fn record_proj(head: impl Into<Box<Expr>>, label: impl IntoLabel) -> Expr {
        let head: Box<Expr> = head.into();
        let label: Label = label.into();

        Expr::RecordProj(head, label)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProjKind {
    Record,
    Tuple,
}

// SECTION - `Any` in registration's own type inference
//
// `ValueType::Any` is the placeholder type of a recursive-batch member that registration's first
// pass has not reached yet (see `FormatModule::infer_batch_types`), and so of anything computed
// from a call to it. It stands for a type not known yet, not for a type error: `ValueType::unify`
// accepts it as-is, `solve_batch_types` then checks the whole batch, and `Pattern::build_scope`
// matches it. These helpers give the other checks the same reading, so that each passes an
// `Any` operand, and a part taken out of an `Any` (a field, an element) is itself `Any`.
//
// They pass `Empty` too, and a part of an `Empty` is `Empty`: a value of type `Empty` is never
// produced (it only comes from a format or branch that always fails), so a check on it holds
// vacuously. `ValueType::unify` gives `Empty` for `Any` against `Empty` (in either order), so an
// `Any` that meets a `Fail` branch arrives here as `Empty`.

/// Whether `t` is unsigned or Auto, or not known yet (`Any`), or has no values (`Empty`).
pub(crate) fn unsigned_or_any(t: &ValueType) -> bool {
    t.is_unsigned_or_auto() || matches!(t, ValueType::Any | ValueType::Empty)
}

/// Whether `t` is numeric, or not known yet (`Any`), or has no values (`Empty`).
pub(crate) fn numeric_or_any(t: &ValueType) -> bool {
    t.is_numeric() || matches!(t, ValueType::Any | ValueType::Empty)
}

/// Whether `t` is `Bool`, or not known yet (`Any`), or has no values (`Empty`).
pub(crate) fn bool_or_any(t: &ValueType) -> bool {
    matches!(
        t,
        ValueType::Base(BaseType::Bool) | ValueType::Any | ValueType::Empty
    )
}

/// Whether `t` can be an [`Expr::FindByKey`] key: an unsigned integer or a byte string, where `Any`
/// (a not-yet-known type) and `Empty` (never produced) pass, here and as the byte type.
pub(crate) fn is_key_type_or_any(t: &ValueType) -> bool {
    match t {
        ValueType::Seq(elem) => matches!(
            elem.as_ref(),
            ValueType::Base(BaseType::U8) | ValueType::Any | ValueType::Empty
        ),
        ValueType::Base(b) => b.is_numeric(),
        ValueType::Any | ValueType::Empty => true,
        _ => false,
    }
}

/// Whether `t` is a tuple of `n` bytes, where `Any` (a not-yet-known type) and `Empty` (never
/// produced) pass, here and as the type of each byte.
pub(crate) fn byte_tuple_or_any(t: &ValueType, n: usize) -> bool {
    let byte_or_any = |t: &ValueType| {
        matches!(
            t,
            ValueType::Base(BaseType::U8) | ValueType::Any | ValueType::Empty
        )
    };
    match t {
        ValueType::Tuple(ts) => ts.len() == n && ts.iter().all(byte_or_any),
        ValueType::Any | ValueType::Empty => true,
        _ => false,
    }
}

/// The element type of a sequence type `t`: `Any` or `Empty` if `t` is itself, or `None` if `t`
/// is not a sequence.
pub(crate) fn seq_elem_or_any(t: ValueType) -> Option<ValueType> {
    match t {
        ValueType::Seq(elem) => Some(*elem),
        ValueType::Any => Some(ValueType::Any),
        ValueType::Empty => Some(ValueType::Empty),
        _ => None,
    }
}
// !SECTION

// SECTION - `Expr` type inference
impl Expr {
    // FIXME: is this still an inherent method, or should we have a UD -> TC phase and use get_type_info instead?
    pub(crate) fn infer_type(&self, scope: &TypeScope<'_, ValueType>) -> AResult<ValueType> {
        match self {
            // `_` never binds in generated Rust, so reading it back must be rejected even when it is in scope
            Expr::Var(name) if name == "_" => {
                Err(anyhow!("`_` cannot be used as a variable reference"))
            }
            Expr::Var(name) => match scope.get_type_by_name(name) {
                ValueKind::Value(t) => Ok(scope.unfold(t.clone())),
                ValueKind::View => Err(anyhow!(
                    "expected ValueKind::Value, found ValueKind::View for var {name}"
                )),
                ValueKind::Format(_t) => Err(anyhow!(
                    "expected ValueKind::Value, found ValueKind::Format for var {name}"
                )),
            },
            Expr::Bool(_b) => Ok(ValueType::Base(BaseType::Bool)),
            Expr::U8(_n) => Ok(ValueType::U8),
            Expr::U16(_n) => Ok(ValueType::U16),
            Expr::U32(_n) => Ok(ValueType::U32),
            Expr::U64(_n) => Ok(ValueType::U64),
            Expr::Numeric(n_tree) => {
                if n_tree.iter_vars().any(|v| v == "_") {
                    return Err(anyhow!("`_` cannot be used as a variable reference"));
                }
                n_tree.infer_type(scope)
            }
            Expr::Tuple(exprs) => {
                let mut ts = Vec::new();
                for expr in exprs {
                    ts.push(expr.infer_type(scope)?);
                }
                Ok(ValueType::Tuple(ts))
            }
            Expr::TupleProj(head, index) => match head.infer_type(scope)? {
                ValueType::Tuple(vs) => Ok(scope.unfold(vs[*index].clone())),
                t @ (ValueType::Any | ValueType::Empty) => Ok(t),
                other => Err(anyhow!("tuple projection on non-tuple type {other:?}")),
            },
            Expr::Record(fields) => {
                let mut fs = Vec::new();
                for (label, expr) in fields {
                    fs.push((label.clone(), expr.infer_type(scope)?));
                }
                Ok(ValueType::Record(fs))
            }
            Expr::RecordProj(head, label) => match head.infer_type(scope)? {
                t @ (ValueType::Any | ValueType::Empty) => Ok(t),
                t => Ok(scope.unfold(t.record_proj(label))),
            },
            Expr::Variant(label, expr) => Ok(ValueType::Union(BTreeMap::from([(
                label.clone(),
                expr.infer_type(scope)?,
            )]))),
            Expr::Seq(exprs) => {
                let mut t = ValueType::Any;
                for e in exprs {
                    t = scope.unify(&t, &e.infer_type(scope)?)?;
                }
                Ok(ValueType::Seq(Box::new(t)))
            }
            Expr::Match(head, branches) => {
                if branches.is_empty() {
                    return Err(anyhow!("cannot infer type of empty match expression"));
                }
                let head_type = Rc::new(head.infer_type(scope)?);
                let mut t = ValueType::Any;
                for (pattern, branch) in branches {
                    t = scope.unify(
                        &t,
                        &pattern.infer_expr_branch_type(scope, head_type.clone(), branch)?,
                    )?;
                }
                Ok(t)
            }
            Expr::Destructure(head, pattern, body) => {
                let head_type = Rc::new(head.infer_type(scope)?);
                let t = pattern.infer_expr_branch_type(scope, head_type.clone(), body)?;
                if !pattern.is_irrefutable_for(scope, &head_type) {
                    return Err(anyhow!(
                        "Destructure pattern {pattern:?} is refutable for head type {head_type:?}"
                    ));
                }
                Ok(t)
            }
            Expr::Lambda(..) => Err(anyhow!("infer_type encountered unexpected lambda")),

            Expr::IntRel(_rel, x, y) => {
                let (t0, t1) = (x.infer_type(scope)?, y.infer_type(scope)?);
                if scope
                    .unify(&t0, &t1)
                    .as_ref()
                    .is_ok_and(|t| numeric_or_any(&t))
                {
                    Ok(ValueType::Base(BaseType::Bool))
                } else {
                    Err(anyhow!(
                        "mismatched operand types for {_rel:?}: {t0:?}, {t1:?}"
                    ))
                }
            }
            Expr::Arith(_arith @ (Arith::BoolAnd | Arith::BoolOr), x, y) => {
                match (x.infer_type(scope)?, y.infer_type(scope)?) {
                    (x, y) if bool_or_any(&x) && bool_or_any(&y) => {
                        Ok(ValueType::Base(BaseType::Bool))
                    }
                    (x, y) => Err(anyhow!(
                        "mismatched operand types for {_arith:?}: {x:?}, {y:?}"
                    )),
                }
            }

            Expr::Arith(_arith, x, y) => {
                let (t1, t2) = (x.infer_type(scope)?, y.infer_type(scope)?);
                scope
                    .unify(&t1, &t2)
                    .map_err(|e| anyhow!("{e}"))
                    .and_then(|t0| {
                        // NOTE - signed arithmetic is only supported within `Expr::Numeric`
                        if unsigned_or_any(&t0) {
                            Ok(t0)
                        } else {
                            Err(anyhow!(
                                "mismatched operand types for {_arith:?}: {t1:?}, {t2:?}"
                            ))
                        }
                    })
            }
            Expr::Unary(_op @ UnaryOp::BoolNot, x) => match x.infer_type(scope)? {
                x if bool_or_any(&x) => Ok(ValueType::Base(BaseType::Bool)),
                x => Err(anyhow!("unexpected operand type for {_op:?}: {x:?}")),
            },
            Expr::Unary(_op @ (UnaryOp::IntSucc | UnaryOp::IntPred), x) => {
                let t = x.infer_type(scope)?;
                if unsigned_or_any(&t) {
                    Ok(t)
                } else {
                    Err(anyhow!("unexpected operand type for {_op:?}: {t:?}"))
                }
            }
            Expr::AsU8(x) => match x.infer_type(scope)? {
                t if numeric_or_any(&t) => Ok(ValueType::U8),
                x => Err(anyhow!("unsound type cast AsU8(_ : {x:?})")),
            },
            Expr::AsU16(x) => match x.infer_type(scope)? {
                t if numeric_or_any(&t) => Ok(ValueType::U16),
                x => Err(anyhow!("unsound type cast AsU16(_ : {x:?})")),
            },
            Expr::AsU32(x) => match x.infer_type(scope)? {
                t if numeric_or_any(&t) => Ok(ValueType::U32),
                x => Err(anyhow!("unsound type cast AsU32(_ : {x:?})")),
            },
            Expr::AsU64(x) => match x.infer_type(scope)? {
                t if numeric_or_any(&t) => Ok(ValueType::U64),
                x => Err(anyhow!("cannot convert {x:?} to U64")),
            },
            // NOTE - unlike AsU8..AsU64, signed operands are rejected; use `AsChar(AsU32(x))` instead
            Expr::AsChar(x) => match x.infer_type(scope)? {
                t if unsigned_or_any(&t) => Ok(ValueType::Base(BaseType::Char)),
                x => Err(anyhow!("unsound type cast AsChar(_ : {x:?})")),
            },
            Expr::U16Be(bytes) => match bytes.infer_type(scope)? {
                t if byte_tuple_or_any(&t, 2) => Ok(ValueType::U16),
                t => Err(anyhow!("unsound byte-level type cast U16Be(_ : {t:?})")),
            },
            Expr::U16Le(bytes) => match bytes.infer_type(scope)? {
                t if byte_tuple_or_any(&t, 2) => Ok(ValueType::U16),
                t => Err(anyhow!("unsound byte-level type cast U16Le(_ : {t:?})")),
            },
            Expr::U32Be(bytes) => match bytes.infer_type(scope)? {
                t if byte_tuple_or_any(&t, 4) => Ok(ValueType::U32),
                t => Err(anyhow!("unsound byte-level type cast U32Be(_ : {t:?})")),
            },
            Expr::U32Le(bytes) => match bytes.infer_type(scope)? {
                t if byte_tuple_or_any(&t, 4) => Ok(ValueType::U32),
                t => Err(anyhow!("unsound byte-level type cast U32Le(_ : {t:?})")),
            },
            Expr::U64Be(bytes) => match bytes.infer_type(scope)? {
                t if byte_tuple_or_any(&t, 8) => Ok(ValueType::U64),
                t => Err(anyhow!("unsound byte-level type cast U64Be(_ : {t:?})")),
            },
            Expr::U64Le(bytes) => match bytes.infer_type(scope)? {
                t if byte_tuple_or_any(&t, 8) => Ok(ValueType::U64),
                t => Err(anyhow!("unsound byte-level type cast U64Le(_ : {t:?})")),
            },
            // NOTE - typed like `Format::Pos`: the interpreter yields an Auto Numeric, which takes the type of
            // whatever native operand it meets
            Expr::SeqLength(seq) => match seq.infer_type(scope)? {
                ValueType::Seq(_) | ValueType::Any | ValueType::Empty => Ok(ValueType::NumericHole),
                other => Err(anyhow!("seq-length called on non-sequence type: {other:?}")),
            },
            Expr::SeqIx(seq, index) => match seq_elem_or_any(seq.infer_type(scope)?) {
                Some(t) => {
                    let index_type = index.infer_type(scope)?;
                    if !unsigned_or_any(&index_type) {
                        return Err(anyhow!(
                            "SeqIx `index` param: expected unsigned or auto, found {index_type:?}"
                        ));
                    }
                    Ok(scope.unfold(t))
                }
                None => Err(anyhow!(
                    "SeqIx: expected Seq, found {:?}",
                    seq.infer_type(scope)?
                )),
            },
            Expr::SubSeq(seq, start, length) | Expr::SubSeqInflate(seq, start, length) => {
                let op = if matches!(self, Expr::SubSeq(..)) {
                    "SubSeq"
                } else {
                    "SubSeqInflate"
                };
                match seq.infer_type(scope)? {
                    t @ (ValueType::Seq(_) | ValueType::Any | ValueType::Empty) => {
                        // a sub-sequence of a sequence not known yet is a sequence
                        let t = seq_elem_or_any(t).map(Box::new).unwrap();
                        for (what, expr) in [("start", start), ("length", length)] {
                            let t = expr.infer_type(scope)?;
                            if !unsigned_or_any(&t) {
                                return Err(anyhow!(
                                    "{op} `{what}` param: expected unsigned or auto, found {t:?}"
                                ));
                            }
                        }
                        Ok(ValueType::Seq(t))
                    }
                    other => Err(anyhow!("{op}: expected Seq, found {other:?}")),
                }
            }
            Expr::FlatMap(expr, seq) => match expr.as_ref() {
                Expr::Lambda(name, expr) => match seq_elem_or_any(seq.infer_type(scope)?) {
                    Some(t) => {
                        let mut child_scope = TypeScope::child(scope);
                        child_scope.push(name.clone(), t);
                        match seq_elem_or_any(expr.infer_type(&child_scope)?) {
                            Some(t2) => Ok(ValueType::Seq(Box::new(t2))),
                            None => Err(anyhow!("FlatMap: lambda does not return a Seq")),
                        }
                    }
                    None => Err(anyhow!(
                        "FlatMap: expected Seq, found {:?}",
                        seq.infer_type(scope)?
                    )),
                },
                other => Err(anyhow!("FlatMap: expected Lambda, found {other:?}")),
            },
            Expr::FlatMapAccum(expr, accum, accum_type, seq) => match expr.as_ref() {
                Expr::Lambda(name, expr) => match seq_elem_or_any(seq.infer_type(scope)?) {
                    Some(t) => {
                        let accum_type =
                            scope.unify(&accum.infer_type(scope)?, accum_type.as_ref())?;
                        let mut child_scope = TypeScope::child(scope);
                        child_scope
                            .push(name.clone(), ValueType::Tuple(vec![accum_type.clone(), t]));
                        let body_type = match expr.infer_type(&child_scope)? {
                            // not inferred yet, or never returns: a pair of the same
                            t @ (ValueType::Any | ValueType::Empty) => {
                                ValueType::Tuple(vec![t.clone(), t])
                            }
                            t => t,
                        };
                        match body_type.try_into_tuple_type()?.as_mut_slice() {
                            [accum_result, t2] => match seq_elem_or_any(t2.clone()) {
                                Some(t2) => {
                                    scope.unify(accum_result, &accum_type)?;
                                    Ok(ValueType::Seq(Box::new(t2)))
                                }
                                None => Err(anyhow!("FlatMapAccum: expected a Seq, found {t2:?}")),
                            },
                            _ => Err(anyhow!("FlatMapAccum: expected two values")),
                        }
                    }
                    None => Err(anyhow!(
                        "FlatMapAccum: expected Seq, found {:?}",
                        seq.infer_type(scope)?
                    )),
                },
                other => Err(anyhow!("FlatMapAccum: expected Lambda, found {other:?}")),
            },
            Expr::LeftFold(expr, accum, accum_type, seq) => match expr.as_ref() {
                Expr::Lambda(name, expr) => match seq_elem_or_any(seq.infer_type(scope)?) {
                    Some(t) => {
                        let accum_type =
                            scope.unify(&accum.infer_type(scope)?, accum_type.as_ref())?;
                        let mut child_scope = TypeScope::child(scope);
                        child_scope
                            .push(name.clone(), ValueType::Tuple(vec![accum_type.clone(), t]));
                        Ok(scope.unify(&expr.infer_type(&child_scope)?, &accum_type)?)
                    }
                    None => Err(anyhow!(
                        "LeftFold: expected Seq, found {:?}",
                        seq.infer_type(scope)?
                    )),
                },
                other => Err(anyhow!("LeftFold: expected Lambda, found {other:?}")),
            },
            Expr::FindByKey(_is_sorted, get_key, query_key, seq) => match get_key.as_ref() {
                Expr::Lambda(name, expr) => match seq_elem_or_any(seq.infer_type(scope)?) {
                    Some(t) => {
                        let key_type = query_key.infer_type(scope)?;
                        let mut child_scope = TypeScope::child(scope);
                        child_scope.push(name.clone(), t.clone());
                        let key_type = scope.unify(&expr.infer_type(&child_scope)?, &key_type)?;
                        if is_key_type_or_any(&key_type) {
                            Ok(ValueType::Option(Box::new(t)))
                        } else {
                            Err(anyhow!(
                                "FindByKey: expected an unsigned or byte-string key type, found {key_type:?}"
                            ))
                        }
                    }
                    None => Err(anyhow!(
                        "FindByKey: expected Seq, found {:?}",
                        seq.infer_type(scope)?
                    )),
                },
                other => Err(anyhow!("FindByKey: Expected Lambda, found {other:?}")),
            },
            Expr::FlatMapList(expr, ret_type, seq) => match expr.as_ref() {
                Expr::Lambda(name, expr) => match seq_elem_or_any(seq.infer_type(scope)?) {
                    Some(t) => {
                        let mut child_scope = TypeScope::child(scope);
                        child_scope.push(
                            name.clone(),
                            ValueType::Tuple(vec![
                                ValueType::Seq(Box::new(ret_type.as_ref().clone())),
                                t,
                            ]),
                        );
                        match seq_elem_or_any(expr.infer_type(&child_scope)?) {
                            Some(t2) => Ok(ValueType::Seq(Box::new(t2))),
                            None => Err(anyhow!("FlatMapList: lambda does not return a Seq")),
                        }
                    }
                    None => Err(anyhow!(
                        "FlatMapList: expected Seq, found {:?}",
                        seq.infer_type(scope)?
                    )),
                },
                other => Err(anyhow!("FlatMapList: expected Lambda, found {other:?}")),
            },
            Expr::EnumFromTo(start, end) => {
                let start_type = start.infer_type(scope)?;
                let end_type = end.infer_type(scope)?;

                let Ok(t) = scope.unify(&start_type, &end_type) else {
                    return Err(anyhow!(
                        "EnumFromTo: start and end do not agree: {start_type:?} ∩ {end_type:?} = ∅"
                    ));
                };

                // NOTE - checked after unification so that a signed bound cannot hide behind an Auto one
                if !unsigned_or_any(&t) {
                    return Err(anyhow!(
                        "EnumFromTo: bounds must be unsigned or auto, found {t:?}"
                    ));
                }

                Ok(ValueType::Seq(Box::new(t)))
            }
            Expr::Dup(count, expr) => {
                let count_type = count.infer_type(scope)?;
                if !unsigned_or_any(&count_type) {
                    return Err(anyhow!(
                        "Dup: count should be unsigned or auto, found {count_type:?}"
                    ));
                }
                let t = expr.infer_type(scope)?;
                Ok(ValueType::Seq(Box::new(t)))
            }
            Expr::LiftOption(expr) => match expr {
                Some(expr) => Ok(ValueType::Option(Box::new(expr.infer_type(scope)?))),
                None => Ok(ValueType::Option(Box::new(ValueType::Any))),
            },
            Expr::Append(lhs, rhs) => {
                // a sequence not known yet (`Any`) is a sequence of `Any`
                let as_seq = |t: ValueType| match t {
                    t @ (ValueType::Any | ValueType::Empty) => ValueType::Seq(Box::new(t)),
                    t => t,
                };
                let lhs_type = as_seq(lhs.infer_type(scope)?);
                let rhs_type = as_seq(rhs.infer_type(scope)?);
                match (&lhs_type, &rhs_type) {
                    (ValueType::Seq(t1), ValueType::Seq(t2)) => {
                        let elem_t = scope.unify(t1, t2)?;
                        Ok(ValueType::Seq(Box::new(elem_t)))
                    }
                    (ValueType::Seq(..), other) => {
                        Err(anyhow!("Append: rhs is not Seq: {other:?}"))
                    }
                    (other, ValueType::Seq(..)) => {
                        Err(anyhow!("Append: lhs is not Seq: {other:?}"))
                    }
                    (lhs_type, rhs_type) => Err(anyhow!(
                        "Append: lhs and rhs must be Seq: {lhs_type:?}, {rhs_type:?} !~ Seq(_)"
                    )),
                }
            }
        }
    }
}
// !SECTION

// SECTION - `Expr`-tree variable detection
impl Expr {
    /// Returns a set of all variable identifiers that occur in `self`, whether free or bound,
    /// and whether they occur as a reference (`Expr::Var`) or a binding (e.g., in a lambda head).
    ///
    /// Each variable identifier is only reported once, whether it occurs once
    /// or multiple times in the expression tree.
    pub fn all_vars(&self) -> HashSet<Label> {
        let mut vars = HashSet::new();
        self.collect_vars(&mut vars);
        vars
    }

    /// Appends all variable identifiers that occur in `self` to the given `vars` set, whether free or bound,,
    /// and whether they occur as a reference (`Expr::Var`) or a binding (e.g., in a lambda head).
    fn collect_vars(&self, vars: &mut HashSet<Label>) {
        match self {
            // base case - this is the main node that appends to `vars`, everything else either recurses or does nothing
            Expr::Var(ident) => {
                vars.insert(ident.clone());
            }
            // special cases - lambdas, matching, and destructuring can all bind variables, so we add them to `vars`, but otherwise recurse into the body
            Expr::Lambda(head_var, expr) => {
                vars.insert(head_var.clone());
                expr.collect_vars(vars);
            }
            Expr::Match(expr, branches) => {
                expr.collect_vars(vars);
                branches.iter().for_each(|(pat, body)| {
                    pat.collect_vars(vars);
                    body.collect_vars(vars);
                });
            }
            Expr::Destructure(lhs, pat, rhs) => {
                lhs.collect_vars(vars);
                pat.collect_vars(vars);
                rhs.collect_vars(vars);
            }
            // leaf nodes that cannot contain any variables
            Expr::Bool(_)
            | Expr::U8(_)
            | Expr::U16(_)
            | Expr::U32(_)
            | Expr::U64(_)
            | Expr::LiftOption(None) => {}
            // pure recursion over sub-expressions
            Expr::Seq(exprs) | Expr::Tuple(exprs) => {
                exprs.iter().for_each(|v| v.collect_vars(vars))
            }
            Expr::Record(fields) => fields.iter().for_each(|(_, v)| v.collect_vars(vars)),
            // single sub-expression, simple recursion
            Expr::AsU8(expr)
            | Expr::AsU16(expr)
            | Expr::AsU32(expr)
            | Expr::AsU64(expr)
            | Expr::AsChar(expr)
            | Expr::U16Be(expr)
            | Expr::U16Le(expr)
            | Expr::U32Be(expr)
            | Expr::U32Le(expr)
            | Expr::U64Be(expr)
            | Expr::U64Le(expr)
            | Expr::SeqLength(expr)
            | Expr::Unary(_, expr)
            | Expr::Variant(_, expr)
            | Expr::RecordProj(expr, _)
            | Expr::TupleProj(expr, _)
            | Expr::LiftOption(Some(expr)) => expr.collect_vars(vars),
            Expr::Numeric(expr) => NumExpr::collect_vars(&expr, vars),

            // left-and-right simple recursion
            Expr::FlatMap(lhs, rhs)
            | Expr::IntRel(_, lhs, rhs)
            | Expr::Arith(_, lhs, rhs)
            | Expr::Dup(lhs, rhs)
            | Expr::EnumFromTo(lhs, rhs)
            | Expr::Append(lhs, rhs) => {
                lhs.collect_vars(vars);
                rhs.collect_vars(vars);
            }
            Expr::SubSeqInflate(seq, start, length) | Expr::SubSeq(seq, start, length) => {
                seq.collect_vars(vars);
                start.collect_vars(vars);
                length.collect_vars(vars);
            }
            Expr::SeqIx(seq, index) => {
                seq.collect_vars(vars);
                index.collect_vars(vars);
            }
            Expr::LeftFold(lambda, init, _, seq) | Expr::FlatMapAccum(lambda, init, _, seq) => {
                lambda.collect_vars(vars);
                init.collect_vars(vars);
                seq.collect_vars(vars);
            }
            Expr::FlatMapList(lambda, _, seq) => {
                lambda.collect_vars(vars);
                seq.collect_vars(vars);
            }
            Expr::FindByKey(_, f_key, query, seq) => {
                f_key.collect_vars(vars);
                query.collect_vars(vars);
                seq.collect_vars(vars);
            }
        }
    }

    /// Returns `true` if the evaluation of `self` contains any references to an external variable with a given identifier
    /// of `name`. This occurs when the expression contains `Expr::Var(name)` that it does not itself provide a local binding for
    /// (e.g. via a capture in a pattern-match or lambda head).
    pub fn contains_free_var(&self, name: &str) -> bool {
        match self {
            Expr::Var(vname) => vname == name,
            Expr::Lambda(head_var, body) => {
                if head_var == name {
                    false
                } else {
                    body.contains_free_var(name)
                }
            }
            Expr::Arith(_, x, y) | Expr::IntRel(_, x, y) | Expr::Append(x, y) => {
                x.contains_free_var(name) || y.contains_free_var(name)
            }
            Expr::Unary(_, x) => x.contains_free_var(name),
            Expr::Dup(x, y) => x.contains_free_var(name) || y.contains_free_var(name),
            Expr::Bool(_) | Expr::U8(_) | Expr::U16(_) | Expr::U32(_) | Expr::U64(_) => false,
            Expr::Numeric(num_tree) => num_tree.iter_vars().any(|v| v == name),
            Expr::Tuple(ts) => ts.iter().any(|x| x.contains_free_var(name)),
            Expr::TupleProj(tup, _) => tup.contains_free_var(name),
            // NOTE - field labels are not bindings, so they do not hide `name` from later fields
            Expr::Record(fs) => fs.iter().any(|(_, fld)| fld.contains_free_var(name)),
            Expr::RecordProj(rec, _) => rec.contains_free_var(name),
            Expr::Variant(_, inner) => inner.contains_free_var(name),
            Expr::Seq(elts) => elts.iter().any(|x| x.contains_free_var(name)),
            Expr::Match(head, arms) => {
                head.contains_free_var(name)
                    || arms
                        .iter()
                        .any(|(pat, x)| !pat.binds_var(name) && x.contains_free_var(name))
            }
            Expr::Destructure(head, pattern, body) => {
                head.contains_free_var(name)
                    || (!pattern.binds_var(name) && body.contains_free_var(name))
            }
            Expr::AsU8(x)
            | Expr::AsU16(x)
            | Expr::AsU32(x)
            | Expr::AsU64(x)
            | Expr::AsChar(x)
            | Expr::U16Be(x)
            | Expr::U16Le(x)
            | Expr::U32Be(x)
            | Expr::U32Le(x)
            | Expr::U64Be(x)
            | Expr::U64Le(x)
            | Expr::SeqLength(x) => x.contains_free_var(name),
            Expr::EnumFromTo(s, e) => s.contains_free_var(name) || e.contains_free_var(name),
            Expr::SubSeq(x, s, l) | Expr::SubSeqInflate(x, s, l) => {
                x.contains_free_var(name) || s.contains_free_var(name) || l.contains_free_var(name)
            }
            Expr::SeqIx(x, i) => x.contains_free_var(name) || i.contains_free_var(name),
            Expr::FlatMap(f, x) | Expr::FlatMapList(f, _, x) => {
                f.contains_free_var(name) || x.contains_free_var(name)
            }
            Expr::FlatMapAccum(f, z, _, x) | Expr::LeftFold(f, z, _, x) => {
                f.contains_free_var(name) || z.contains_free_var(name) || x.contains_free_var(name)
            }
            Expr::FindByKey(_, k, v, s) => {
                k.contains_free_var(name) || v.contains_free_var(name) || s.contains_free_var(name)
            }
            Expr::LiftOption(opt_x) => opt_x.as_ref().is_some_and(|x| x.contains_free_var(name)),
        }
    }
}

// SECTION - bounds on natural `Expr`
impl Expr {
    /// Conservative bounds for unsigned numeric expressions
    pub(crate) fn bounds(&self) -> Bounds {
        match self {
            Expr::U8(n) => Bounds::exact(usize::from(*n)),
            Expr::U16(n) => Bounds::exact(usize::from(*n)),
            Expr::U32(n) => Bounds::exact(*n as usize),
            Expr::U64(n) => Bounds::exact(*n as usize),

            Expr::AsU8(x) => x
                .bounds()
                .clamp(0, u8::MAX as usize)
                .unwrap_or(Bounds::any()),
            Expr::AsU16(x) => x
                .bounds()
                .clamp(0, u16::MAX as usize)
                .unwrap_or(Bounds::any()),
            Expr::AsU32(x) => x
                .bounds()
                .clamp(0, u32::MAX as usize)
                .unwrap_or(Bounds::any()),
            Expr::AsU64(x) => x
                .bounds()
                .clamp(0, u64::MAX as usize)
                .unwrap_or(Bounds::any()),

            Expr::Arith(arith, a, b) => {
                let a_bounds = a.bounds();
                let b_bounds = b.bounds();
                Bounds::arith(*arith, a_bounds, b_bounds)
            }

            Expr::Unary(op, a) => match op {
                UnaryOp::BoolNot => Bounds::any(),
                UnaryOp::IntPred => a.bounds() - Bounds::exact(1),
                UnaryOp::IntSucc => a.bounds() + Bounds::exact(1),
            },

            Expr::Numeric(n) => {
                let tmp = n.eval_strict(VOID);
                if let Ok(sv) = tmp
                    && sv.is_valid()
                    && let Some(n) = sv.value.as_usize()
                {
                    Bounds::exact(n)
                } else {
                    // NOTE - this case doesn't distinguish between variable-dependent num-exprs, temporary overflow/underflow, negative results, and positive results larger than usize::MAX
                    Bounds::any()
                }
            }

            // TODO - consider the remaining cases in this catch-all and determine, of those remaining, which have statically solvable bounds
            _ => Bounds::any(),
        }
    }
}
// !SECTION

#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
pub enum ViewExpr {
    Var(Label),
    /// Offset(BaseView, OffsetExpr): advances the start of BaseView by a number of byte-positions equal to the numeric value of OffsetExpr (which can be any numeric type)
    Offset(Box<ViewExpr>, Box<Expr>),
}

impl ViewExpr {
    pub fn get_base(&self) -> &Label {
        match self {
            ViewExpr::Var(name) => name,
            ViewExpr::Offset(base, _) => base.get_base(),
        }
    }

    pub fn var(name: impl IntoLabel) -> Self {
        ViewExpr::Var(name.into())
    }

    pub fn offset(self, offset: Expr) -> Self {
        ViewExpr::Offset(Box::new(self), Box::new(offset))
    }

    pub fn check_type(&self, scope: &TypeScope<'_, ValueType>) -> AResult<()> {
        match self {
            ViewExpr::Var(ident) => match scope.get_type_by_name(ident) {
                ValueKind::View => Ok(()),
                ValueKind::Value(_t) => Err(anyhow!("expected View, found Value({_t:?}")),
                ValueKind::Format(_t) => Err(anyhow!("expected View, found FOrmat({_t:?}")),
            },
            ViewExpr::Offset(view_expr, expr) => {
                let t = expr.infer_type(scope)?;
                if t.is_unsigned_or_auto() {
                    view_expr.check_type(scope)
                } else {
                    Err(anyhow!(
                        "offset-expr in ViewExpr must be unsigned or auto, found {t:?}"
                    ))
                }
            }
        }
    }

    pub fn check_type_ext(&self, scope: &TypeScope<'_, alt::ValueTypeExt>) -> AResult<()> {
        match self {
            ViewExpr::Var(ident) => match scope.get_type_by_name(ident) {
                ValueKind::View => Ok(()),
                ValueKind::Value(_t) => Err(anyhow!("expected View, found Value({_t:?}")),
                ValueKind::Format(_t) => Err(anyhow!("expected View, found FOrmat({_t:?}")),
            },
            ViewExpr::Offset(view_expr, expr) => {
                let t = expr.infer_type_ext(scope)?;
                if t.is_unsigned_or_auto() {
                    view_expr.check_type_ext(scope)
                } else {
                    Err(anyhow!(
                        "offset-expr in ViewExpr must be unsigned or auto, found {t:?}"
                    ))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::helper::*;
    use crate::numeric::core::{
        BasicBinOp, BasicUnaryOp, BinOp as NumBinOp, CastOp, MachineRep, UnaryOp as NumUnaryOp,
    };

    #[test]
    fn expr_all_vars_finds_unused_binders() {
        fn must_have<const N: usize>(expr: &Expr, idents: [&'static str; N]) {
            for ident in idents {
                assert!(expr.all_vars().contains(&Label::Borrowed(ident)))
            }
        }
        let l = lambda("x", Expr::Bool(true));
        let m = expr_match(
            var("s"),
            [(Pattern::Binding(Label::Borrowed("p")), Expr::Bool(true))],
        );
        let d = expr_destruct(
            var("s"),
            Pattern::Binding(Label::Borrowed("p")),
            Expr::Bool(true),
        );
        must_have(&l, ["x"]);
        must_have(&m, ["s", "p"]);
        must_have(&d, ["s", "p"]);
    }

    fn bind(name: &'static str) -> Pattern {
        Pattern::Binding(Label::Borrowed(name))
    }

    fn bvar(name: &'static str) -> Box<Expr> {
        Box::new(var(name))
    }

    fn names(idents: &[&'static str]) -> HashSet<Label> {
        idents.iter().map(|ident| Label::Borrowed(*ident)).collect()
    }

    /// Expressions paired with the exact set of names they mention.
    ///
    /// Within each expression, every child position and binder has a name of its own, so that skipping
    /// any one of them changes the result.
    fn all_vars_cases() -> Vec<(Expr, Vec<&'static str>)> {
        let hint = || ValueType::Any.into();
        let num_var = |name| Box::new(NumExpr::NumVar(Label::Borrowed(name)));

        vec![
            // leaves
            (Expr::Bool(true), vec![]),
            (Expr::U8(0), vec![]),
            (Expr::LiftOption(None), vec![]),
            (var("x"), vec!["x"]),
            // one child
            (Expr::AsU8(bvar("x")), vec!["x"]),
            (Expr::AsChar(bvar("x")), vec!["x"]),
            (Expr::U16Be(bvar("x")), vec!["x"]),
            (Expr::SeqLength(bvar("x")), vec!["x"]),
            (Expr::Unary(UnaryOp::BoolNot, bvar("x")), vec!["x"]),
            (Expr::TupleProj(bvar("x"), 0), vec!["x"]),
            (Expr::LiftOption(Some(bvar("x"))), vec!["x"]),
            // field and variant names are not variables
            (Expr::RecordProj(bvar("x"), "field".into()), vec!["x"]),
            (Expr::Variant("Ctor".into(), bvar("x")), vec!["x"]),
            // two children
            (
                Expr::IntRel(IntRel::Eq, bvar("l"), bvar("r")),
                vec!["l", "r"],
            ),
            (
                Expr::Arith(Arith::Add, bvar("l"), bvar("r")),
                vec!["l", "r"],
            ),
            (Expr::Dup(bvar("l"), bvar("r")), vec!["l", "r"]),
            (Expr::EnumFromTo(bvar("l"), bvar("r")), vec!["l", "r"]),
            (Expr::Append(bvar("l"), bvar("r")), vec!["l", "r"]),
            (Expr::SeqIx(bvar("s"), bvar("i")), vec!["s", "i"]),
            // three children
            (
                Expr::SubSeq(bvar("s"), bvar("i"), bvar("n")),
                vec!["s", "i", "n"],
            ),
            (
                Expr::SubSeqInflate(bvar("s"), bvar("i"), bvar("n")),
                vec!["s", "i", "n"],
            ),
            // any number of children
            (
                Expr::Seq(vec![var("a"), var("b"), var("c")]),
                vec!["a", "b", "c"],
            ),
            (
                Expr::Tuple(vec![var("a"), var("b"), var("c")]),
                vec!["a", "b", "c"],
            ),
            // labels are not variables, and do not bind anything
            (
                Expr::Record(vec![("a".into(), var("x")), ("b".into(), var("y"))]),
                vec!["x", "y"],
            ),
            // embedded lambdas
            (
                Expr::FlatMap(Box::new(lambda("k", var("f"))), bvar("s")),
                vec!["k", "f", "s"],
            ),
            (
                Expr::FlatMapList(Box::new(lambda("k", var("f"))), hint(), bvar("s")),
                vec!["k", "f", "s"],
            ),
            (
                Expr::FlatMapAccum(
                    Box::new(lambda("k", var("f"))),
                    bvar("i"),
                    hint(),
                    bvar("s"),
                ),
                vec!["k", "f", "i", "s"],
            ),
            (
                Expr::LeftFold(
                    Box::new(lambda("k", var("f"))),
                    bvar("i"),
                    hint(),
                    bvar("s"),
                ),
                vec!["k", "f", "i", "s"],
            ),
            (
                Expr::FindByKey(
                    KeySearch::First,
                    Box::new(lambda("k", var("f"))),
                    bvar("q"),
                    bvar("s"),
                ),
                vec!["k", "f", "q", "s"],
            ),
            // pattern binders
            (
                expr_match(var("s"), [(bind("p"), var("a")), (bind("q"), var("b"))]),
                vec!["s", "p", "a", "q", "b"],
            ),
            (
                expr_destruct(var("s"), bind("p"), var("a")),
                vec!["s", "p", "a"],
            ),
            // numeric sub-language
            (
                Expr::Numeric(Box::new(NumExpr::BinOp(
                    NumBinOp::new(BasicBinOp::Add, None),
                    num_var("l"),
                    Box::new(NumExpr::UnaryOp(
                        NumUnaryOp::new(BasicUnaryOp::Negate, None),
                        num_var("r"),
                    )),
                ))),
                vec!["l", "r"],
            ),
            (
                Expr::Numeric(Box::new(NumExpr::Cast(
                    CastOp::arith(MachineRep::U8),
                    num_var("x"),
                ))),
                vec!["x"],
            ),
        ]
    }

    #[test]
    fn expr_all_vars_visits_every_child() {
        for (expr, expected) in all_vars_cases() {
            assert_eq!(expr.all_vars(), names(&expected), "in {expr:?}");
        }
    }

    #[test]
    fn expr_all_vars_finds_nested_pattern_binders() {
        let pat = Pattern::Tuple(vec![
            bind("a"),
            Pattern::Wildcard,
            Pattern::U8(0),
            Pattern::Option(None),
            Pattern::Option(Some(Box::new(bind("b")))),
            Pattern::Variant("Ctor".into(), Box::new(bind("c"))),
            Pattern::Seq(vec![bind("d"), Pattern::Tuple(vec![bind("e")])]),
        ]);
        let expected = names(&["s", "a", "b", "c", "d", "e"]);

        let m = expr_match(var("s"), [(pat.clone(), Expr::Bool(true))]);
        assert_eq!(m.all_vars(), expected);
        let d = expr_destruct(var("s"), pat, Expr::Bool(true));
        assert_eq!(d.all_vars(), expected);
    }

    /// `x` is free in the first element and bound in the second; unlike a free-variable analysis,
    /// `all_vars` draws no distinction between the two.
    #[test]
    fn expr_all_vars_ignores_scope() {
        let bound = lambda("x", var("x"));
        assert_eq!(bound.all_vars(), names(&["x"]));
        let both = Expr::Tuple(vec![var("x"), bound]);
        assert_eq!(both.all_vars(), names(&["x"]));
    }

    /// Any name for which `contains_free_var` holds must be reported by `all_vars`. The converse does not
    /// hold, as `all_vars` also reports bound names.
    #[test]
    fn expr_all_vars_covers_free_vars() {
        let cases = all_vars_cases();
        let universe: HashSet<&'static str> =
            cases.iter().flat_map(|(_, vars)| vars.clone()).collect();

        for (expr, _) in &cases {
            let vars = expr.all_vars();
            for name in &universe {
                assert!(
                    !expr.contains_free_var(name) || vars.contains(*name),
                    "`{name}` is missing from all_vars of {expr:?}"
                );
            }
        }
    }

    /// The labels of an `Expr::Record` are not in scope for its fields, so an earlier label does not
    /// hide a reference made by a later field.
    #[test]
    fn expr_record_labels_do_not_bind() {
        let rec = Expr::Record(vec![("a".into(), Expr::U8(1)), ("b".into(), var("a"))]);
        assert!(rec.contains_free_var("a"));
        assert!(!rec.contains_free_var("b"));
    }

    mod underscore_var {
        use super::*;
        use crate::{Format, FormatModule, FormatRef};

        /// A format that binds `_` and then reads it back with `reference`.
        fn reads_bound_underscore(reference: Expr) -> Format {
            chain(u8(), "_", compute(reference))
        }

        #[test]
        #[should_panic(expected = "`_` cannot be used as a variable reference")]
        fn rejected_when_bound_by_format() {
            let mut module = FormatModule::new();
            module.define_format("test.underscore", reads_bound_underscore(var("_")));
        }

        #[test]
        #[should_panic(expected = "`_` cannot be used as a variable reference")]
        fn rejected_when_bound_by_lambda() {
            let mut module = FormatModule::new();
            let f = Expr::FlatMap(
                Box::new(lambda("_", Expr::Seq(vec![var("_")]))),
                Box::new(Expr::Seq(vec![Expr::U8(0)])),
            );
            module.define_format("test.underscore", compute(f));
        }

        #[test]
        #[should_panic(expected = "`_` cannot be used as a variable reference")]
        fn rejected_in_numeric_expr() {
            let mut module = FormatModule::new();
            let num = Expr::Numeric(Box::new(NumExpr::NumVar(Label::Borrowed("_"))));
            module.define_format("test.underscore", reads_bound_underscore(num));
        }

        #[test]
        #[should_panic(expected = "`_` cannot be used as a variable reference")]
        fn rejected_under_phantom() {
            let mut module = FormatModule::new();
            module.define_format_phantom_rec(
                "test.underscore",
                |phantom| phantom,
                |_self_ref| reads_bound_underscore(var("_")),
            );
        }

        #[test]
        #[should_panic(expected = "`_` cannot be used as a variable reference")]
        fn rejected_in_batch_member() {
            let mut module = FormatModule::new();
            module.define_batch_with(
                ["test.underscore"],
                [Box::new(|_refs: &[FormatRef; 1]| {
                    reads_bound_underscore(var("_"))
                })],
            );
        }

        /// Binding `_` without reading it back is the established idiom for an unused binder.
        #[test]
        fn unused_underscore_binders_are_accepted() {
            let mut module = FormatModule::new();
            module.define_format("test.chain", chain(u8(), "_", compute(Expr::U8(0))));
            let f = Expr::FlatMap(
                Box::new(lambda("_", Expr::Seq(vec![Expr::U8(1)]))),
                Box::new(Expr::Seq(vec![Expr::U8(0)])),
            );
            module.define_format("test.lambda", compute(f));
        }
    }
}
