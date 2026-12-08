use super::*;

#[repr(transparent)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TypeHintExt(Container<ValueTypeExt>);

impl TypeHintExt {
    pub fn into_inner(&self) -> &Container<ValueTypeExt> {
        &self.0
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
pub enum ValueTypeExt {
    Any,
    Empty,
    ViewObj,
    Base(BaseType),
    NumericHole,
    Signed(SignedIntType),
    Tuple(Vec<ValueTypeExt>),
    Record(Vec<(Label, ValueTypeExt)>),
    Union(BTreeMap<Label, ValueTypeExt>),
    Seq(Box<ValueTypeExt>),
    Option(Box<ValueTypeExt>),
    PhantomData(Box<ValueTypeExt>),
    EngineSpecific {
        base_model: Box<ValueTypeExt>,
        alt_model: Box<ValueTypeExt>,
    },
}

impl From<ValueType> for ValueTypeExt {
    fn from(v: ValueType) -> Self {
        match v {
            ValueType::Any => ValueTypeExt::Any,
            ValueType::Empty => ValueTypeExt::Empty,
            ValueType::ViewObj => ValueTypeExt::ViewObj,
            ValueType::Base(b) => ValueTypeExt::Base(b),
            ValueType::NumericHole => ValueTypeExt::NumericHole,
            ValueType::Signed(s) => ValueTypeExt::Signed(s),
            ValueType::Tuple(v) => {
                ValueTypeExt::Tuple(v.into_iter().map(ValueTypeExt::from).collect())
            }
            ValueType::Record(v) => ValueTypeExt::Record(
                v.into_iter()
                    .map(|(l, v)| (l, ValueTypeExt::from(v)))
                    .collect(),
            ),
            ValueType::Union(v) => ValueTypeExt::Union(
                v.into_iter()
                    .map(|(l, v)| (l, ValueTypeExt::from(v)))
                    .collect(),
            ),
            ValueType::Seq(v) => ValueTypeExt::Seq(Box::new(ValueTypeExt::from(*v))),
            ValueType::Option(v) => ValueTypeExt::Option(Box::new(ValueTypeExt::from(*v))),
            ValueType::PhantomData(t) => {
                ValueTypeExt::PhantomData(Box::new(ValueTypeExt::from(*t)))
            }
            // Only converted from type annotations, never from a registered format type
            ValueType::Rec(level) => {
                panic!("ValueType::Rec({level}) is not a valid type annotation")
            }
        }
    }
}

impl ValueTypeExt {
    pub const UNIT: Self = ValueTypeExt::Tuple(Vec::new());

    pub fn is_numeric(&self) -> bool {
        match self {
            ValueTypeExt::Base(bt) => bt.is_numeric(),
            ValueTypeExt::NumericHole | ValueTypeExt::Signed(_) => true,
            ValueTypeExt::EngineSpecific {
                base_model,
                alt_model,
            } => base_model.is_numeric() && alt_model.is_numeric(),
            ValueTypeExt::Tuple(ts) if ts.len() == 1 && ts[0].is_numeric() => {
                // NOTE - 1-tuples of numeric values are arguably numeric and might be useful to know about
                info!("encountered 1-tuple of numeric value-type {:?}", ts[0]);
                false
            }
            ValueTypeExt::Union(bs) if !bs.is_empty() && bs.iter().all(|(_, t)| t.is_numeric()) => {
                // NOTE - unions over branches all of which are numeric are arguably numeric and might be useful to know about
                info!("encountered union over entirely numeric branches: {:?}", bs);
                false
            }
            ValueTypeExt::Any
            | ValueTypeExt::Empty
            | ValueTypeExt::Option(..)
            | ValueTypeExt::Record(..)
            | ValueTypeExt::Tuple(..)
            | ValueTypeExt::Union(..)
            | ValueTypeExt::ViewObj
            | ValueTypeExt::Seq(..)
            | ValueTypeExt::PhantomData(..) => false,
        }
    }

    /// Returns `true` for unsigned machine-integer types and for `NumericHole` (Auto), but not for signed types.
    ///
    /// Mirrors `ValueType::is_unsigned_or_auto`; an `EngineSpecific` type qualifies if both of its models do.
    pub fn is_unsigned_or_auto(&self) -> bool {
        match self {
            ValueTypeExt::Base(bt) => bt.is_numeric(),
            ValueTypeExt::NumericHole => true,
            ValueTypeExt::EngineSpecific {
                base_model,
                alt_model,
            } => base_model.is_unsigned_or_auto() && alt_model.is_unsigned_or_auto(),
            _ => false,
        }
    }

    /// Returns `true` if the conversion to [`ValueType`] depends on the processing model.
    pub fn depends_on_model(&self) -> bool {
        match self {
            ValueTypeExt::Any => false,
            ValueTypeExt::Empty => false,
            ValueTypeExt::ViewObj => false,
            ValueTypeExt::Base(_) => false,
            ValueTypeExt::NumericHole => false,
            ValueTypeExt::Signed(_) => false,
            ValueTypeExt::PhantomData(inner) => inner.depends_on_model(),
            ValueTypeExt::Tuple(ts) => ts.iter().any(|t| t.depends_on_model()),
            ValueTypeExt::Record(items) => items.iter().any(|(_, t)| t.depends_on_model()),
            ValueTypeExt::Union(items) => items.iter().any(|(_, t)| t.depends_on_model()),
            ValueTypeExt::Seq(t) => t.depends_on_model(),
            ValueTypeExt::Option(t) => t.depends_on_model(),
            ValueTypeExt::EngineSpecific { .. } => true,
        }
    }

    /// Returns `true` if the only engine-specificity is found at the root nod
    pub fn is_canonical(&self) -> bool {
        match self {
            ValueTypeExt::EngineSpecific {
                base_model,
                alt_model,
            } => !base_model.depends_on_model() && !alt_model.depends_on_model(),
            other => !other.depends_on_model(),
        }
    }

    pub(crate) fn as_tuple_type(&self) -> &[ValueTypeExt] {
        match self {
            ValueTypeExt::Tuple(ts) => ts.as_slice(),
            other => panic!("not a tuple type: {other:?}"),
        }
    }

    /// Redistributes embedded model-dependent nodes to a single, top-level disjunction
    pub fn canonicalize(&self) -> Self {
        if self.depends_on_model() && !self.is_canonical() {
            let base_model = Box::new(self.normalize(ModelKind::BaseModel).into_owned());
            let alt_model = Box::new(self.normalize(ModelKind::AltModel).into_owned());
            ValueTypeExt::EngineSpecific {
                base_model,
                alt_model,
            }
        } else {
            self.clone()
        }
    }

    pub fn merge(base: &Self, alt: &Self) -> Self {
        match (
            base.normalize(ModelKind::BaseModel).as_ref(),
            alt.normalize(ModelKind::AltModel).as_ref(),
        ) {
            (ValueTypeExt::Any, _) => alt.clone(),
            (_, ValueTypeExt::Any) => base.clone(),
            (ValueTypeExt::Empty, _) => alt.clone(),
            (_, ValueTypeExt::Empty) => base.clone(),
            (ValueTypeExt::Base(b0), ValueTypeExt::Base(b1)) => {
                if b0 == b1 {
                    ValueTypeExt::Base(*b0)
                } else {
                    ValueTypeExt::EngineSpecific {
                        base_model: Box::new(base.clone()),
                        alt_model: Box::new(alt.clone()),
                    }
                }
            }
            (ValueTypeExt::Tuple(ts0), ValueTypeExt::Tuple(ts1)) => {
                if ts0.len() == ts1.len() {
                    let mut ts = Vec::with_capacity(ts0.len());
                    for (t0, t1) in Iterator::zip(ts0.iter(), ts1.iter()) {
                        ts.push(ValueTypeExt::merge(t0, t1));
                    }
                    ValueTypeExt::Tuple(ts)
                } else {
                    ValueTypeExt::EngineSpecific {
                        base_model: Box::new(base.clone()),
                        alt_model: Box::new(alt.clone()),
                    }
                }
            }
            (ValueTypeExt::Record(items0), ValueTypeExt::Record(items1)) => {
                if items0.len() == items1.len() {
                    let mut items = Vec::new();
                    for ((l0, t0), (l1, t1)) in Iterator::zip(items0.iter(), items1.iter()) {
                        if l0 != l1 {
                            return ValueTypeExt::EngineSpecific {
                                base_model: Box::new(base.clone()),
                                alt_model: Box::new(alt.clone()),
                            };
                        }
                        items.push((l0.clone(), ValueTypeExt::merge(t0, t1)));
                    }
                    ValueTypeExt::Record(items)
                } else {
                    ValueTypeExt::EngineSpecific {
                        base_model: Box::new(base.clone()),
                        alt_model: Box::new(alt.clone()),
                    }
                }
            }
            (ValueTypeExt::Union(items0), ValueTypeExt::Union(items1)) => {
                let keys0 = items0.keys().collect::<HashSet<_>>();
                let keys1 = items1.keys().collect::<HashSet<_>>();
                if keys0 == keys1 {
                    let mut items = BTreeMap::new();
                    for (k, t0) in items0.iter() {
                        let t1 = items1.get(k).unwrap();
                        let t = Self::merge(t0, t1);
                        items.insert(k.clone(), t);
                    }
                    ValueTypeExt::Union(items)
                } else {
                    ValueTypeExt::EngineSpecific {
                        base_model: Box::new(base.clone()),
                        alt_model: Box::new(alt.clone()),
                    }
                }
            }
            (ValueTypeExt::Seq(t0), ValueTypeExt::Seq(t1)) => {
                ValueTypeExt::Seq(Box::new(Self::merge(t0, t1)))
            }
            (ValueTypeExt::Option(t0), ValueTypeExt::Option(t1)) => {
                ValueTypeExt::Option(Box::new(Self::merge(t0, t1)))
            }
            (x @ ValueTypeExt::EngineSpecific { .. }, _)
            | (_, x @ ValueTypeExt::EngineSpecific { .. }) => {
                unreachable!("merge: normalized ValueTypeExt should not be EngineSpecific: {x:?}")
            }
            (x, y) => ValueTypeExt::EngineSpecific {
                base_model: Box::new(x.clone()),
                alt_model: Box::new(y.clone()),
            },
        }
    }

    /// Reduces top-level disjunctions to present a ValueType-compatible WHNF, if possible
    pub fn simplify(&self) -> Cow<'_, Self> {
        match self {
            ValueTypeExt::EngineSpecific {
                base_model,
                alt_model,
            } => {
                let base = base_model.normalize(ModelKind::BaseModel);
                let alt = alt_model.normalize(ModelKind::AltModel);
                Cow::Owned(Self::merge(base.as_ref(), alt.as_ref()))
            }
            _ => Cow::Borrowed(self),
        }
    }

    /// Solves all disjunctions using the argument `model`.
    pub fn normalize(&self, model: ModelKind) -> Cow<'_, Self> {
        if !self.depends_on_model() {
            return Cow::Borrowed(self);
        }
        match self {
            ValueTypeExt::EngineSpecific {
                base_model,
                alt_model,
            } => match model {
                ModelKind::BaseModel => base_model.normalize(model),
                ModelKind::AltModel => alt_model.normalize(model),
            },
            ValueTypeExt::Tuple(ts) => Cow::Owned(ValueTypeExt::Tuple(
                ts.iter().map(|t| t.normalize(model).into_owned()).collect(),
            )),
            ValueTypeExt::Record(fs) => Cow::Owned(ValueTypeExt::Record(
                fs.iter()
                    .map(|(l, t)| (l.clone(), t.normalize(model).into_owned()))
                    .collect(),
            )),
            ValueTypeExt::Union(branches) => Cow::Owned(ValueTypeExt::Union(
                branches
                    .iter()
                    .map(|(l, t)| (l.clone(), t.normalize(model).into_owned()))
                    .collect(),
            )),
            ValueTypeExt::Seq(elt) => Cow::Owned(ValueTypeExt::Seq(Box::new(
                elt.normalize(model).into_owned(),
            ))),
            ValueTypeExt::Option(inner) => Cow::Owned(ValueTypeExt::Option(Box::new(
                inner.normalize(model).into_owned(),
            ))),
            ValueTypeExt::PhantomData(inner) => Cow::Owned(ValueTypeExt::PhantomData(Box::new(
                inner.normalize(model).into_owned(),
            ))),
            ValueTypeExt::Any
            | ValueTypeExt::Empty
            | ValueTypeExt::ViewObj
            | ValueTypeExt::Base(_)
            | ValueTypeExt::NumericHole
            | ValueTypeExt::Signed(_) => {
                unreachable!("excluded by depends_on_model short-circuit")
            }
        }
    }

