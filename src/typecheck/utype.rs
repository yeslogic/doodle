use super::*;

macro_rules! define_metavariable {
    ( $( $name:ident $(, $attr:meta )* );+ $(;)? ) => {
        $(
            $(
                #[$attr]
            )?
            #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
            #[repr(transparent)]
            pub struct $name(pub(crate) usize);

            impl $name {
                #[inline(always)]
                pub const fn new(ix: usize) -> Self {
                    Self(ix)
                }

                #[inline(always)]
                #[allow(deprecated)]
                pub const fn to_usize(self) -> usize {
                    self.0
                }
            }
        )+
    };
}

define_metavariable! {
    UVar, doc = "Generic unification metavariable used by [TypeChecker]";
    // TVar, doc = "Tree (forest-index) metavariable used by [TypeChecker] to refer to (the root-type of) embedded numeric trees", deprecated;
    NVar, doc = "Local unification metavariable used by [`InferenceEngine`](inference::InferenceEngine)";
}

// SECTION - UType definition and impls
/// Unification type, equivalent to ValueType up to abstraction
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UType {
    /// Reserved case for Formats that fundamentally cannot be parsed successfully (Format::Fail and implied failure-cases)
    Empty,
    /// Anonymous type-hole for shape-only unifications (i.e. where we would want to use a meta-variable but don't have one available).
    Hole,
    /// Reserved case for View-Objects manifest through ViewFormat::ReifyView
    ViewObj,
    /// Indexed type-hole acting as a unification metavariable
    Var(UVar),
    Base(BaseType),
    Tuple(Vec<Rc<UType>>),
    Record(Vec<(Label, Rc<UType>)>),
    Seq(Rc<UType>, SeqBorrowHint),
    /// For `std::option::Option<InnerType>`
    Option(Rc<UType>),
    PhantomData(Rc<UType>),
    // REVIEW[epic=embedded-num] - should this be PrimInt instead?
    Int(IntType),
}

impl UType {
    pub fn seq(self: Rc<Self>) -> Self {
        Self::Seq(self, SeqBorrowHint::Constructed)
    }

    pub fn opt(self: Rc<Self>) -> Self {
        Self::Option(self)
    }

    /// Constructs a `UType::Seq` specialized when inducing the type-constraints
    /// on empty sequences, to avoid locking in [`SeqBorrowHint`] choices that
    /// would cause failures or silent demotions during later unification.
    pub fn seq_empty(self: Rc<Self>) -> Self {
        Self::Seq(self, SeqBorrowHint::Empty)
    }

    /// Constructs a `UType::Seq` with an elem-type of `self` and a
    /// borrow-hint of [`SeqBorrowHint::BufferView`.
    pub fn seq_view(self: Rc<Self>) -> Self {
        Self::Seq(self, SeqBorrowHint::BufferView)
    }

    pub fn seq_array(self: Rc<Self>) -> Self {
        Self::Seq(self, SeqBorrowHint::ReadArray)
    }
}

impl UType {
    pub const UNIT: Self = UType::Tuple(Vec::new());

    pub fn tuple<T>(elems: impl IntoIterator<Item = T>) -> Self
    where
        T: Into<Rc<UType>>,
    {
        Self::Tuple(elems.into_iter().map(Into::into).collect())
    }

    /// Attempts to convert a `ValueType` to an `UType`, returning `Some(ut)` if the conversion was successful.
    ///
    /// Will return `None` if the conversion failed due to the presence of a Union-type,
    /// or recursive reference, at any layer.
    pub(crate) fn from_valuetype(vt: &ValueType) -> Option<UType> {
        match vt {
            ValueType::Any | ValueType::NumericHole => Some(Self::Hole),
            ValueType::Empty => Some(Self::Empty),
            ValueType::ViewObj => Some(Self::ViewObj),
            ValueType::PhantomData(inner) => {
                let inner_t = Self::from_valuetype(inner)?;
                Some(UType::PhantomData(Rc::new(inner_t)))
            }
            ValueType::Base(b) => Some(Self::Base(*b)),
            ValueType::Signed(s) => Some(Self::Int(IntType::from(*s))),
            ValueType::Tuple(vts) => {
                let mut uts = Vec::with_capacity(vts.len());
                for vt in vts.iter() {
                    uts.push(Rc::new(Self::from_valuetype(vt)?));
                }
                Some(Self::Tuple(uts))
            }
            ValueType::Record(vfs) => {
                let mut ufs = Vec::with_capacity(vfs.len());
                for (lab, vf) in vfs.iter() {
                    ufs.push((lab.clone(), Rc::new(Self::from_valuetype(vf)?)));
                }
                Some(Self::Record(ufs))
            }
            ValueType::Union(..) | ValueType::Rec(_) => None,
            ValueType::Option(inner) => {
                let inner_t = Self::from_valuetype(inner)?;
                Some(UType::Option(Rc::new(inner_t)))
            }
            ValueType::Seq(inner) => Some(Self::seq(Rc::new(Self::from_valuetype(inner)?))),
        }
    }
}

impl UType {
    /// Returns an iterator over any **directly**-embedded UTypes for use in occurs-checks (to rule out structurally infinite types).
    ///
    /// Any `UTypes` that only ever appear as a referential breadcrumb rather than a meaningful component
    /// are ignored.
    ///
    /// This method presents a context-agnostic view that merely guarantees that the embedded UTypes of
    /// the receiver are all returned eventually, and in whatever order is most convenient.
    pub fn iter_embeds<'a>(&'a self) -> Box<dyn Iterator<Item = Rc<UType>> + 'a> {
        match self {
            // Special case: PhantomData is reference-only and therefore does not violate occurs-checks even when autorecursively embedded
            UType::PhantomData(..) => Box::new(std::iter::empty()),

            // Leaf Nodes
            UType::Empty
            | UType::ViewObj
            | UType::Hole
            | UType::Var(..)
            | UType::Int(..)
            | UType::Base(..) => Box::new(std::iter::empty()),

            // Non-leaf Nodes
            UType::Tuple(ts) => Box::new(ts.iter().cloned()),
            UType::Record(fs) => Box::new(fs.iter().map(|(_l, t)| t.clone())),
            UType::Seq(t, _) | UType::Option(t) => Box::new(std::iter::once(t.clone())),
        }
    }
}
// !SECTION

// SECTION - VType definition
/// Representation of an inferred type that is either fully-known or partly-known
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum VType {
    Base(BaseSet),
    Int(IntSet),
    /// Leaf-node used for partial solutions whose complete form depends on a UType
    Abstract(Rc<UType>),
    ImplicitTuple(Vec<Rc<UType>>),
    ImplicitRecord(Vec<(Label, Rc<UType>)>),
    IndefiniteUnion(VMId),
}
// !SECTION

// SECTION - Alias definition and impls
/// Association type that identifies the relationship between a metavariable and the possibly-empty set
/// of other meta-variables that must agree in order for the tree to be well-typed.
#[derive(Clone, Debug, Default)]
pub(super) enum Alias {
    #[default]
    Ground, // no aliases anywhere
    BackRef(usize), // direct back-ref to earliest alias (which itself must be canonical)
    Canonical(HashSet<usize>), // list of forward-references to update if usurped by an earlier canonical alias
}

impl Alias {
    /// New, empty alias-set
    pub const fn new() -> Alias {
        Self::Ground
    }

    #[expect(dead_code)]
    /// Returns `true` if `self` is [`Alias::Canonical`] or [`Alias::Ground`].
    pub const fn is_canonical(&self) -> bool {
        matches!(self, Alias::Canonical(..) | Alias::Ground)
    }