    pub fn unify(
        &self,
        other: &ValueTypeExt,
    ) -> Result<ValueTypeExt, UnificationError<ValueTypeExt>> {
        match (self, other) {
            // NOTE - we have to specify these patterns before the similar cases for Empty because we want (Empty, Any) in either order to yield Empty
            (ValueTypeExt::Any, rhs) => Ok(rhs.clone()),
            (lhs, ValueTypeExt::Any) => Ok(lhs.clone()),

            (ValueTypeExt::Empty, rhs) => Ok(rhs.clone()),
            (lhs, ValueTypeExt::Empty) => Ok(lhs.clone()),

            (ValueTypeExt::ViewObj, ValueTypeExt::ViewObj) => Ok(ValueTypeExt::ViewObj),
            (
                ValueTypeExt::EngineSpecific {
                    base_model,
                    alt_model,
                },
                other,
            ) => {
                let base_model =
                    Box::new(base_model.unify(&other.normalize(ModelKind::BaseModel))?);
                let alt_model = Box::new(alt_model.unify(&other.normalize(ModelKind::AltModel))?);
                Ok(ValueTypeExt::EngineSpecific {
                    base_model,
                    alt_model,
                })
            }
            (
                this,
                ValueTypeExt::EngineSpecific {
                    base_model,
                    alt_model,
                },
            ) => {
                let base_model = Box::new(this.normalize(ModelKind::BaseModel).unify(base_model)?);
                let alt_model = Box::new(this.normalize(ModelKind::AltModel).unify(alt_model)?);
                Ok(ValueTypeExt::EngineSpecific {
                    base_model,
                    alt_model,
                })
            }
            (ValueTypeExt::NumericHole, ValueTypeExt::NumericHole) => Ok(ValueTypeExt::NumericHole),
            (ValueTypeExt::NumericHole, t) | (t, ValueTypeExt::NumericHole) if t.is_numeric() => {
                Ok(t.clone())
            }
            (ValueTypeExt::Base(b1), ValueTypeExt::Base(b2)) => {
                if b1 == b2 {
                    Ok(ValueTypeExt::Base(*b1))
                } else {
                    Err(UnificationError::Unsatisfiable(self.clone(), other.clone()))
                }
            }
            (ValueTypeExt::Signed(s1), ValueTypeExt::Signed(s2)) => {
                if s1 == s2 {
                    Ok(ValueTypeExt::Signed(*s1))
                } else {
                    Err(UnificationError::Unsatisfiable(self.clone(), other.clone()))
                }
            }
            (ValueTypeExt::Tuple(ts1), ValueTypeExt::Tuple(ts2)) => {
                if ts1.len() != ts2.len() {
                    // tuple arity mismatch
                    return Err(UnificationError::Unsatisfiable(self.clone(), other.clone()));
                }
                let mut ts = Vec::new();
                for (t1, t2) in Iterator::zip(ts1.iter(), ts2.iter()) {
                    ts.push(t1.unify(t2)?);
                }
                Ok(ValueTypeExt::Tuple(ts))
            }
            (ValueTypeExt::Record(fs1), ValueTypeExt::Record(fs2)) => {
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
                    fs.push((l1.clone(), t1.unify(t2)?));
                }
                Ok(ValueTypeExt::Record(fs))
            }
            (ValueTypeExt::Union(bs1), ValueTypeExt::Union(bs2)) => {
                let mut bs: BTreeMap<Label, ValueTypeExt> = BTreeMap::new();

                let keys1 = bs1.keys().collect::<HashSet<_>>();
                let keys2 = bs2.keys().collect::<HashSet<_>>();

                let keys_common = HashSet::union(&keys1, &keys2).cloned();

                for key in keys_common.into_iter() {
                    match (bs1.get(key), bs2.get(key)) {
                        (Some(t1), Some(t2)) => {
                            let t = t1.unify(t2)?;
                            bs.insert(key.clone(), t);
                        }
                        (Some(t), None) | (None, Some(t)) => {
                            bs.insert(key.clone(), t.clone());
                        }
                        (None, None) => unreachable!("key must appear in at least one operand"),
                    }
                }

                Ok(ValueTypeExt::Union(bs))
            }
            (ValueTypeExt::Seq(t1), ValueTypeExt::Seq(t2)) => {
                Ok(ValueTypeExt::Seq(Box::new(t1.unify(t2)?)))
            }
            (ValueTypeExt::Option(t1), ValueTypeExt::Option(t2)) => {
                Ok(ValueTypeExt::Option(Box::new(t1.unify(t2)?)))
            }
            (t1, t2) => Err(UnificationError::Unsatisfiable(t1.clone(), t2.clone())),
        }
    }

    pub(crate) fn tuple_proj(self, index: usize) -> AResult<ValueTypeExt> {
        match self {
            ValueTypeExt::Tuple(vs) => Ok(vs[index].clone()),
            ValueTypeExt::EngineSpecific {
                base_model,
                alt_model,
            } => {
                let base = base_model.tuple_proj(index)?;
                let alt = alt_model.tuple_proj(index)?;
                Ok(ValueTypeExt::merge(&base, &alt))
            }
            other => Err(anyhow!("tuple projection on non-tuple type {other:?}")),
        }
    }

    pub(crate) fn record_proj(&self, label: &str) -> AResult<ValueTypeExt> {
        match self {
            ValueTypeExt::Record(vs) => {
                for (l, v) in vs.iter() {
                    if l.as_ref() == label {
                        return Ok(v.clone());
                    }
                }
                unreachable!()
            }
            ValueTypeExt::EngineSpecific {
                base_model,
                alt_model,
            } => {
                let base = base_model.record_proj(label)?;
                let alt = alt_model.record_proj(label)?;
                Ok(ValueTypeExt::merge(&base, &alt))
            }
            other => Err(anyhow!("record projection on non-record type {other:?}")),
        }
    }

    pub fn try_to_valuetype(&self) -> Option<ValueType> {
        match self {
            ValueTypeExt::Any => Some(ValueType::Any),
            ValueTypeExt::Empty => Some(ValueType::Empty),
            ValueTypeExt::ViewObj => Some(ValueType::ViewObj),
            ValueTypeExt::Base(b) => Some(ValueType::Base(*b)),
            ValueTypeExt::NumericHole => Some(ValueType::NumericHole),
            ValueTypeExt::Signed(s) => Some(ValueType::Signed(*s)),
            ValueTypeExt::Tuple(v) => {
                let mut vs = Vec::with_capacity(v.len());
                for v in v {
                    vs.push(v.try_to_valuetype()?);
                }
                Some(ValueType::Tuple(vs))
            }
            ValueTypeExt::Record(v) => {
                let mut vs = Vec::with_capacity(v.len());
                for (l, v) in v {
                    vs.push((l.clone(), v.try_to_valuetype()?));
                }
                Some(ValueType::Record(vs))
            }
            ValueTypeExt::Union(v) => {
                let mut branches = BTreeMap::new();
                for (lab, t) in v {
                    branches.insert(lab.clone(), t.try_to_valuetype()?);
                }
                Some(ValueType::Union(branches))
            }
            ValueTypeExt::Seq(v) => Some(ValueType::Seq(Box::new(v.try_to_valuetype()?))),
            ValueTypeExt::Option(v) => Some(ValueType::Option(Box::new(v.try_to_valuetype()?))),
            ValueTypeExt::PhantomData(v) => {
                Some(ValueType::PhantomData(Box::new(v.try_to_valuetype()?)))
            }
            ValueTypeExt::EngineSpecific { .. } => None,
        }
    }

    pub fn reify(self, compiler: &FormatCompiler) -> ValueType {
        match self {
            ValueTypeExt::EngineSpecific {
                base_model,
                alt_model,
            } => {
                if compiler.params.alternate_processing_model {
                    alt_model.reify(compiler)
                } else {
                    base_model.reify(compiler)
                }
            }
            ValueTypeExt::Any => ValueType::Any,
            ValueTypeExt::Empty => ValueType::Empty,
            ValueTypeExt::ViewObj => ValueType::ViewObj,
            ValueTypeExt::Base(b) => ValueType::Base(b),
            ValueTypeExt::NumericHole => ValueType::NumericHole,
            ValueTypeExt::Signed(s) => ValueType::Signed(s),
            ValueTypeExt::Tuple(v) => {
                let mut vs = Vec::with_capacity(v.len());
                for v in v {
                    vs.push(v.reify(compiler));
                }
                ValueType::Tuple(vs)
            }
            ValueTypeExt::Record(v) => {
                let mut vs = Vec::with_capacity(v.len());
                for (l, v) in v {
                    vs.push((l.clone(), v.reify(compiler)));
                }
                ValueType::Record(vs)
            }
            ValueTypeExt::Union(v) => {
                let mut branches = BTreeMap::new();
                for (lab, t) in v {
                    branches.insert(lab, t.reify(compiler));
                }
                ValueType::Union(branches)
            }
            ValueTypeExt::Seq(v) => ValueType::Seq(Box::new(v.reify(compiler))),
            ValueTypeExt::Option(v) => ValueType::Option(Box::new(v.reify(compiler))),
            ValueTypeExt::PhantomData(v) => ValueType::PhantomData(Box::new(v.reify(compiler))),
        }
    }

    pub(crate) fn unwrap_tuple_type(&self) -> AResult<Vec<ValueTypeExt>> {
        match self.simplify().as_ref() {
            ValueTypeExt::Tuple(vs) => Ok(vs.clone()),
            other @ ValueTypeExt::EngineSpecific { .. } => Err(anyhow!(
                "tuple projection over irreducible disjunction: {other:?}"
            )),
            other => Err(anyhow!("tuple projection on non-tuple type {other:?}")),
        }
    }
}