    /// Returns `true` if `self` is the canonical alias of at least one other metavariable (i.e. [`Alias::Canonical`] over a non-empty set).
    pub fn is_canonical_nonempty(&self) -> bool {
        match self {
            Alias::Canonical(x) => !x.is_empty(),
            _ => false,
        }
    }

    /// Returns the index of the canonical back-reference if `self` is [`Alias::BackRef`], or `None` otherwise.
    pub fn as_backref(&self) -> Option<usize> {
        match self {
            Alias::Ground | Alias::Canonical(_) => None,
            Alias::BackRef(ix) => Some(*ix),
        }
    }

    /// Adds a forward reference to a canonical-form Alias, forcing it to be [`Alias::Canonical`] if it is not already
    ///
    /// # Panics
    ///
    /// Will panic if `self` is [`Alias::BackRef`]
    pub(super) fn add_forward_ref(&mut self, tgt: usize) {
        match self {
            Alias::Ground => {
                let _ = std::mem::replace(self, Alias::Canonical(HashSet::from([tgt])));
            }
            Alias::BackRef(_) => panic!("cannot add forward-ref to Alias::BackRef"),
            Alias::Canonical(fwd_refs) => {
                fwd_refs.insert(tgt);
            }
        }
    }

    /// Overwrites an Alias to be [`Alias::BackRef`] pointing to the specified index,
    /// returning its old value.
    pub(super) fn set_backref(&mut self, tgt: usize) -> Alias {
        std::mem::replace(self, Alias::BackRef(tgt))
    }

    /// Returns an iterator over the set of forward-references if `self` is [`Alias::Canonical`], or an empty iterator otherwise.
    pub(super) fn iter_fwd_refs<'a>(&'a self) -> Box<dyn Iterator<Item = usize> + 'a> {
        match self {
            Alias::Ground | Alias::BackRef(_) => Box::new(std::iter::empty()),
            Alias::Canonical(fwd_refs) => Box::new(fwd_refs.iter().copied()),
        }
    }

    /// Returns `true` iff `self` is [`Alias::Canonical`] and contains the specified forward-reference.
    pub(super) fn contains_fwd_ref(&self, tgt: usize) -> bool {
        match self {
            Alias::Ground | Alias::BackRef(_) => false,
            Alias::Canonical(fwd_refs) => fwd_refs.contains(&tgt),
        }
    }
}
// !SECTION

// SECTION - VarMapMap definition and impls
/// Association table between the label for a branch-variant and the type of its contents
pub(super) type VarMap = HashMap<Label, Rc<UType>>;

/// Bookkeeping structure that stores the association tables for each union-kinded metavariable constraint (as the underlying value of a VMId),
/// as well as keeping track of the next VMId to use if a novel union-kinded constraint is encountered
///
/// During type unification, co-aliased meta-variables that start out with distinct constraint VMIds will be merged, along with the
/// corresponding VarMaps in question (provided unification is non-conflicting), pruning the entry for one of the two key VMIds.
#[derive(Debug)]
pub(super) struct VarMapMap {
    /// Mapping from VMId to VarMap
    store: HashMap<usize, VarMap>,
    /// Next available VMId value to use
    next_id: usize,
}

impl VarMapMap {
    pub fn new() -> Self {
        Self {
            store: HashMap::new(),
            next_id: 0,
        }
    }

    pub fn as_inner(&self) -> &HashMap<usize, VarMap> {
        &self.store
    }

    pub fn as_inner_mut(&mut self) -> &mut HashMap<usize, VarMap> {
        &mut self.store
    }

    pub fn get_varmap(&self, id: VMId) -> &VarMap {
        self.store
            .get(&id.0)
            .unwrap_or_else(|| unreachable!("missing varmap for {id}"))
    }

    pub fn get_varmap_mut(&mut self, id: VMId) -> &mut VarMap {
        self.store
            .get_mut(&id.0)
            .unwrap_or_else(|| unreachable!("missing varmap for {id}"))
    }