mod __impls {
    use super::*;
    use crate::{Arith, TypeHint, UnaryOp};

    impl crate::numeric::core::Expr {
        fn infer_type_ext(&self, scope: &TypeScope<'_, ValueTypeExt>) -> AResult<ValueTypeExt> {
            match self {
                Self::Const(c) => Ok(c.get_type().into()),
                Self::BinOp(op, lhs, rhs) => {
                    if let Some(rep) = op.cast_rep() {
                        return Ok(ValueTypeExt::from(ValueType::from(rep)));
                    } else {
                        let lhs = lhs.infer_type_ext(scope)?;
                        let rhs = rhs.infer_type_ext(scope)?;
                        Ok(lhs.unify(&rhs)?)
                    }
                }
                Self::UnaryOp(op, inner) => {
                    if let Some(rep) = op.cast_rep() {
                        return Ok(ValueTypeExt::from(ValueType::from(rep)));
                    } else {
                        inner.infer_type_ext(scope)
                    }
                }
                Self::Cast(op, _) => Ok(ValueTypeExt::from(ValueType::from(op.out_rep))),
                Self::NumVar(name) => match scope.get_type_by_name(name) {
                    crate::ValueKind::View => Err(anyhow!("variable {} is a view", name)),
                    crate::ValueKind::Value(vt) => Ok(vt.clone()),
                    crate::ValueKind::Format(_) => Err(anyhow!("variable {} is a format", name)),
                },
            }
        }
    }