    pub fn get_new_id(&mut self) -> VMId {
        let ret = VMId(self.next_id);
        self.next_id += 1;
        ret
    }
}
// !SECTIOn

// SECTIOn - Constraints definition and impls
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct VMId(pub(super) usize);

/// Type representing the general constraints on a metavariable.
///
/// By default, any meta-variable that is fully unconstrained will have `Constraints::Indefinite` as its value.
///
/// Otherwise, a metavariable will have either `Constraints::Variant` or `Constraints::Invariant` as its value,
/// depending on whether it is observed to be a tagged union-member or an untagged value, respectively.
#[derive(Clone, Debug, Default)]
pub enum Constraints {
    #[default]
    /// Default value before any inference is possible. Erased by any non-trivial unification
    Indefinite,
    /// Indirection via a VarMap Identifier (VMId) to a partial set of observed variants.
    Variant(VMId),
    /// Inferred constraints on a metavariable that is not a tagged union-member. Unification against `Constraints::Variant` may yet be possible but only in select cases.
    Invariant(Constraint),
}

impl Constraints {
    pub const fn new() -> Self {
        Self::Indefinite
    }
}
// !SECTION

// SECTION - Constraint definition and impls
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Constraint {
    /// Direct equivalence with a UType, which should not be a bare `UType::Var` (as that is implied by the independently-tracked Alias value for a metavariable)
    Equiv(Rc<UType>),
    /// Member of a set of ground-types (e.g. in the case of the inner expression of  `Expr::AsU32(..)`)
    Elem(BaseSet),
    /// Constraints implied by projections into a parametric type (e.g. Option, Seq), a Tuple, or a Record
    Proj(ProjShape),
    /// Constraints applied to a known-numeric node
    NumTree(IntSet),
    /// The type of an `Expr::FindByKey` key: an unsigned integer (`Elem(BaseSet::UAny)`) or a byte
    /// string (`Seq(U8)`).
    ///
    /// Every other constraint is compatible with at most one of the two, so a unification with any
    /// non-vacuous constraint decides between them, and the result does not depend on the order of
    /// unification (see `unify_ordkey`). If nothing decides, it is read as `Elem(BaseSet::UAny)`.
    OrdKey,
}

impl Constraint {
    /// Returns true if the constraint is vacuous and therefore equivalent to `Constraints::Indefinite`
    ///
    /// Specifically checks for `Equiv` over `UType::Hole` or `UType::Empty`.
    pub fn is_vacuous(&self) -> bool {
        match self {
            Constraint::Equiv(ut) => matches!(ut.as_ref(), UType::Hole | UType::Empty),
            _ => false,
        }
    }

    /// Normalizes a constraint so that effectively-identical constraints are structurally equivalent.
    ///
    /// Specifically, `Constraint::Equiv(UType::Base(b))` is normalized to `Constraint::Elem(BaseSet::Single(b))`,
    /// and all other constraints are returned unchanged.
    pub fn normalize(self) -> Self {
        if let Constraint::Equiv(ut) = &self
            && let UType::Base(b) = ut.as_ref()
        {
            Constraint::Elem(BaseSet::Single(*b))
        } else {
            self
        }
    }
}
// !SECTION

/// Type representing each possible shape of a projective constraint on a higher-order metavariable
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProjShape {
    TupleWith(BTreeMap<usize, UVar>), // required associations of meta-variables at given indices of an uncertain tuple
    RecordWith(BTreeMap<Label, UVar>), // required associations of meta-variables at given fields of an uncertain record
    SeqOf(UVar),                       // simple sequence element-type projection
    OptOf(UVar),                       // simple Option param-type projection
}

impl ProjShape {
    pub fn new_tuple() -> Self {
        Self::TupleWith(BTreeMap::new())
    }

    pub fn new_record() -> Self {
        Self::RecordWith(BTreeMap::new())
    }