    impl Expr {
        pub(crate) fn infer_type_ext(
            &self,
            scope: &TypeScope<'_, ValueTypeExt>,
        ) -> AResult<ValueTypeExt> {
            match self {
                Expr::Var(name) => match scope.get_type_by_name(name) {
                    ValueKind::Value(t) => Ok(t.clone()),
                    ValueKind::Format(_t) => Err(anyhow!(
                        "expected ValueKind::Value, found ValueKind::Format for var {name}"
                    )),
                    ValueKind::View => Err(anyhow!(
                        "expected ValueKind::Value, found ValueKind::View for var {name}"
                    )),
                },
                Expr::Bool(_b) => Ok(ValueTypeExt::Base(BaseType::Bool)),
                Expr::U8(_n) => Ok(ValueTypeExt::Base(BaseType::U8)),
                Expr::U16(_n) => Ok(ValueTypeExt::Base(BaseType::U16)),
                Expr::U32(_n) => Ok(ValueTypeExt::Base(BaseType::U32)),
                Expr::U64(_n) => Ok(ValueTypeExt::Base(BaseType::U64)),
                Expr::Numeric(n_tree) => n_tree.infer_type_ext(scope),
                Expr::Tuple(exprs) => {
                    let mut ts = Vec::new();
                    for expr in exprs {
                        ts.push(expr.infer_type_ext(scope)?);
                    }
                    Ok(ValueTypeExt::Tuple(ts))
                }
                Expr::TupleProj(head, index) => {
                    let t = head.infer_type_ext(scope)?;
                    t.tuple_proj(*index)
                }
                Expr::Record(fields) => {
                    let mut fs = Vec::new();
                    for (label, expr) in fields {
                        fs.push((label.clone(), expr.infer_type_ext(scope)?));
                    }
                    Ok(ValueTypeExt::Record(fs))
                }
                Expr::RecordProj(head, label) => head.infer_type_ext(scope)?.record_proj(label),
                Expr::Variant(label, expr) => Ok(ValueTypeExt::Union(BTreeMap::from([(
                    label.clone(),
                    expr.infer_type_ext(scope)?,
                )]))),
                Expr::Seq(exprs) => {
                    let mut t = ValueTypeExt::Any;
                    for e in exprs {
                        t = t.unify(&e.infer_type_ext(scope)?)?;
                    }
                    Ok(ValueTypeExt::Seq(Box::new(t)))
                }
                Expr::Match(head, branches) => {
                    if branches.is_empty() {
                        return Err(anyhow!("cannot infer type of empty match expression"));
                    }
                    let head_type = Rc::new(head.infer_type_ext(scope)?);
                    let mut t = ValueTypeExt::Any;
                    for (pattern, branch) in branches {
                        t = t.unify(&pattern.infer_expr_branch_type_ext(
                            scope,
                            head_type.clone(),
                            branch,
                        )?)?;
                    }
                    Ok(t)
                }
                Expr::Destructure(head, pattern, body) => {
                    let head_type = Rc::new(head.infer_type_ext(scope)?);
                    let t = pattern.infer_expr_branch_type_ext(scope, head_type.clone(), body)?;
                    if !pattern.is_irrefutable_for_ext(&head_type) {
                        return Err(anyhow!(
                            "Destructure pattern {pattern:?} is refutable for head type {head_type:?}"
                        ));
                    }
                    Ok(t)
                }
                Expr::Lambda(..) => Err(anyhow!("infer_type encountered unexpected lambda")),

                Expr::IntRel(_rel, x, y) => {
                    match (x.infer_type_ext(scope)?, y.infer_type_ext(scope)?) {
                        (ValueTypeExt::Base(b1), ValueTypeExt::Base(b2))
                            if b1 == b2 && b1.is_numeric() =>
                        {
                            Ok(ValueTypeExt::Base(BaseType::Bool))
                        }
                        (x, y) => Err(anyhow!(
                            "mismatched operand types for {_rel:?}: {x:?}, {y:?}"
                        )),
                    }
                }
                Expr::Arith(_arith @ (Arith::BoolAnd | Arith::BoolOr), x, y) => {
                    match (x.infer_type_ext(scope)?, y.infer_type_ext(scope)?) {
                        (
                            ValueTypeExt::Base(BaseType::Bool),
                            ValueTypeExt::Base(BaseType::Bool),
                        ) => Ok(ValueTypeExt::Base(BaseType::Bool)),
                        (x, y) => Err(anyhow!(
                            "mismatched operand types for {_arith:?}: {x:?}, {y:?}"
                        )),
                    }
                }

                Expr::Arith(_arith, x, y) => {
                    let (t1, t2) = (x.infer_type_ext(scope)?, y.infer_type_ext(scope)?);
                    match t1.unify(&t2) {
                        // NOTE - signed arithmetic is only supported within `Expr::Numeric`
                        Ok(t0) if t0.is_unsigned_or_auto() => Ok(t0),
                        _ => Err(anyhow!(
                            "mismatched operand types for {_arith:?}: {t1:?}, {t2:?}"
                        )),
                    }
                }
                Expr::Unary(_op @ UnaryOp::BoolNot, x) => match x.infer_type_ext(scope)? {
                    ValueTypeExt::Base(BaseType::Bool) => Ok(ValueTypeExt::Base(BaseType::Bool)),
                    x => Err(anyhow!("unexpected operand type for {_op:?}: {x:?}")),
                },
                Expr::Unary(_op @ (UnaryOp::IntSucc | UnaryOp::IntPred), x) => {
                    match x.infer_type_ext(scope)? {
                        t if t.is_unsigned_or_auto() => Ok(t),
                        x => Err(anyhow!("unexpected operand type for {_op:?}: {x:?}")),
                    }
                }

                Expr::AsU8(x) => match x.infer_type_ext(scope)? {
                    ValueTypeExt::Base(b) if b.is_numeric() => Ok(ValueTypeExt::Base(BaseType::U8)),
                    x => Err(anyhow!("unsound type cast AsU8(_ : {x:?})")),
                },
                Expr::AsU16(x) => match x.infer_type_ext(scope)? {
                    ValueTypeExt::Base(b) if b.is_numeric() => {
                        Ok(ValueTypeExt::Base(BaseType::U16))
                    }
                    x => Err(anyhow!("unsound type cast AsU16(_ : {x:?})")),
                },
                Expr::AsU32(x) => match x.infer_type_ext(scope)? {
                    ValueTypeExt::Base(b) if b.is_numeric() => {
                        Ok(ValueTypeExt::Base(BaseType::U32))
                    }
                    x => Err(anyhow!("unsound type cast AsU32(_ : {x:?})")),
                },
                Expr::AsU64(x) => match x.infer_type_ext(scope)? {
                    ValueTypeExt::Base(b) if b.is_numeric() => {
                        Ok(ValueTypeExt::Base(BaseType::U64))
                    }
                    x => Err(anyhow!("cannot convert {x:?} to U64")),
                },
                // NOTE - unlike AsU8..AsU64, signed operands are rejected; use `AsChar(AsU32(x))` instead
                Expr::AsChar(x) => match x.infer_type_ext(scope)? {
                    t if t.is_unsigned_or_auto() => Ok(ValueTypeExt::Base(BaseType::Char)),
                    x => Err(anyhow!("unsound type cast AsChar(_ : {x:?})")),
                },
                Expr::U16Be(bytes) => {
                    let _t = bytes.infer_type_ext(scope)?;
                    match _t.as_tuple_type() {
                        [
                            ValueTypeExt::Base(BaseType::U8),
                            ValueTypeExt::Base(BaseType::U8),
                        ] => Ok(ValueTypeExt::Base(BaseType::U16)),
                        _ => Err(anyhow!("unsound byte-level type cast U16Be(_ : {_t:?})")),
                    }
                }
                Expr::U16Le(bytes) => {
                    let _t = bytes.infer_type_ext(scope)?;
                    match _t.as_tuple_type() {
                        [
                            ValueTypeExt::Base(BaseType::U8),
                            ValueTypeExt::Base(BaseType::U8),
                        ] => Ok(ValueTypeExt::Base(BaseType::U16)),
                        _ => Err(anyhow!("unsound byte-level type cast U16Le(_ : {_t:?})")),
                    }
                }
                Expr::U32Be(bytes) => {
                    let _t = bytes.infer_type_ext(scope)?;
                    match _t.as_tuple_type() {
                        [
                            ValueTypeExt::Base(BaseType::U8),
                            ValueTypeExt::Base(BaseType::U8),
                            ValueTypeExt::Base(BaseType::U8),
                            ValueTypeExt::Base(BaseType::U8),
                        ] => Ok(ValueTypeExt::Base(BaseType::U32)),
                        _ => Err(anyhow!("unsound byte-level type cast U32Be(_ : {_t:?})")),
                    }
                }
                Expr::U32Le(bytes) => {
                    let _t = bytes.infer_type_ext(scope)?;
                    match _t.as_tuple_type() {
                        [
                            ValueTypeExt::Base(BaseType::U8),
                            ValueTypeExt::Base(BaseType::U8),
                            ValueTypeExt::Base(BaseType::U8),
                            ValueTypeExt::Base(BaseType::U8),
                        ] => Ok(ValueTypeExt::Base(BaseType::U32)),
                        _ => Err(anyhow!("unsound byte-level type cast U32Le(_ : {_t:?})")),
                    }
                }
                Expr::U64Be(bytes) | Expr::U64Le(bytes) => {
                    let _t = bytes.infer_type_ext(scope)?;
                    match _t.as_tuple_type() {
                        [
                            ValueTypeExt::Base(BaseType::U8),
                            ValueTypeExt::Base(BaseType::U8),
                            ValueTypeExt::Base(BaseType::U8),
                            ValueTypeExt::Base(BaseType::U8),
                            ValueTypeExt::Base(BaseType::U8),
                            ValueTypeExt::Base(BaseType::U8),
                            ValueTypeExt::Base(BaseType::U8),
                            ValueTypeExt::Base(BaseType::U8),
                        ] => Ok(ValueTypeExt::Base(BaseType::U64)),
                        other => Err(anyhow!(
                            "U64Be/Le: expected (U8, U8, U8, U8, U8, U8, U8, U8), found {other:#?}"
                        )),
                    }
                }
                Expr::SeqLength(seq) => match seq.infer_type_ext(scope)? {
                    ValueTypeExt::Seq(_t) => Ok(ValueTypeExt::NumericHole),
                    other => Err(anyhow!("seq-length called on non-sequence type: {other:?}")),
                },
                Expr::SeqIx(seq, index) => match seq.infer_type_ext(scope)? {
                    ValueTypeExt::Seq(t) => {
                        let index_type = index.infer_type_ext(scope)?;
                        if !index_type.is_unsigned_or_auto() {
                            return Err(anyhow!(
                                "SeqIx `index` param: expected unsigned or auto, found {index_type:?}"
                            ));
                        }
                        Ok(ValueTypeExt::clone(&t))
                    }
                    other => Err(anyhow!("SeqIx: expected Seq, found {other:?}")),
                },
                Expr::SubSeq(seq, start, length) | Expr::SubSeqInflate(seq, start, length) => {
                    let op = if matches!(self, Expr::SubSeq(..)) {
                        "SubSeq"
                    } else {
                        "SubSeqInflate"
                    };
                    match seq.infer_type_ext(scope)? {
                        ValueTypeExt::Seq(t) => {
                            for (what, expr) in [("start", start), ("length", length)] {
                                let t = expr.infer_type_ext(scope)?;
                                if !t.is_unsigned_or_auto() {
                                    return Err(anyhow!(
                                        "{op} `{what}` param: expected unsigned or auto, found {t:?}"
                                    ));
                                }
                            }
                            Ok(ValueTypeExt::Seq(t))
                        }
                        other => Err(anyhow!("{op}: expected Seq, found {other:?}")),
                    }
                }
                Expr::FlatMap(expr, seq) => match expr.as_ref() {
                    Expr::Lambda(name, expr) => match seq.infer_type_ext(scope)? {
                        ValueTypeExt::Seq(t) => {
                            let mut child_scope = TypeScope::child(scope);
                            child_scope.push(name.clone(), *t);
                            match expr.infer_type_ext(&child_scope)? {
                                ValueTypeExt::Seq(t2) => Ok(ValueTypeExt::Seq(t2)),
                                other => Err(anyhow!("FlatMap: expected Seq, found {other:?}")),
                            }
                        }
                        other => Err(anyhow!("FlatMap: expected Seq, found {other:?}")),
                    },
                    other => Err(anyhow!("FlatMap: expected Lambda, found {other:?}")),
                },
                Expr::FlatMapAccum(expr, accum, accum_type, seq) => match expr.as_ref() {
                    Expr::Lambda(name, expr) => match seq.infer_type_ext(scope)? {
                        ValueTypeExt::Seq(t) => {
                            let accum_type: ValueTypeExt =
                                (**accum_type.into_inner()).clone().into();
                            let accum_type = accum.infer_type_ext(scope)?.unify(&accum_type)?;
                            let mut child_scope = TypeScope::child(scope);
                            child_scope.push(
                                name.clone(),
                                ValueTypeExt::Tuple(vec![accum_type.clone(), *t]),
                            );
                            match expr
                                .infer_type_ext(&child_scope)?
                                .unwrap_tuple_type()?
                                .as_mut_slice()
                            {
                                [accum_result, ValueTypeExt::Seq(t2)] => {
                                    accum_result.unify(&accum_type)?;
                                    Ok(ValueTypeExt::Seq(t2.clone()))
                                }
                                _ => Err(anyhow!("FlatMapAccum: expected two values")),
                            }
                        }
                        other => Err(anyhow!("FlatMapAccum: expected Seq, found {other:?}")),
                    },
                    other => Err(anyhow!("FlatMapAccum: expected Lambda, found {other:?}")),
                },
                Expr::LeftFold(expr, accum, accum_type, seq) => match expr.as_ref() {
                    Expr::Lambda(name, expr) => match seq.infer_type_ext(scope)? {
                        ValueTypeExt::Seq(t) => {
                            let accum_type: ValueTypeExt =
                                (**accum_type.into_inner()).clone().into();
                            let accum_type = accum.infer_type_ext(scope)?.unify(&accum_type)?;
                            let mut child_scope = TypeScope::child(scope);
                            child_scope.push(
                                name.clone(),
                                ValueTypeExt::Tuple(vec![accum_type.clone(), *t]),
                            );
                            Ok(expr.infer_type_ext(&child_scope)?.unify(&accum_type)?)
                        }
                        other => Err(anyhow!("LeftFold: expected Seq, found {other:?}")),
                    },
                    other => Err(anyhow!("LeftFold: expected Lambda, found {other:?}")),
                },
                Expr::FindByKey(_is_sorted, get_key, query_key, seq) => match get_key.as_ref() {
                    Expr::Lambda(name, expr) => match seq.infer_type_ext(scope)? {
                        ValueTypeExt::Seq(t) => {
                            let key_type = query_key.infer_type_ext(scope)?;
                            let mut child_scope = TypeScope::child(scope);
                            child_scope.push(name.clone(), t.as_ref().clone());
                            match expr.infer_type_ext(&child_scope)?.unify(&key_type)? {
                                ValueTypeExt::Base(b) if b.is_numeric() => {
                                    Ok(ValueTypeExt::Option(t))
                                }
                                ValueTypeExt::Seq(b)
                                    if matches!(b.as_ref(), ValueTypeExt::Base(BaseType::U8)) =>
                                {
                                    Ok(ValueTypeExt::Option(t))
                                }
                                other => Err(anyhow!(
                                    "FindByKey: expected an unsigned or byte-string key type, found {other:?}"
                                )),
                            }
                        }
                        other => Err(anyhow!("FindByKey: expected Seq, found {other:?}")),
                    },
                    other => Err(anyhow!("FindByKey: Expected Lambda, found {other:?}")),
                },
                Expr::FlatMapList(expr, ret_type, seq) => match expr.as_ref() {
                    Expr::Lambda(name, expr) => match seq.infer_type_ext(scope)? {
                        ValueTypeExt::Seq(t) => {
                            let ret_type: ValueTypeExt = (**ret_type.into_inner()).clone().into();
                            let mut child_scope = TypeScope::child(scope);
                            child_scope.push(
                                name.clone(),
                                ValueTypeExt::Tuple(vec![
                                    ValueTypeExt::Seq(Box::new(ret_type)),
                                    *t,
                                ]),
                            );
                            match expr.infer_type_ext(&child_scope)? {
                                ValueTypeExt::Seq(t2) => Ok(ValueTypeExt::Seq(t2)),
                                other => Err(anyhow!("FlatMapList: expected Seq, found {other:?}")),
                            }
                        }
                        other => Err(anyhow!("FlatMapList: expected Seq, found {other:?}")),
                    },
                    other => Err(anyhow!("FlatMapList: expected Lambda, found {other:?}")),
                },
                Expr::EnumFromTo(start, end) => {
                    let start_type = start.infer_type_ext(scope)?;
                    let end_type = end.infer_type_ext(scope)?;

                    let Ok(t) = start_type.unify(&end_type) else {
                        return Err(anyhow!(
                            "EnumFromTo: start and end do not agree: {start_type:?} ∩ {end_type:?} = ∅"
                        ));
                    };

                    // NOTE - checked after unification so that a signed bound cannot hide behind an Auto one
                    if !t.is_unsigned_or_auto() {
                        return Err(anyhow!(
                            "EnumFromTo: bounds must be unsigned or auto, found {t:?}"
                        ));
                    }

                    Ok(ValueTypeExt::Seq(Box::new(t)))
                }
                Expr::Dup(count, expr) => {
                    let count_type = count.infer_type_ext(scope)?;
                    if !count_type.is_unsigned_or_auto() {
                        return Err(anyhow!(
                            "Dup: count should be unsigned or auto, found {count_type:?}"
                        ));
                    }
                    let t = expr.infer_type_ext(scope)?;
                    Ok(ValueTypeExt::Seq(Box::new(t)))
                }
                Expr::LiftOption(expr) => match expr {
                    Some(expr) => Ok(ValueTypeExt::Option(Box::new(expr.infer_type_ext(scope)?))),
                    None => Ok(ValueTypeExt::Option(Box::new(ValueTypeExt::Any))),
                },
                Expr::Append(lhs, rhs) => {
                    let lhs_type = lhs.infer_type_ext(scope)?;
                    let rhs_type = rhs.infer_type_ext(scope)?;
                    match (&lhs_type, &rhs_type) {
                        (ValueTypeExt::Seq(t1), ValueTypeExt::Seq(t2)) => {
                            let elem_t = t1.unify(t2)?;
                            Ok(ValueTypeExt::Seq(Box::new(elem_t)))
                        }
                        (ValueTypeExt::Seq(..), other) => {
                            Err(anyhow!("Append: rhs is not Seq: {other:?}"))
                        }
                        (other, ValueTypeExt::Seq(..)) => {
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

    impl AsRef<ValueTypeExt> for TypeHintExt {
        fn as_ref(&self) -> &ValueTypeExt {
            self.0.as_ref()
        }
    }

    impl Serialize for TypeHintExt {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            self.0.serialize(serializer)
        }
    }

    impl From<ValueTypeExt> for TypeHintExt {
        fn from(t: ValueTypeExt) -> Self {
            Self(Container::new(t))
        }
    }

    impl From<TypeHint> for TypeHintExt {
        fn from(t: TypeHint) -> Self {
            let inner: ValueTypeExt = t.as_ref().clone().into();
            Self(Container::new(inner))
        }
    }
}