    pub fn seq_of(elem: UVar) -> Self {
        Self::SeqOf(elem)
    }

    pub fn opt_of(inner: UVar) -> Self {
        Self::OptOf(inner)
    }

    pub(super) fn as_tuple_mut(&mut self) -> &mut BTreeMap<usize, UVar> {
        match self {
            ProjShape::TupleWith(map) => map,
            other => panic!("called as_tuple_mut on non-tuple {other:?}"),
        }
    }

    pub(super) fn as_record_mut(&mut self) -> &mut BTreeMap<Label, UVar> {
        match self {
            ProjShape::RecordWith(map) => map,
            other => panic!("called as_record_mut on non-record {other:?}"),
        }
    }
}

mod __impls {
    use super::*;
    use std::borrow::{Borrow, BorrowMut};

    impl std::fmt::Display for Constraints {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Indefinite => write!(f, "∈ 𝕌"),
                Self::Variant(vm_id) => write!(f, "↦ {vm_id}"),
                Self::Invariant(c) => write!(f, "{c}"),
            }
        }
    }

    impl std::fmt::Display for Constraint {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Constraint::Equiv(ut) => write!(f, "= {ut:?}"),
                Constraint::Elem(bs) => write!(f, "∈ {bs}"),
                Constraint::NumTree(is) => write!(f, "∈ {is}"),
                Constraint::OrdKey => write!(f, "∈ OrdKey"),
                Constraint::Proj(ps) => match ps {
                    ProjShape::TupleWith(ts) => write!(
                        f,
                        "~ TupleGT{}(..)",
                        ts.last_key_value().map(|x| *x.0).unwrap_or(0)
                    ),
                    ProjShape::RecordWith(fs) => write!(f, "~ Record(..) (>={} fields)", fs.len()),
                    ProjShape::SeqOf(elv) => write!(f, "~ Seq({elv})"),
                    ProjShape::OptOf(parv) => write!(f, "~ Opt({parv})"),
                },
            }
        }
    }

    impl std::fmt::Display for UVar {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "?{}", self.0)
        }
    }

    #[cfg(any())]
    impl std::fmt::Display for TVar {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "#{}", self.0)
        }
    }

    impl std::fmt::Display for NVar {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "%{}", self.0)
        }
    }

    impl std::fmt::Display for VMId {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "${}", self.0)
        }
    }

    impl From<BaseType> for UType {
        fn from(value: BaseType) -> Self {
            Self::Base(value)
        }
    }

    impl From<BaseType> for Rc<UType> {
        fn from(value: BaseType) -> Self {
            Rc::new(UType::from(value))
        }
    }

    impl From<UVar> for UType {
        fn from(value: UVar) -> Self {
            Self::Var(value)
        }
    }

    impl From<UVar> for Rc<UType> {
        fn from(value: UVar) -> Self {
            Rc::new(UType::Var(value))
        }
    }

    #[cfg(any())]
    impl From<TVar> for Rc<UType> {
        fn from(value: TVar) -> Self {
            Rc::new(UType::TreeRoot(value))
        }
    }

    impl From<UVar> for usize {
        fn from(value: UVar) -> Self {
            value.0
        }
    }

    impl From<usize> for UVar {
        fn from(value: usize) -> Self {
            Self(value)
        }
    }

    impl AsRef<usize> for UVar {
        fn as_ref(&self) -> &usize {
            &self.0
        }
    }

    impl AsMut<usize> for UVar {
        fn as_mut(&mut self) -> &mut usize {
            &mut self.0
        }
    }

    impl Borrow<usize> for UVar {
        fn borrow(&self) -> &usize {
            &self.0
        }
    }

    impl BorrowMut<usize> for UVar {
        fn borrow_mut(&mut self) -> &mut usize {
            &mut self.0
        }
    }

    impl AsRef<usize> for VMId {
        fn as_ref(&self) -> &usize {
            &self.0
        }
    }
}
