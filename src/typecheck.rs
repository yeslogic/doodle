use std::{
    cell::{Cell, OnceCell},
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    rc::Rc,
};

use crate::valuetype::{BaseNumType, SeqBorrowHint, augmented::AugValueType};
use crate::{
    Arith, BaseType, DynFormat, Expr, Format, FormatModule, Label, Pattern, UnaryOp, ValueType,
    ViewExpr, ViewFormat,
};
use crate::{FixedReadKind, try_with};
use crate::{
    base_set::PrimIntSet,
    numeric::{
        MachineRep, NumRep,
        core::{BitWidth, Bounds as ZBounds, Expr as NExpr},
        elaborator::{IntType, PrimInt},
    },
};
use crate::{fixed::analyze_fixed_shape, util::ErrTrace as _};

pub mod base_set;
use base_set::{BaseSet, IntSet, UintSet};

pub(crate) mod error;
use error::{
    CrossLayerNumericError, InferenceError, Polarity, TCError, TCErrorKind, UnificationError,
};

pub(crate) mod inference;

/// Helper function for constructing a tuple of the form `(min(a, b), max(a, b))`.
///
/// Used primarily for case-analysis in aliasing logic.
#[inline(always)]
fn min_max<T: PartialOrd>(a: T, b: T) -> (T, T) {
    if a < b { (a, b) } else { (b, a) }
}

pub(crate) mod scope {
    use std::collections::BTreeSet;

    use super::UVar;
    use crate::{FormatModule, Label};

    #[derive(Debug, Clone, Copy, Default)]
    pub(crate) enum UScope<'a> {
        #[default]
        Empty,
        Multi(&'a UMultiScope<'a>),
        Single(USingleScope<'a>),
    }

    impl<'a> UScope<'a> {
        pub const fn new() -> Self {
            Self::Empty
        }

        pub(crate) fn get_uvar_by_name(&self, name: &str) -> Option<UVar> {
            match self {
                UScope::Empty => None,
                UScope::Multi(multi) => multi.get_uvar_by_name(name),
                UScope::Single(single) => single.get_uvar_by_name(name),
            }
        }
    }

    #[derive(Debug, Clone)]
    pub(crate) struct UMultiScope<'a> {
        pub(crate) parent: &'a UScope<'a>,
        pub(crate) entries: Vec<(Label, UVar)>,
    }

    impl<'a> UMultiScope<'a> {
        pub fn new(parent: &'a UScope<'a>) -> Self {
            Self {
                parent,
                entries: Vec::new(),
            }
        }

        pub fn with_capacity(parent: &'a UScope<'a>, capacity: usize) -> Self {
            Self {
                parent,
                entries: Vec::with_capacity(capacity),
            }
        }

        pub fn push(&mut self, name: Label, v: UVar) {
            self.entries.push((name, v));
        }

        pub(crate) fn get_uvar_by_name(&self, name: &str) -> Option<UVar> {
            for (n, v) in self.entries.iter().rev() {
                if n == name {
                    return Some(*v);
                }
            }
            self.parent.get_uvar_by_name(name)
        }
    }

    #[derive(Debug, Clone, Copy)]
    pub(crate) struct USingleScope<'a> {
        pub(crate) parent: &'a UScope<'a>,
        pub(crate) name: &'a str,
        pub(crate) uvar: UVar,
    }

    impl<'a> USingleScope<'a> {
        pub const fn new(parent: &'a UScope<'a>, name: &'a str, uvar: UVar) -> USingleScope<'a> {
            Self { parent, name, uvar }
        }

        pub(crate) fn get_uvar_by_name(&self, name: &str) -> Option<UVar> {
            if self.name == name {
                return Some(self.uvar);
            }
            self.parent.get_uvar_by_name(name)
        }
    }

    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) enum ViewScope<'a> {
        #[default]
        Empty,
        Single(ViewSingleScope<'a>),
        Multi(&'a ViewMultiScope<'a>),
    }

    impl<'a> ViewScope<'a> {
        pub const fn new() -> Self {
            Self::Empty
        }

        pub(crate) fn includes_name(&self, name: &str) -> bool {
            match self {
                ViewScope::Empty => false,
                ViewScope::Single(s) => s.includes_name(name),
                ViewScope::Multi(m) => m.includes_name(name),
            }
        }
    }

    #[derive(Debug, Clone)]
    pub(crate) struct ViewMultiScope<'a> {
        pub(crate) parent: &'a ViewScope<'a>,
        pub(crate) entries: BTreeSet<Label>,
    }

    impl<'a> ViewMultiScope<'a> {
        pub fn new(parent: &'a ViewScope<'a>) -> Self {
            Self {
                parent,
                entries: BTreeSet::new(),
            }
        }

        /// Records the presence of a view-kinded dep-format parameter in this scope.
        ///
        /// # Panics
        ///
        /// Will panic if the same identifier is added twice to the same local scope (but not if it is
        /// re-used across layers of scope).
        pub fn push_view(&mut self, name: Label) {
            // NOTE - we can technically avoid this clone, but not without reducing performance or having to over-engineer a bespoke solution
            let _name = name.clone();
            if !self.entries.insert(name) {
                unreachable!("duplicate parameter identifier in format view-params: {_name}");
            }
        }

        pub(crate) fn includes_name(&self, name: &str) -> bool {
            self.entries.contains(name) || self.parent.includes_name(name)
        }
    }

    #[derive(Debug, Clone, Copy)]
    pub(crate) struct ViewSingleScope<'a> {
        pub(crate) parent: &'a ViewScope<'a>,
        pub(crate) name: &'a str,
    }

    impl<'a> ViewSingleScope<'a> {
        pub const fn new(parent: &'a ViewScope<'a>, name: &'a str) -> ViewSingleScope<'a> {
            Self { parent, name }
        }

        pub(crate) fn includes_name(&self, name: &str) -> bool {
            self.name == name || self.parent.includes_name(name)
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum DynScope<'a> {
        Empty,
        Single(DynSingleScope<'a>),
    }

    impl<'a> DynScope<'a> {
        pub const fn new() -> Self {
            Self::Empty
        }

        pub(crate) fn get_dynf_var_by_name(&self, label: &str) -> Option<UVar> {
            match self {
                DynScope::Empty => None,
                DynScope::Single(single) => single.get_dynf_var_by_name(label),
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct DynSingleScope<'a> {
        pub(crate) parent: &'a DynScope<'a>,
        pub(crate) name: &'a str,
        pub(crate) dynf_var: UVar,
    }

    impl<'a> DynSingleScope<'a> {
        pub const fn new(parent: &'a DynScope<'a>, name: &'a str, dynf_var: UVar) -> Self {
            Self {
                parent,
                name,
                dynf_var,
            }
        }

        pub(crate) fn get_dynf_var_by_name(&self, label: &str) -> Option<UVar> {
            if label == self.name {
                Some(self.dynf_var)
            } else {
                self.parent.get_dynf_var_by_name(label)
            }
        }
    }

    #[derive(Clone, Copy, Debug)]
    pub(crate) struct Ctxt<'a> {
        pub(crate) module: &'a FormatModule,
        pub(crate) scope: &'a UScope<'a>,
        pub(crate) dyn_s: DynScope<'a>,
        pub(crate) views: ViewScope<'a>,
    }

    impl<'a> Ctxt<'a> {
        pub const fn new(module: &'a FormatModule, scope: &'a UScope<'a>) -> Self {
            Self {
                module,
                scope,
                dyn_s: DynScope::new(),
                views: ViewScope::new(),
            }
        }
        /// Returns a copy of `self` with the given `UScope` instead of `self.scope`.
        pub(crate) fn with_scope(&'a self, scope: &'a UScope<'a>) -> Ctxt<'a> {
            Self {
                module: self.module,
                dyn_s: self.dyn_s,
                views: self.views,
                scope,
            }
        }

        pub(crate) fn with_view_binding(&'a self, name: &'a str) -> Ctxt<'a> {
            Self {
                module: self.module,
                dyn_s: self.dyn_s,
                scope: self.scope,
                views: ViewScope::Single(ViewSingleScope::new(&self.views, name)),
            }
        }

        pub(crate) fn with_view_bindings(&'a self, views: &'a ViewMultiScope<'a>) -> Ctxt<'a> {
            Self {
                module: self.module,
                dyn_s: self.dyn_s,
                views: ViewScope::Multi(views),
                scope: self.scope,
            }
        }

        pub(crate) fn with_dyn_binding(&'a self, name: &'a str, dynf_var: UVar) -> Ctxt<'a> {
            Self {
                module: self.module,
                dyn_s: DynScope::Single(DynSingleScope::new(&self.dyn_s, name, dynf_var)),
                scope: self.scope,
                views: self.views.clone(),
            }
        }
    }
}
use scope::{Ctxt, UMultiScope, UScope, USingleScope, ViewMultiScope};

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
enum Alias {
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
    fn add_forward_ref(&mut self, tgt: usize) {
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
    fn set_backref(&mut self, tgt: usize) -> Alias {
        std::mem::replace(self, Alias::BackRef(tgt))
    }

    /// Returns an iterator over the set of forward-references if `self` is [`Alias::Canonical`], or an empty iterator otherwise.
    fn iter_fwd_refs<'a>(&'a self) -> Box<dyn Iterator<Item = usize> + 'a> {
        match self {
            Alias::Ground | Alias::BackRef(_) => Box::new(std::iter::empty()),
            Alias::Canonical(fwd_refs) => Box::new(fwd_refs.iter().copied()),
        }
    }

    /// Returns `true` iff `self` is [`Alias::Canonical`] and contains the specified forward-reference.
    fn contains_fwd_ref(&self, tgt: usize) -> bool {
        match self {
            Alias::Ground | Alias::BackRef(_) => false,
            Alias::Canonical(fwd_refs) => fwd_refs.contains(&tgt),
        }
    }
}
// !SECTION

// SECTION - VarMapMap definition and impls
/// Association table between the label for a branch-variant and the type of its contents
type VarMap = HashMap<Label, Rc<UType>>;

/// Bookkeeping structure that stores the association tables for each union-kinded metavariable constraint (as the underlying value of a VMId),
/// as well as keeping track of the next VMId to use if a novel union-kinded constraint is encountered
///
/// During type unification, co-aliased meta-variables that start out with distinct constraint VMIds will be merged, along with the
/// corresponding VarMaps in question (provided unification is non-conflicting), pruning the entry for one of the two key VMIds.
#[derive(Debug)]
struct VarMapMap {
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
pub struct VMId(usize);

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

    fn as_tuple_mut(&mut self) -> &mut BTreeMap<usize, UVar> {
        match self {
            ProjShape::TupleWith(map) => map,
            other => panic!("called as_tuple_mut on non-tuple {other:?}"),
        }
    }

    fn as_record_mut(&mut self) -> &mut BTreeMap<Label, UVar> {
        match self {
            ProjShape::RecordWith(map) => map,
            other => panic!("called as_record_mut on non-record {other:?}"),
        }
    }
}

/// Mutably updated state-engine for performing complete type-inference on a top-level `Format`.
#[derive(Debug)]
pub struct TypeChecker {
    // TODO - implement segmented store to keep dep-format solving from interfering with proper sequencing
    /// Stores, at each index `ix`, the incrementally refined constraints on the types that are valid assignments to meta-variable `?ix`
    constraints: Vec<Constraints>,
    /// Stores, at each index `ix`, the set of unique meta-variables that are aliased to meta-variable `?ix` (excluding `?ix` itself)
    aliases: Vec<Alias>,
    /// Associations between VMId in meta-variable constraints and the incrementally refined VarMap for the union-type it corresponds to
    varmaps: VarMapMap,
    /// Association between ItemVar/FormatRef levels in the FormatModule and the UVar they are mapped to
    level_vars: HashMap<usize, UVar>,
    /// Memoized void-judgements (see [`TypeChecker::is_empty_var`]), indexed by canonical `UVar`.
    ///
    /// Initialized on the first void-query, which (like every other `expand_*`/`reify*` call) is only made after
    /// inference over the full module has completed. No upkeep is performed by the `infer_*`/`unify_*` methods,
    /// so any mutation of the meta-context after the first query would leave this table stale.
    void_table: OnceCell<Vec<Cell<VoidState>>>,
    /// Whether the occurs-check requires every recursive cycle to pass through a nominal type
    /// (see [`TypeChecker::occurs`]). `true` except in [`TypeChecker::solve_batch_types`]: the
    /// interpreter represents an anonymous recursive value without difficulty, so only codegen
    /// needs the stricter rule.
    nominal_cycles_only: bool,
    /// Type annotations of the form [`ValueType::Rec(level)`](ValueType::Rec) whose `level` had
    /// no variable yet (in `level_vars`) when the annotation was unified, as `(var, level)`.
    ///
    /// The `Expr`-level inference that meets most annotations has no access to the module, so
    /// these are resolved by [`Self::resolve_pending_recs`], from the entry points that do.
    pending_recs: Vec<(UVar, usize)>,
    /// Operands of numeric casts whose representation was not yet known when the cast was
    /// inferred, with the cast's output representation, as `(operand, rep)`.
    ///
    /// A cast says nothing about its operand's representation, but an operand that nothing else
    /// determines (such as an `Auto` constant) needs one, and takes the cast's. That can only be
    /// decided once inference is otherwise done, by [`Self::apply_cast_defaults`]: pinning the
    /// operand when the cast is inferred would also pin a variable whose type is merely not yet
    /// known (such as a lambda parameter), and conflict with the type it has.
    pending_cast_defaults: Vec<(UVar, NumRep)>,
    // /// Scaffolding for compartmentalized external type inference in the arithmetic extension grammar
    // sub_extension: EmbeddedResolver,
}

/// Context for converting a recursive batch's solved types into registration's `ValueType`s (see
/// [`TypeChecker::solve_batch_types`]).
struct LegacyCtxt<'a> {
    module: &'a FormatModule,
    /// Levels of the batch being registered
    batch: std::ops::Range<usize>,
    /// The level(s) each canonical level-variable was allocated for
    level_of: HashMap<UVar, Vec<usize>>,
}

// SECTION - Construction and instantiation in the meta-context
impl TypeChecker {
    /// Constructs a typechecker with initially 0 meta-variables.
    pub fn new() -> Self {
        Self {
            constraints: Vec::new(),
            aliases: Vec::new(),
            varmaps: VarMapMap::new(),
            level_vars: HashMap::new(),
            void_table: OnceCell::new(),
            nominal_cycles_only: true,
            pending_recs: Vec::new(),
            pending_cast_defaults: Vec::new(),
            // sub_extension: EmbeddedResolver::new(),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    /// Returns the number of individual `UVar`s in the meta-context of `self`.
    ///
    /// May panic in debug builds if, for any reason, the internal state has diverged
    /// (i.e. different numbers of aliases and constraints).
    pub fn size(&self) -> usize {
        if cfg!(debug_assertions) {
            self.check_uvar_sanity();
        }
        self.constraints.len()
    }

    /// Instantiates a new [`VarMap`] object in the typechecker meta-context and returns an identifier pointing to it.
    fn init_varmap(&mut self) -> VMId {
        self.varmaps.get_new_id()
    }

    /// Instantiates a new UVar and immediately equates it with a specified UType
    ///
    /// Useful primarily for preserving traversal-order requirements for down-the-line association with
    /// otherwise untyped Format-tree nodes
    ///
    /// This should never return `Err(_)` unless something catastrophic has happened, or it was called
    /// with an improper `UType` (e.g. one that references an out-of-range UVar at the time it was constructed)
    fn init_var_simple(&mut self, typ: UType) -> TCResult<(UVar, Rc<UType>)> {
        let newvar = self.get_new_uvar();
        let rc = Rc::new(typ);
        let constr = Constraint::Equiv(rc.clone());
        self.unify_var_constraint(newvar, constr)?;
        Ok((newvar, rc))
    }

    /// Instantiates a new UVar with no known constraints or aliases, returning it by-value
    fn get_new_uvar(&mut self) -> UVar {
        let ret = UVar(self.constraints.len());
        self.constraints.push(Constraints::new());
        self.aliases.push(Alias::new());
        ret
    }

    /// Same as [`get_new_uvar`](Self::get_new_uvar), but additionally informs the initial constraints to indicate that the type
    /// must be numeric
    fn get_new_uvar_numtree(&mut self) -> UVar {
        let var = self.get_new_uvar();
        let constr = Constraint::NumTree(IntSet::ZAny);
        self.unify_var_constraint(var, constr).unwrap();
        var
    }

    fn infer_var_scope_pattern(
        &mut self,
        pat: &Pattern,
        scope: &mut UMultiScope<'_>,
    ) -> TCResult<UVar> {
        match pat {
            Pattern::Binding(name) => {
                let var = self.get_new_uvar();
                scope.push(name.clone(), var);
                Ok(var)
            }
            Pattern::Wildcard => {
                let var = self.get_new_uvar();
                Ok(var)
            }
            Pattern::Bool(_) => {
                let var = self.init_var_simple(UType::Base(BaseType::Bool))?.0;
                Ok(var)
            }
            Pattern::U8(_) => {
                let var = self.init_var_simple(UType::Base(BaseType::U8))?.0;
                Ok(var)
            }
            Pattern::U16(_) => {
                let var = self.init_var_simple(UType::Base(BaseType::U16))?.0;
                Ok(var)
            }
            Pattern::U32(_) => {
                let var = self.init_var_simple(UType::Base(BaseType::U32))?.0;
                Ok(var)
            }
            Pattern::U64(_) => {
                let var = self.init_var_simple(UType::Base(BaseType::U64))?.0;
                Ok(var)
            }
            Pattern::Int(bounds) => {
                let var = self.get_new_uvar();
                let width = bounds.min_required_width();
                self.unify_var_baseset(var, BaseSet::U(UintSet::at_least(width)))?;
                Ok(var)
            }
            Pattern::ZConst(n) => {
                let var = self.get_new_uvar();
                let c = inference::Constraint::Encompasses(ZBounds::singleton(n.clone()));
                let mut iset = PrimIntSet::ANY;
                for p in crate::numeric::elaborator::PRIM_INTS {
                    if c.is_satisfied_by(IntType::Prim(p)) == Some(false) {
                        iset.remove(p);
                    }
                }
                self.unify_var_intset(var, IntSet::Z(iset))?;
                Ok(var)
            }
            Pattern::ZRange(bounds) => {
                let var = self.get_new_uvar();
                let c = inference::Constraint::Encompasses(bounds.clone());
                let mut iset = PrimIntSet::ANY;
                for p in crate::numeric::elaborator::PRIM_INTS {
                    if c.is_satisfied_by(IntType::Prim(p)) == Some(false) {
                        iset.remove(p);
                    }
                }
                self.unify_var_intset(var, IntSet::Z(iset))?;
                Ok(var)
            }
            Pattern::Char(_) => {
                let var = self.init_var_simple(UType::Base(BaseType::Char))?.0;
                Ok(var)
            }
            Pattern::Tuple(pats) => {
                let tuple_var = self.get_new_uvar();
                let mut elem_vars = Vec::with_capacity(pats.len());
                for p in pats.iter() {
                    let pvar = self.infer_var_scope_pattern(p, scope)?;
                    elem_vars.push(Rc::new(UType::Var(pvar)));
                }
                self.unify_var_utype(tuple_var, Rc::new(UType::Tuple(elem_vars)))?;
                Ok(tuple_var)
            }
            Pattern::Variant(vname, inner) => {
                let newvar = self.get_new_uvar();
                let inner_var = self.infer_var_scope_pattern(inner.as_ref(), scope)?;
                self.add_uvar_variant(newvar, vname.clone(), Rc::new(UType::Var(inner_var)))?;
                Ok(newvar)
            }
            Pattern::Seq(elts) => {
                let seq_uvar = self.get_new_uvar();
                let elem_uvar = self.get_new_uvar();
                for elt in elts.iter() {
                    let elt_uvar = self.infer_var_scope_pattern(elt, scope)?;
                    self.unify_var_pair(elem_uvar, elt_uvar)?;
                }
                self.unify_var_utype(
                    seq_uvar,
                    Rc::new(UType::seq(Rc::new(UType::Var(elem_uvar)))),
                )?;
                Ok(seq_uvar)
            }
            Pattern::Option(opt) => {
                let outer_var = self.get_new_uvar();
                let inner_var = if let Some(inner) = opt.as_ref() {
                    self.infer_var_scope_pattern(inner, scope)?
                } else {
                    self.get_new_uvar()
                };
                self.unify_var_utype(
                    outer_var,
                    Rc::new(UType::Option(Rc::new(UType::Var(inner_var)))),
                )?;
                Ok(outer_var)
            }
        }
    }

    fn unify_utype_format_match_case(
        &mut self,
        head_t: Rc<UType>,
        pat: &Pattern,
        rhs_var: UVar,
        rhs_format: &Format,
        ctxt: Ctxt<'_>,
    ) -> TCResult<()> {
        let mut child = UMultiScope::new(ctxt.scope);
        let pvar = self.infer_var_scope_pattern(pat, &mut child)?;
        let tmp = child.clone();
        let new_scope = UScope::Multi(&tmp);
        let new_ctxt = ctxt.with_scope(&new_scope);
        let local_rhs_var = self.infer_var_format(rhs_format, new_ctxt)?;
        let _tmp = (
            "unify_utype_format_match_case",
            pvar,
            format!("{:?}", head_t),
        );
        try_with!( self.unify_var_utype(pvar, head_t) => _tmp );
        self.unify_var_pair(rhs_var, local_rhs_var)?;
        Ok(())
    }

    fn unify_utype_expr_match_case<'a>(
        &mut self,
        head_t: Rc<UType>,
        pat: &Pattern,
        rhs_var: UVar,
        rhs_expr: &Expr,
        scope: &'a UScope<'a>,
    ) -> TCResult<()> {
        let mut child = UMultiScope::new(scope);
        let pvar = self.infer_var_scope_pattern(pat, &mut child)?;
        let tmp = child.clone();
        let new_scope = UScope::Multi(&tmp);
        let local_rhs_var = self.infer_var_expr(rhs_expr, &new_scope)?;
        let _tmp = ("unify_utype_expr_match_case", pvar, format!("{:?}", head_t));
        try_with!(self.unify_var_utype(pvar, head_t) => _tmp);
        self.unify_var_pair(rhs_var, local_rhs_var)?;
        Ok(())
    }

    /// Converts a `UType` to Weak Head-Normal Form `VType` by unchaining as many meta-variables as required, after performing
    /// a sanity check to eliminate potential infinite types from consideration.
    ///
    /// Will avoid panicking at all costs, even if it requires returning a non-WHNF variable.
    ///
    /// # Panics
    ///
    /// Will only ever panic if `t` is an infinite type.
    fn to_whnf_vtype(&self, t: Rc<UType>) -> VType {
        assert!(!self.is_infinite_type(t.clone()));
        match t.as_ref() {
            UType::Var(v) => {
                let v0 = self.get_canonical_uvar(*v);
                match &self.constraints[v0.0] {
                    Constraints::Invariant(Constraint::Equiv(ut)) => self.to_whnf_vtype(ut.clone()),
                    Constraints::Invariant(Constraint::Elem(bs)) => VType::Base(*bs),
                    Constraints::Invariant(Constraint::OrdKey) => VType::Base(BaseSet::UAny),
                    Constraints::Invariant(Constraint::Proj(ps)) => self.proj_shape_to_vtype(ps),
                    Constraints::Invariant(Constraint::NumTree(is)) => VType::Int(*is),
                    Constraints::Variant(vmid) => VType::IndefiniteUnion(*vmid),
                    Constraints::Indefinite => VType::Abstract(v0.into()),
                }
            }
            _ => VType::Abstract(t),
        }
    }

    fn unify_var_valuetype_union<'a>(
        &mut self,
        var: UVar,
        branches: impl IntoIterator<Item = (&'a Label, &'a ValueType)> + 'a,
    ) -> TCResult<()> {
        for (lbl, branch_vt) in branches.into_iter() {
            let ut = if let Some(ut) = UType::from_valuetype(branch_vt) {
                Rc::new(ut)
            } else {
                let branch_var = self.get_new_uvar();
                self.unify_var_valuetype(branch_var, branch_vt)?;
                branch_var.into()
            };
            self.add_uvar_variant(var, lbl.clone(), ut)?;
        }
        Ok(())
    }

    /// `placeholder`, if supplied, is reused as the level's cache entry while its body is being
    /// recursively inferred, rather than allocating a fresh `UVar` for that purpose - the latter
    /// would desynchronize `Elaborator`'s lockstep index-counting (`Elaborator::next_index`),
    /// which assumes exactly as many `UVar`s are allocated here as indices it increments while
    /// walking the same format, with no allowance for additional unaccounted-for allocations.
    /// Callers that already have such a `UVar` on hand (i.e. `Format::ItemVar`'s own `newvar`)
    /// should supply it; the fallback allocation path is for callers that run no `Elaborator`
    /// afterwards (i.e. [`TypeChecker::solve_batch_types`]).
    fn infer_var_format_level(
        &mut self,
        level: usize,
        ctxt: Ctxt<'_>,
        placeholder: Option<UVar>,
    ) -> TCResult<UVar> {
        if let Some(ret) = self.level_vars.get(&level) {
            return Ok(*ret);
        }
        // Reserve the level's cache entry *before* recursing into its own format body, so that a
        // self-reference reached during that recursion (which can only ever occur inside a
        // `Format::Phantom`, the one place `ItemVar` may validly name its own not-yet-resolved
        // level) resolves to this placeholder instead of re-entering this same call and
        // recursing without bound. Once the real result is known, it is unified with the
        // placeholder, so anything that observed the placeholder in the meantime ends up
        // equated with the real type regardless.
        let placeholder = placeholder.unwrap_or_else(|| self.get_new_uvar());
        self.level_vars.insert(level, placeholder);
        let ret = self.infer_var_format(ctxt.module.get_format(level), ctxt)?;
        self.unify_var_pair(placeholder, ret)?;
        // A self-reference in the body closes its cycle only here, through a var-var
        // unification, which (unlike `unify_utype`'s `Var`-vs-shape cases) runs no occurs-check.
        self.occurs(placeholder)?;
        Ok(placeholder)
    }

    fn infer_var_view_format(
        &mut self,
        view_format: &ViewFormat,
        ctxt: Ctxt<'_>,
    ) -> TCResult<UVar> {
        match view_format {
            ViewFormat::CaptureBytes(len) => {
                let newvar = self.get_new_uvar();
                let len_var = self.infer_var_expr(len, ctxt.scope)?;
                self.unify_var_baseset(len_var, BaseSet::UAny)?;
                // REVIEW - should we have a special UType for captured View-window reads?
                self.unify_var_utype(
                    newvar,
                    Rc::new(UType::seq_view(Rc::new(UType::Base(BaseType::U8)))),
                )?;
                Ok(newvar)
            }
            ViewFormat::ReadArray(len, kind) => {
                let newvar = self.get_new_uvar();
                let len_var = self.infer_var_expr(len, ctxt.scope)?;
                self.unify_var_baseset(len_var, BaseSet::U(UintSet::ANY))?;
                let elem_t = match kind {
                    FixedReadKind::Base(kind) => Rc::new(match BaseNumType::from(*kind) {
                        BaseNumType::Unsigned(bt) => UType::Base(bt),
                        BaseNumType::Signed(sit) => UType::Int(IntType::from(sit)),
                    }),
                    FixedReadKind::FixedFormat(format_ref) => {
                        let level = format_ref.get_level();
                        let format = ctxt.module.get_format(level);
                        // Validate that `format` is eligible to be read via a strided
                        // `ReadArray` -- i.e. that it is fixed-size and composed entirely of
                        // primitive base-kind fields. This is a precondition enforced on
                        // construction (mirroring `Format::to_record_format`'s `.unwrap()`),
                        // not a recoverable `TCError`, since it can only be violated by
                        // constructing a `FixedReadKind::FixedFormat` around an ineligible
                        // `FormatRef` directly (`helper::read_array` cannot check this itself,
                        // as it has no `&FormatModule` access).
                        analyze_fixed_shape(ctxt.module, *format_ref).unwrap_or_else(|e| {
                            panic!(
                                "format `{}` is not eligible for FixedFormat ReadArray: {e}",
                                ctxt.module.get_name(level),
                            )
                        });
                        // The level-var already reflects the (regular, non-fixed-size-aware)
                        // value-type of the referenced format, exactly as `Format::ItemVar`
                        // computes it -- reuse it rather than re-deriving from `ValueType`.
                        //
                        // Unlike `Format::ItemVar`, this bypasses `infer_var_format_level`'s
                        // self-reference guard entirely rather than threading a `UVar` through
                        // its `placeholder` parameter: the `analyze_fixed_shape` call above
                        // already proves `level`'s body is a flat record of primitive base-kind
                        // fields with no `Format::ItemVar`/`Format::Phantom` anywhere inside it,
                        // so it can never recurse into itself (or into anything else still being
                        // inferred further up the call stack) and the guard has nothing to do.
                        // Reserving a placeholder anyway would allocate an extra `UVar` with no
                        // matching `next_index` increment on the `Elaborator` side -- its mirror-
                        // image `elaborate_kind` FixedFormat arm reserves no index of its own,
                        // only whatever `level`'s own body-walk costs -- desynchronizing the
                        // lockstep invariant `infer_var_format_level`'s doc comment describes.
                        let level_var = if let Some(v) = self.level_vars.get(&level) {
                            *v
                        } else {
                            let ret = self.infer_var_format(format, ctxt)?;
                            self.level_vars.insert(level, ret);
                            ret
                        };
                        Rc::new(UType::Var(level_var))
                    }
                };
                // REVIEW - should we have a special UType for captured View-window reads?
                self.unify_var_utype(
                    newvar,
                    // REVIEW - how do we distinguish CaptureBytes (seq_view ~> &'a [u8]) from ReadArray (seq_view ~> ReadArray<'a, K>)?
                    Rc::new(UType::seq_array(elem_t)),
                )?;
                Ok(newvar)
            }
            ViewFormat::ReifyView => {
                let (newvar, _) = self.init_var_simple(UType::ViewObj)?;
                Ok(newvar)
            }
        }
    }

    fn infer_var_dyn_format(&mut self, dynf: &DynFormat, ctxt: Ctxt<'_>) -> TCResult<UVar> {
        match dynf {
            DynFormat::Huffman(code_lengths, opt_values_expr) => {
                let newvar = self.get_new_uvar();
                let codes_var = self.infer_var_expr(code_lengths, ctxt.scope)?;
                let code_var = self.get_new_uvar();

                // unify on expected type of Seq<u8> | Seq<u16>
                self.unify_var_proj_elem(codes_var, code_var)?;
                self.unify_var_constraint(code_var, Constraint::Elem(BaseSet::U(UintSet::SHORT8)))?;

                if let Some(values_expr) = opt_values_expr {
                    let values_var = self.infer_var_expr(values_expr, ctxt.scope)?;
                    let value_var = self.get_new_uvar();

                    self.unify_var_proj_elem(values_var, value_var)?;
                    self.unify_var_constraint(
                        value_var,
                        Constraint::Elem(BaseSet::U(UintSet::SHORT8)),
                    )?;
                }

                self.unify_var_constraint(
                    newvar,
                    Constraint::Elem(BaseSet::U(UintSet::any_default(BitWidth::Bits16))),
                )?;
                Ok(newvar)
            }
        }
    }

    fn traverse_view_expr(&mut self, view: &ViewExpr, ctxt: Ctxt<'_>) -> TCResult<()> {
        match view {
            ViewExpr::Var(ident) => {
                if ctxt.views.includes_name(ident) {
                    Ok(())
                } else {
                    Err(TCError::from(TCErrorKind::MissingView(ident.clone())))
                }
            }
            ViewExpr::Offset(base, offs) => {
                self.traverse_view_expr(base.as_ref(), ctxt)?;
                let v_offs = self.infer_var_expr(offs, ctxt.scope)?;
                self.unify_var_baseset(v_offs, BaseSet::UAny)?;
                Ok(())
            }
        }
    }

    /// Attempts to coerce `prim` to a member of `bs` and returns a constraint `c` if successful, or an error otherwise.
    fn unify_primint_baseset(prim: PrimInt, bs: BaseSet) -> TCResult<Constraint> {
        if bs.is_empty() {
            return Err(CrossLayerNumericError::EmptyBase.into());
        }

        let ps = IntSet::try_from_base_set(bs)?;
        if !ps.contains(prim) {
            return Err(CrossLayerNumericError::PrimNotInBaseSet(prim, bs).into());
        } else {
            Ok(Constraint::NumTree(IntSet::Single(prim)))
        }
    }
}
// !SECTION

// SECTION - checks and maintenance of invariants of the meta-context
impl TypeChecker {
    /// Performs a runtime assertion that the number of known UVars is agreed upon by all fields that track
    /// their expected properties.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn check_uvar_sanity(&self) {
        assert_eq!(self.constraints.len(), self.aliases.len());
    }

    #[cfg(any())]
    /// Given a `TVar` `tree_v` representing a numeric tree, and the set of `UVar`s that the associated
    /// numeric-tree depends on, determines whether the dependency-graph is non-cyclic, and therefore soluble.
    ///
    /// A cycle is formed whenever a num-tree transitively depends on its own root-type.
    pub fn is_non_cyclic(&self, tree_v: TVar, deps: &BTreeSet<UVar>) -> bool {
        if deps.is_empty() {
            true
        } else {
            let mut graph = DepGraph::new(tree_v);
            let path = DepPath::new();
            self.tree_occurs(tree_v, deps, &mut graph, path).is_ok()
        }
    }

    #[cfg(any())]
    /// Helper for [`TypeChecker::is_non_cyclic`].
    ///
    /// Searches the constraints over a set of `UVar`s to find any implied dependencies on `tree_v`,
    /// or on any secondary trees within `trees`.
    fn tree_occurs(
        &self,
        tree_var: TVar,
        deps: &BTreeSet<UVar>,
        graph: &mut DepGraph,
        path: DepPath,
    ) -> TCResult<()> {
        for v in deps.iter() {
            let v = self.get_canonical_uvar(*v);
            let mut local = path.clone();
            local.push_link((tree_var, v));
            self.check_cycle_in_constraints(v, graph, local, &self.constraints[v.0])?;
        }
        Ok(())
    }

    #[cfg(any())]
    fn check_cycle_in_constraints(
        &self,
        v: UVar,
        graph: &mut DepGraph,
        path: DepPath,
        constraints: &Constraints,
    ) -> TCResult<()> {
        match constraints {
            Constraints::Indefinite => Ok(()),
            Constraints::Variant(_v) => unreachable!(
                "tree-var {} should not depend on variant constraints ({_v})",
                path.deepest_tree(graph.origin)
            ),
            Constraints::Invariant(c) => match c {
                Constraint::Equiv(utype) => self.check_cycle_in(v, graph, path, utype),
                Constraint::Elem(..) => Ok(()),
                Constraint::Proj(_proj) => unreachable!(
                    "tree-var {} should not depend on projective constraint ({_proj:?})",
                    path.deepest_tree(graph.origin)
                ),
            },
        }
    }

    #[cfg(any())]
    fn check_cycle_in(
        &self,
        v: UVar,
        graph: &mut DepGraph,
        path: DepPath,
        t: impl AsRef<UType>,
    ) -> TCResult<()> {
        match t.as_ref() {
            UType::Hole | UType::Empty | UType::Base(_) => Ok(()),
            UType::TreeRoot(tree) => {
                let is_new = graph.add_path(*tree, path.clone())?;
                if is_new {
                    let deps = self.sub_extension.get_dependencies(*tree);
                    self.tree_occurs(*tree, deps, graph, path)
                } else {
                    Ok(())
                }
            }
            &UType::Var(v1) => {
                unreachable!("alias-equivalence {v}={v1} found while checking for cycles");
            }
            UType::ViewObj
            | UType::Tuple(..)
            | UType::Record(..)
            | UType::Seq(..)
            | UType::Option(..)
            | UType::PhantomData(..) => {
                unreachable!(
                    "tree-var {} should not depend on non-numeric type ({:?})",
                    path.deepest_tree(graph.origin),
                    t.as_ref()
                );
            }
        }
    }

    /// Returns `true` if `t` describes an infinite type, considering
    /// tautologies only in recursive calls
    ///
    /// Does not bother to check any variables other than v while traversing
    /// `t`, as those should be ruled out by a theoretical inductive hypothesis
    pub fn is_infinite_type(&self, t: Rc<UType>) -> bool {
        match t.as_ref() {
            UType::Empty | UType::Base(..) => false,
            UType::Var(v) => self.occurs(*v).is_err(),
            _ => t.iter_embeds().any(|sub_t| self.is_infinite_type(sub_t)),
        }
    }

    /// Performs an occurs-check for early detection of infinite types.
    ///
    /// A self-reference is representable in generated Rust code only if the cycle passes through
    /// a nominal type - a `Record` (generated struct) or a union arm (generated enum) - at which
    /// codegen can close it with a `Box`. A cycle through only `Tuple`/`Seq`/`Option` positions
    /// would need a recursive type alias (e.g. `type X = (u8, Option<Box<X>>)`, or even
    /// `type X = Vec<X>`), which Rust does not allow, so it is reported as an infinite type. With
    /// `nominal_cycles_only` unset, `Tuple`/`Seq`/`Option` positions count as indirection too, and
    /// only a cycle with no intervening type constructor at all is rejected. See
    /// [`Self::occurs_in`]/[`Self::occurs_in_constraints`] for where indirection is tracked.
    pub fn occurs(&self, v: UVar) -> TCResult<()> {
        self.occurs_in_constraints(v, &self.constraints[v.0], false, &mut HashSet::new())
    }

    /// The `indirected` flag for the contents of a `Tuple`/`Seq`/`Option` position reached with
    /// `indirected` (see [`Self::occurs`]).
    fn anon_indirected(&self, indirected: bool) -> bool {
        indirected || !self.nominal_cycles_only
    }

    /// Low-level helper for [`TypeChecker::occurs`] for recursive, possibly iterative occurs-checks within a
    /// [`Constraints`] object that was encountered during the expansion of the original UVar association.
    ///
    /// `indirected` is `true` once the walk (since the check for `v` began) has crossed a
    /// nominal boundary - a `Record` position (tracked in [`Self::occurs_in`] and via
    /// `ProjShape::RecordWith`) or a `Constraints::Variant`'s labeled union-arm (tracked here). It
    /// is threaded through unchanged across `Tuple`/`Seq`/`Option` positions (anonymous types,
    /// which give a cycle nothing to be named through; see [`Self::anon_indirected`]) and across a
    /// plain `Constraint::Equiv` (direct type equivalence, not an embedding, same as
    /// `Var`-forwarding). `visited` is keyed by `(canonical constraint index, indirected)` and
    /// threaded through the whole walk without resetting at indirection
    /// boundaries, so a legitimate, already-indirected cycle reached while searching for `v` can't
    /// loop forever (this only becomes reachable at all once this generalization allows an
    /// indirected cycle to be constructed in the first place - previously `occurs_in`'s blanket
    /// rejection of every self-alias meant no such cycle, other than the separately-exempted
    /// `PhantomData` case below, could ever exist).
    fn occurs_in_constraints(
        &self,
        v: UVar,
        cs: &Constraints,
        indirected: bool,
        visited: &mut HashSet<(UVar, bool)>,
    ) -> TCResult<()> {
        match cs {
            Constraints::Indefinite => Ok(()),
            Constraints::Variant(vmid) => {
                let vm = self.varmaps.get_varmap(*vmid);
                for (_label, inner) in vm.iter() {
                    // A labeled union-arm is itself an indirection boundary - real doodle has no
                    // `UType::Union` variant; sum-type-ness lives here, in `Constraints`, not in
                    // `UType`'s own shape - so this is the "enum variant behind a tag" analog of
                    // `UType::Record` below, not a plain forwarding step.
                    self.occurs_in(v, inner.clone(), true, visited)?;
                }
                Ok(())
            }
            Constraints::Invariant(c) => match c {
                Constraint::Elem(_) | Constraint::NumTree(_) | Constraint::OrdKey => Ok(()),
                // Direct type-equivalence, not an embedding - carries `indirected` through
                // unchanged, same as plain `Var`-forwarding in `occurs_in` below.
                Constraint::Equiv(t) => self.occurs_in(v, t, indirected, visited),
                Constraint::Proj(p) => match p {
                    ProjShape::TupleWith(ix_vars) => {
                        let indirected = self.anon_indirected(indirected);
                        for (_ix, var) in ix_vars.iter() {
                            self.occurs_in(v, Rc::<UType>::from(*var), indirected, visited)?;
                        }
                        Ok(())
                    }
                    ProjShape::RecordWith(fld_vars) => {
                        for (_lbl, var) in fld_vars.iter() {
                            self.occurs_in(v, Rc::<UType>::from(*var), true, visited)?;
                        }
                        Ok(())
                    }
                    ProjShape::SeqOf(elem_v) => {
                        let indirected = self.anon_indirected(indirected);
                        self.occurs_in(v, Rc::<UType>::from(*elem_v), indirected, visited)
                    }
                    ProjShape::OptOf(param_v) => {
                        let indirected = self.anon_indirected(indirected);
                        self.occurs_in(v, Rc::<UType>::from(*param_v), indirected, visited)
                    }
                },
            },
        }
    }

    /// Performs an 'occurs-check' that determines if a variable `v` occurs in a [`UType`] `t`, used
    /// for detecting infinite types. See [`Self::occurs_in_constraints`]'s docs for `indirected`
    /// and `visited`'s roles.
    fn occurs_in(
        &self,
        v: UVar,
        t: impl AsRef<UType>,
        indirected: bool,
        visited: &mut HashSet<(UVar, bool)>,
    ) -> TCResult<()> {
        match t.as_ref() {
            UType::Hole | UType::Empty | UType::ViewObj | UType::Int(..) | UType::Base(_) => Ok(()),
            &UType::Var(v1) => {
                if self.is_aliased(v, v1) {
                    if indirected {
                        Ok(())
                    } else {
                        Err(TCErrorKind::InfiniteType(v, self.constraints[v.0].clone()).into())
                    }
                } else {
                    let c_ix = self.aliases[v1.0].as_backref().unwrap_or(v1.0);
                    if !visited.insert((UVar(c_ix), indirected)) {
                        return Ok(());
                    }
                    self.occurs_in_constraints(v, &self.constraints[c_ix], indirected, visited)
                }
            }
            UType::Tuple(ts) => {
                let indirected = self.anon_indirected(indirected);
                for t in ts.iter() {
                    self.occurs_in(v, t.clone(), indirected, visited)?;
                }
                Ok(())
            }
            UType::Record(fs) => {
                for (_lbl, t) in fs.iter() {
                    self.occurs_in(v, t.clone(), true, visited)?;
                }
                Ok(())
            }
            UType::Seq(inner, _) | UType::Option(inner) => {
                let indirected = self.anon_indirected(indirected);
                self.occurs_in(v, inner.clone(), indirected, visited)
            }
            // As in `UType::iter_embeds`: PhantomData is reference-only, so a self-reference
            // reached only through it (as with `Format::Phantom`/`define_format_phantom_rec`)
            // does not constitute an infinite type, and must not be walked into here - doing so
            // would recurse without bound around the same self-referential cycle that
            // `iter_embeds`/`is_infinite_type` already know to treat as opaque. Unlike the
            // `Record` case above, this is a blanket exemption rather than an indirection
            // boundary: `Format::Phantom` content is never actually decoded,
            // so its representability as a finite Rust type is moot, not merely satisfied.
            UType::PhantomData(..) => Ok(()),
        }
    }

    /// Attempts to add a new variant to the implied partial union-type of an existing metavariable.
    ///
    /// Returns `Ok(())` if successful.
    /// Returns `Err(e)` if unification with an identically named, pre-existing variant returned the unification error `e`.
    ///
    /// # Panics
    ///
    /// Will panic if called on a uix value (index stored within a UVar) corresponding to [`Constraints::Invariant`]
    /// constraints-object.
    fn add_uvar_variant(&mut self, v: UVar, cname: Label, inner: Rc<UType>) -> TCResult<()> {
        // find the canonical uvar
        let cv = self.get_canonical_uvar(v);

        // update the canonical uvar constraints
        let constraints = &self.constraints[cv.0];
        match constraints {
            Constraints::Indefinite => {
                let id = self.init_varmap();
                let vm = self.varmaps.as_inner_mut().entry(id.0).or_default();
                vm.insert(cname, inner);
                self.set_uvar_vmid(cv, id)?;
                // update all forward-references to point to the same varmap
                let fwd_refs = self.aliases[cv.0].iter_fwd_refs().collect::<Vec<usize>>();
                for ix in fwd_refs.into_iter() {
                    self.set_uvar_vmid(UVar(ix), id)?;
                }
                Ok(())
            }
            Constraints::Variant(vmid) => {
                let id = *vmid;
                let vm = self.varmaps.get_varmap(id);
                if let Some(prior) = vm.get(&cname) {
                    let updated = try_with!( self.unify_utype(prior.clone(), inner) => ("add_uvar_variant", v, cname) );
                    if updated.as_ref() != self.varmaps.get_varmap(id).get(&cname).unwrap().as_ref()
                    {
                        self.varmaps.get_varmap_mut(id).insert(cname, updated);
                    }
                } else {
                    self.varmaps.get_varmap_mut(*vmid).insert(cname, inner);
                }
                Ok(())
            }
            Constraints::Invariant(_) => {
                panic!("Cannot add constraint to invariant constraints object (index: {v})")
            }
        }
    }

    /// Attempt to establish a unification between an existing metavariable and a VarMap Identifier (VMId).
    ///
    /// Only meant to be called by [`TypeChecker::add_uvar_variant`] under the contition that `uvar` or its canonical alias is ascribed `Constraints::Indefinite`.
    fn set_uvar_vmid(&mut self, uvar: UVar, vmid: VMId) -> TCResult<()> {
        assert!(
            self.varmaps.as_inner().contains_key(&vmid.0),
            "set_uvar_vmid called on missing VMId {vmid}"
        );
        let constraints = &mut self.constraints[uvar.0];
        match constraints {
            Constraints::Variant(other) => {
                if other.0 == vmid.0 {
                    log::error!(
                        "uvar {uvar} already points to VMId {vmid}; soft error, may be upgrade to panic in future"
                    );
                    Ok(())
                } else {
                    unreachable!(
                        "uvar {uvar} already points to VMId {other}; cannot point to VMId {vmid}"
                    )
                }
            }
            Constraints::Invariant(orig) => Err(TCErrorKind::VarianceMismatch(
                uvar,
                vmid,
                self.varmaps.get_varmap(vmid).clone(),
                orig.clone(),
                Polarity::PriorVariant,
            )
            .into()),
            Constraints::Indefinite => {
                *constraints = Constraints::Variant(vmid);
                Ok(())
            }
        }
    }
}
// !SECTION

// SECTION - Pairwise unification steps
impl TypeChecker {
    /// Attempts to add a direct (non-Variant) constraint to an existing, possibly recently-created UVar
    ///
    /// Will panic if the UVar is pointing to a Variant Constraints structure and therefore cannot have
    /// any constraints added to it directly, but will not otherwise attempt to check for mutual satisfiability
    /// with other constraints on that variable, or any other it is aliased or equated to.
    fn unify_var_constraint(&mut self, uvar: UVar, constraint: Constraint) -> TCResult<Constraint> {
        let can_ix = self.get_canonical_uvar(uvar).0;

        match &self.constraints[can_ix] {
            Constraints::Indefinite => {
                let ret = constraint.clone();
                self.constraints[can_ix] = Constraints::Invariant(constraint);
                Ok(ret)
            }
            Constraints::Variant(vmid) => Err(TCErrorKind::VarianceMismatch(
                uvar,
                *vmid,
                self.varmaps.get_varmap(*vmid).clone(),
                constraint,
                Polarity::PriorInvariant,
            )
            .into()),
            Constraints::Invariant(prior) => {
                let c1 = prior.clone();
                if c1 == constraint {
                    return Ok(c1);
                }
                let _tmp = (
                    "unify_var_constraint@Invariant",
                    format!("{uvar} {prior}"),
                    format!("{uvar} {constraint}"),
                );
                let ret = try_with!( self.unify_constraint_pair(c1, constraint) => _tmp );
                self.constraints[can_ix] = Constraints::Invariant(ret.clone());
                Ok(ret)
            }
        }
    }

    /// Unifies according to `?i ~ Tuple(..., ?j, ...?)`, with `tuple_var` on the lhs and `ix_var` on the rhs
    /// of the metavariable equation, with `ix_var` occurring at index `ix` of the tuple being projected.
    fn unify_var_proj_index(&mut self, tuple_var: UVar, ix: usize, ix_var: UVar) -> TCResult<()> {
        let can_v = self.get_canonical_uvar(tuple_var);
        // A vacuous constraint (`Equiv` of `Hole` or `Empty`, the type of `Format::Fail`) is
        // equivalent to `Indefinite` (as in `transfer_constraints`), and is solved as one
        if let Constraints::Invariant(c) = &self.constraints[can_v.0]
            && c.is_vacuous()
        {
            self.constraints[can_v.0] = Constraints::Indefinite;
        }
        match &mut self.constraints[can_v.0] {
            Constraints::Indefinite => {
                let mut proj = ProjShape::new_tuple();
                proj.as_tuple_mut().insert(ix, ix_var);
                self.unify_var_constraint(tuple_var, Constraint::Proj(proj))?;
                Ok(())
            }
            Constraints::Variant(_) => unreachable!("cannot solve tuple projection on union"),
            Constraints::Invariant(c) => match c {
                Constraint::Elem(_) => unreachable!("cannot solve tuple projection on base-set"),
                Constraint::OrdKey => Err(UnificationError::Unsatisfiable(
                    Constraint::OrdKey,
                    Constraint::Proj(ProjShape::TupleWith(BTreeMap::from([(ix, ix_var)]))),
                )
                .into()),
                Constraint::NumTree(_) => unreachable!("cannot solve tuple projection on int-set"),
                Constraint::Equiv(ut) => match ut.as_ref() {
                    UType::Tuple(ts) => {
                        assert!(ts.len() > ix);
                        let type_at_ix = ts[ix].clone();
                        self.unify_var_utype(ix_var, type_at_ix)?;
                        Ok(())
                    }
                    other => unreachable!("expected UType::Tuple, found {other:?}"),
                },
                Constraint::Proj(ps) => match ps {
                    ProjShape::TupleWith(map) => {
                        if let Some(&other_var) = map.get(&ix) {
                            self.unify_var_pair(ix_var, other_var)?;
                            Ok(())
                        } else {
                            map.insert(ix, ix_var);
                            Ok(())
                        }
                    }
                    _ => unreachable!("cannot unify on index of non-tuple projection"),
                },
            },
        }
    }

    /// Unifies according to `?i ~ Record(name: ?j, ...?)`, with `rec_var` on the lhs and `fld_var` on the rhs
    /// of the metavariable equation, with `fld_var` being the field with label `fname`.
    fn unify_var_proj_field(&mut self, rec_var: UVar, fname: Label, fld_var: UVar) -> TCResult<()> {
        let can_v = self.get_canonical_uvar(rec_var);
        // A vacuous constraint (`Equiv` of `Hole` or `Empty`, the type of `Format::Fail`) is
        // equivalent to `Indefinite` (as in `transfer_constraints`), and is solved as one
        if let Constraints::Invariant(c) = &self.constraints[can_v.0]
            && c.is_vacuous()
        {
            self.constraints[can_v.0] = Constraints::Indefinite;
        }
        match &mut self.constraints[can_v.0] {
            Constraints::Indefinite => {
                let mut proj = ProjShape::new_record();
                proj.as_record_mut().insert(fname, fld_var);
                self.unify_var_constraint(rec_var, Constraint::Proj(proj))?;
                Ok(())
            }
            Constraints::Variant(_) => unreachable!("cannot solve record projection on union"),
            Constraints::Invariant(c) => match c {
                Constraint::Elem(_) => unreachable!("cannot solve record projection on base-set"),
                Constraint::OrdKey => Err(UnificationError::Unsatisfiable(
                    Constraint::OrdKey,
                    Constraint::Proj(ProjShape::RecordWith(BTreeMap::from([(
                        fname.clone(),
                        fld_var,
                    )]))),
                )
                .into()),
                Constraint::NumTree(_) => unreachable!("cannot solve record projection on int-set"),
                Constraint::Equiv(ut) => match ut.as_ref() {
                    UType::Record(fs) => {
                        let fld_type = fs
                            .iter()
                            .find(|(name, _)| name == &fname)
                            .unwrap()
                            .1
                            .clone();
                        let _tmp = (
                            "unify_var_proj_field",
                            rec_var,
                            fname,
                            fld_var,
                            format!("{:?}", fld_type),
                        );
                        try_with!(self.unify_var_utype(fld_var, fld_type) => _tmp);
                        Ok(())
                    }
                    UType::Var(v_other) => {
                        let v = *v_other;
                        self.unify_var_proj_field(v, fname, fld_var)
                    }
                    other => unreachable!("expected UType::Record, found {other:?}"),
                },
                Constraint::Proj(ps) => match ps {
                    ProjShape::RecordWith(map) => {
                        if let Some(&other_var) = map.get(&fname) {
                            self.unify_var_pair(fld_var, other_var)?;
                            Ok(())
                        } else {
                            map.insert(fname, fld_var);
                            Ok(())
                        }
                    }
                    _ => unreachable!("cannot unify on field of non-record projection"),
                },
            },
        }
    }

    /// Establishes `?i ~ Opt(?j)` through projective unification, where `opt_v` is the lhs
    /// and `param_v` is the rhs metavariable.
    fn unify_var_proj_param(&mut self, opt_v: UVar, param_v: UVar) -> TCResult<()> {
        let can_v = self.get_canonical_uvar(opt_v);
        // A vacuous constraint (`Equiv` of `Hole` or `Empty`, the type of `Format::Fail`) is
        // equivalent to `Indefinite` (as in `transfer_constraints`), and is solved as one
        if let Constraints::Invariant(c) = &self.constraints[can_v.0]
            && c.is_vacuous()
        {
            self.constraints[can_v.0] = Constraints::Indefinite;
        }
        match &mut self.constraints[can_v.0] {
            Constraints::Indefinite => {
                let proj = ProjShape::opt_of(param_v);
                self.unify_var_constraint(opt_v, Constraint::Proj(proj))?;
                Ok(())
            }
            Constraints::Variant(vmid) => {
                let vm = self.varmaps.get_varmap(*vmid);
                unreachable!(
                    "cannot solve param projection on distinguished union ({vmid}): {vm:?}"
                )
            }
            Constraints::Invariant(c) => match c {
                Constraint::Elem(_) => unreachable!("cannot solve param projection on base-set"),
                Constraint::OrdKey => Err(UnificationError::Unsatisfiable(
                    Constraint::OrdKey,
                    Constraint::Proj(ProjShape::OptOf(param_v)),
                )
                .into()),
                Constraint::NumTree(_) => unreachable!("cannot solve param projection on int-set"),
                Constraint::Equiv(ut) => match ut.as_ref() {
                    UType::Option(inner) => {
                        let param_t = inner.clone();
                        let _tmp = (
                            "unify_var_proj_param",
                            opt_v,
                            param_v,
                            format!("{:?}", param_t),
                        );
                        try_with!(self.unify_var_utype(param_v, param_t) => _tmp);
                        Ok(())
                    }
                    other => unreachable!("expected UType::Option, found {other:?}"),
                },
                Constraint::Proj(ps) => match ps {
                    ProjShape::OptOf(other_var) => {
                        let tmp = *other_var;
                        self.unify_var_pair(param_v, tmp)?;
                        Ok(())
                    }
                    _ => unreachable!("cannot unify on parameter type of non-opt projection"),
                },
            },
        }
    }

    /// Establishes `?i ~ Seq(?j)` through projective unification, where `seq_v` is the lhs
    /// and `elem_v` is the rhs metavariable.
    fn unify_var_proj_elem(&mut self, seq_v: UVar, elem_v: UVar) -> TCResult<()> {
        let can_v = self.get_canonical_uvar(seq_v);
        // A vacuous constraint (`Equiv` of `Hole` or `Empty`, the type of `Format::Fail`) is
        // equivalent to `Indefinite` (as in `transfer_constraints`), and is solved as one
        if let Constraints::Invariant(c) = &self.constraints[can_v.0]
            && c.is_vacuous()
        {
            self.constraints[can_v.0] = Constraints::Indefinite;
        }
        match &mut self.constraints[can_v.0] {
            Constraints::Indefinite => {
                let proj = ProjShape::seq_of(elem_v);
                self.unify_var_constraint(seq_v, Constraint::Proj(proj))?;
                Ok(())
            }
            Constraints::Variant(_) => unreachable!("cannot solve elem projection on union"),
            Constraints::Invariant(c) => match c {
                Constraint::Elem(_) => unreachable!("cannot solve elem projection on base-set"),
                // the byte-string case of a key
                Constraint::OrdKey => {
                    self.constraints[can_v.0] =
                        Constraints::Invariant(Constraint::Proj(ProjShape::seq_of(elem_v)));
                    self.unify_var_baseset(elem_v, BaseSet::Single(BaseType::U8))?;
                    Ok(())
                }
                Constraint::NumTree(_) => unreachable!("cannot solve elem projection on int-set"),
                Constraint::Equiv(ut) => match ut.as_ref() {
                    UType::Seq(inner, _) => {
                        let elem_t = inner.clone();
                        let _tmp = (
                            "unify_var_proj_elem",
                            seq_v,
                            elem_v,
                            format!("{:?}", elem_t),
                        );
                        try_with!(self.unify_var_utype(elem_v, elem_t) => _tmp);
                        Ok(())
                    }
                    other => unreachable!("expected UType::Seq, found {other:?}"),
                },
                Constraint::Proj(ps) => match ps {
                    ProjShape::SeqOf(other_var) => {
                        let tmp = *other_var;
                        self.unify_var_pair(elem_v, tmp)?;
                        Ok(())
                    }
                    _ => unreachable!("cannot unify on element type of non-seq projection"),
                },
            },
        }
    }

    fn proj_shape_to_vtype(&self, shape: &ProjShape) -> VType {
        match shape {
            ProjShape::TupleWith(ix_vars) => {
                let mut flat = Vec::new();
                for (ix, var) in ix_vars.iter() {
                    while *ix > flat.len() {
                        flat.push(Rc::new(UType::Hole));
                    }
                    flat.push((*var).into());
                }
                VType::ImplicitTuple(flat)
            }
            ProjShape::RecordWith(fld_vars) => {
                let mut flat = Vec::new();
                for (lbl, var) in fld_vars.iter() {
                    flat.push((lbl.clone(), (*var).into()));
                }
                VType::ImplicitRecord(flat)
            }
            ProjShape::SeqOf(v) => VType::Abstract(Rc::new(UType::seq((*v).into()))),
            ProjShape::OptOf(v) => VType::Abstract(Rc::new(UType::opt((*v).into()))),
        }
    }

    fn repoint_vmid(&mut self, v: UVar, id: VMId) {
        match &mut self.constraints[v.0] {
            Constraints::Variant(placeholder) => {
                *placeholder = id;
            }
            other => unreachable!("repoint_vmid expects Constraints::Variant, found {other:?}"),
        }
    }

    fn unify_utype(&mut self, left: Rc<UType>, right: Rc<UType>) -> TCResult<Rc<UType>> {
        match (left.as_ref(), right.as_ref()) {
            (UType::Hole, UType::Hole) => {
                log::warn!("Hole-Hole unification");
                Ok(left)
            }
            (UType::Hole, _) => Ok(right),
            (_, UType::Hole) => Ok(left),
            (UType::Empty, _) => Ok(right),
            (_, UType::Empty) => Ok(left),
            (UType::ViewObj, UType::ViewObj) => Ok(left),
            (UType::Seq(e1, h1), UType::Seq(e2, h2)) => {
                if e1 == e2 {
                    // NOTE - we rely on the implicit ordering of [`SeqBorrowHint`] to tie-break, always picking the earlier value of the two
                    if h1 <= h2 { Ok(left) } else { Ok(right) }
                } else {
                    let inner = try_with!( self.unify_utype(e1.clone(), e2.clone()) => "unify_utype@Seq|Seq" );
                    Ok(Rc::new(UType::Seq(inner, Ord::min(*h1, *h2))))
                }
            }
            (UType::Option(o1), UType::Option(o2)) => {
                if o1 == o2 {
                    Ok(left)
                } else {
                    let inner = try_with!( self.unify_utype(o1.clone(), o2.clone()) => "unify_utype@Option|Option" );
                    Ok(Rc::new(UType::Option(inner)))
                }
            }
            (UType::PhantomData(p1), UType::PhantomData(p2)) => {
                if p1 == p2 {
                    Ok(left)
                } else {
                    let inner = try_with!(self.unify_utype(p1.clone(), p2.clone()) => "unify_utype@PhantomData|PhantomData");
                    Ok(Rc::new(UType::PhantomData(inner)))
                }
            }
            (UType::Base(b1), UType::Base(b2)) => {
                if b1 != b2 {
                    return Err(UnificationError::Unsatisfiable(left, right).into());
                }
                Ok(left)
            }
            (UType::Tuple(ts1), UType::Tuple(ts2)) => {
                if ts1.len() != ts2.len() {
                    return Err(UnificationError::Unsatisfiable(left, right).into());
                }
                if ts1 == ts2 {
                    return Ok(left);
                }
                let mut ts0 = Vec::with_capacity(ts1.len());
                for (_ix, (t1, t2)) in Iterator::zip(ts1.iter(), ts2.iter()).enumerate() {
                    ts0.push(try_with!(self.unify_utype(t1.clone(), t2.clone()) => ("unify_utype@Tuple|Tuple", _ix)));
                }
                Ok(Rc::new(UType::Tuple(ts0)))
            }
            (UType::Record(fs1), UType::Record(fs2)) => {
                if fs1.len() != fs2.len() {
                    return Err(UnificationError::Unsatisfiable(left, right).into());
                }
                if fs1 == fs2 {
                    return Ok(left);
                }
                let mut fs0 = Vec::with_capacity(fs1.len());
                for ((l1, f1), (l2, f2)) in Iterator::zip(fs1.iter(), fs2.iter()) {
                    if l1 != l2 {
                        return Err(UnificationError::Unsatisfiable(left, right).into());
                    }
                    fs0.push((l1.clone(), try_with!( self.unify_utype(f1.clone(), f2.clone()) => ("unify_utype@Record|Record", l2.clone()) )));
                }
                Ok(Rc::new(UType::Record(fs0)))
            }
            (&UType::Var(v1), &UType::Var(v2)) => {
                self.unify_var_pair(v1, v2)?;
                Ok(Rc::new(UType::Var(Ord::min(v1, v2))))
            }
            (&UType::Int(it1), &UType::Int(it2)) => {
                if it1 == it2 {
                    Ok(left)
                } else {
                    Err(UnificationError::Unsatisfiable(left, right).into())
                }
            }
            (&UType::Int(it), &UType::Base(bt)) | (&UType::Base(bt), &UType::Int(it)) => {
                Self::unify_primint_basetype(it.to_prim(), bt)
            }
            // NOTE - the fact that we return `Var(v)` here becomes crucial for the [`TypeChecker::expand_type`] step, which relies on [`WHNFSolution::coerce`] seeing [`UType::Var`] within the body of a shapeful UType
            (&UType::Var(v), _) => {
                let constraint = Constraint::Equiv(right.clone());
                let _tmp = (
                    "unify_utype@Var|_",
                    format!("var: {}", v),
                    format!("other: {:?}", right),
                );
                let _ = try_with!(self.unify_var_constraint(v, constraint) => _tmp);
                self.occurs(v)?;
                Ok(Rc::new(UType::Var(v)))
            }
            (_, &UType::Var(v)) => {
                let constraint = Constraint::Equiv(left.clone());
                let _tmp = (
                    "unify_utype@_|Var",
                    format!("var: {}", v),
                    format!("other: {:?}", left),
                );
                let _ = try_with!( self.unify_var_constraint(v, constraint) => _tmp );
                self.occurs(v)?;
                Ok(Rc::new(UType::Var(v)))
            }
            // all the remaining cases are mismatched UType constructors
            _ => Err(UnificationError::Unsatisfiable(left, right).into()),
        }
    }

    /// Assigns a 'solution' (destructively-updated invariant constraint) to a UVar
    fn unify_var_utype(&mut self, v1: UVar, solution: Rc<UType>) -> TCResult<()> {
        match solution.as_ref() {
            UType::Var(v2) => {
                self.unify_var_pair(v1, *v2)?;
                Ok(())
            }
            _ => {
                let _tmp = ("unify_var_utype", v1, format!("{:?}", solution));
                try_with!( self.unify_var_constraint(v1, Constraint::Equiv(solution.clone())) => _tmp );
                Ok(())
            }
        }
    }

    /// Unifies a UType against a BaseSet, updating any variable constraints in the process.
    ///
    /// Returns a copy of the novel Constraint implied by the unification.
    ///
    /// Will succeed if `ut` is ground-shape (non-structural), which is generally
    /// true of variants `Base`, `Int`, `Var`, and `Hole`.
    ///
    /// In the case of `UType::Hole`, simply returns the constraint-form of `bs` without
    /// any further unification.
    ///
    /// For `Int` and `Base`, attempts to reconcile the inner type against the `BaseSet`,
    /// possibly failing if this is not possible.
    ///
    /// For `Var`, recursively applies the constraint of `bs` to the variable in question.
    ///
    /// For failed ground-unifications, or shapeful UTypes, returns an `Err` indicating
    /// that the unification was not possible.
    fn unify_utype_baseset(&mut self, ut: Rc<UType>, bs: BaseSet) -> TCResult<Constraint> {
        match ut.as_ref() {
            UType::Var(uv) => self.unify_var_baseset(*uv, bs),
            UType::Int(it) => Self::unify_primint_baseset(it.to_prim(), bs),
            UType::Base(b) => {
                let ret = bs.unify(BaseSet::Single(*b))?.to_constraint();
                Ok(ret)
            }
            // `Empty` (the type of `Format::Fail`) is bottom, as in `unify_utype`.
            UType::Hole | UType::Empty => Ok(bs.to_constraint()),
            _other => Err(UnificationError::Unsatisfiable(
                Constraint::Equiv(ut),
                bs.to_constraint(),
            )
            .into()),
        }
    }

    /// Unifies a UType against an IntSet, updating any variable constraints in the process.
    ///
    /// Returns a copy of the novel Constraint implied by the unification.
    ///
    /// Will fail outright unless  `ut` is a ground-UType (viz. non-shapeful), which is generally
    /// true of variants `Base`, `Int`, `Var`, and `Hole`.
    ///
    /// In the case of `UType::Hole`, simply returns the constraint-form of `is` without
    /// any further unification.
    ///
    /// For `Int` and `Base`, attempts to reconcile the inner type against the `IntSet`,
    /// possibly failing if this is not possible.
    ///
    /// For `Var`, recursively applies the constraint of `is` to the variable in question.
    ///
    /// For failed ground-unifications, or shapeful UTypes, returns an `Err` indicating
    /// that the unification was not possible.
    fn unify_utype_intset(&mut self, ut: Rc<UType>, ints: IntSet) -> TCResult<Constraint> {
        match ut.as_ref() {
            UType::Var(uv) => self.unify_var_intset(*uv, ints),
            UType::Int(it) => {
                let p = it.to_prim();
                let ret = ints.unify(IntSet::Single(p))?;
                Ok(ret.to_constraint())
            }
            UType::Base(b) => Self::unify_basetype_intset(*b, ints),
            // `Empty` (the type of `Format::Fail`) is bottom, as in `unify_utype`.
            UType::Hole | UType::Empty => Ok(ints.to_constraint()),
            _other => Err(UnificationError::Unsatisfiable(
                Constraint::Equiv(ut),
                ints.to_constraint(),
            )
            .into()),
        }
    }

    fn unify_var_intset(&mut self, uv: UVar, is: IntSet) -> TCResult<Constraint> {
        let constraint = is.to_constraint();
        let _tmp = ("unify_var_intset", uv, is);
        Ok(try_with!(self.unify_var_constraint(uv, constraint) => _tmp))
    }

    /// Unifies a UVar against a BaseSet, updating any aliased-variable constraints in the process.
    ///
    /// Returns a copy of the novel Constraint implied by the unification if it was sound.
    /// Otherwise, returns an `Err` indicating that the unification was not possible.
    fn unify_var_baseset(&mut self, uv: UVar, bs: BaseSet) -> TCResult<Constraint> {
        let constraint = bs.to_constraint();
        let _tmp = ("unify_var_baseset", uv, bs);
        Ok(try_with!(self.unify_var_constraint(uv, constraint) => _tmp))
    }

    /// Attempts to unify a [`PrimInt`] with a [`BaseType`], returning the unified [`UType`] if successful.
    ///
    /// No guarantees are made as to whether the UType, if successful, will store a `Base` or `Int` variant, so
    /// both cases should be handled properly by the caller.
    ///
    /// Returns an `Err` if the unification is not possible.
    ///
    /// # Notes
    ///
    /// For error-tracking purposes, the caller may wish to attach extra context using
    /// [`TCError::with_trace`] to indicate the `UVar` whose unification
    /// is being attempted.
    fn unify_primint_basetype(prim: PrimInt, base: BaseType) -> TCResult<Rc<UType>> {
        let prim0 = PrimInt::try_from(base).map_err(CrossLayerNumericError::TryFromBase)?;
        if prim == prim0 {
            Ok(Rc::new(UType::Base(base)))
        } else {
            Err(CrossLayerNumericError::NonMatching(prim, base).into())
        }
    }

    /// Attempt to unify a [`UVar`] with a [`ValueType`], primarily for use with `Expr::FlatMapAccum`.
    fn unify_var_valuetype(&mut self, uv: UVar, vt: &ValueType) -> TCResult<()> {
        match UType::from_valuetype(vt) {
            Some(ref ut) => {
                let _tmp = ("unify_var_valuetype", uv, format!("{:?}", vt));
                try_with!(self.unify_var_utype(uv, Rc::new(ut.clone())) => _tmp)
            }
            _ => match vt {
                ValueType::Union(branches) => {
                    self.unify_var_valuetype_union(uv, branches)?;
                }
                // An annotation states the whole type, so a record or tuple is unified as one
                // (not as projections onto its fields, which only say that `uv` has them and
                // leave the shape unsolved if nothing else gives it). One `UVar` per field or
                // element, as before, so the `Elaborator`'s lockstep count is unaffected.
                ValueType::Record(fs) => {
                    let mut fields = Vec::with_capacity(fs.len());
                    for (lbl, fvt) in fs.iter() {
                        let fld_var = self.get_new_uvar();
                        self.unify_var_valuetype(fld_var, fvt)?;
                        fields.push((lbl.clone(), Rc::new(UType::Var(fld_var))));
                    }
                    let _tmp = ("unify_var_valuetype", uv, format!("{:?}", vt));
                    try_with!(self.unify_var_utype(uv, Rc::new(UType::Record(fields))) => _tmp);
                }
                ValueType::Tuple(ts) => {
                    let mut elems = Vec::with_capacity(ts.len());
                    for t in ts.iter() {
                        let ix_var = self.get_new_uvar();
                        self.unify_var_valuetype(ix_var, t)?;
                        elems.push(Rc::new(UType::Var(ix_var)));
                    }
                    let _tmp = ("unify_var_valuetype", uv, format!("{:?}", vt));
                    try_with!(self.unify_var_utype(uv, Rc::new(UType::Tuple(elems))) => _tmp);
                }
                ValueType::Seq(inner) => {
                    let elem_v = self.get_new_uvar();
                    self.unify_var_proj_elem(uv, elem_v)?;
                    self.unify_var_valuetype(elem_v, inner)?;
                }
                ValueType::Option(inner) => {
                    let param_v = self.get_new_uvar();
                    self.unify_var_proj_param(uv, param_v)?;
                    self.unify_var_valuetype(param_v, inner)?;
                }
                // The type of the format at `level`, which is that level's variable. This allocates
                // no `UVar`, so the `Elaborator`'s lockstep count is unaffected (see
                // `infer_var_format_level`).
                ValueType::Rec(level) => match self.level_vars.get(level) {
                    Some(&level_var) => {
                        self.unify_var_pair(uv, level_var)?;
                    }
                    None => self.pending_recs.push((uv, *level)),
                },
                other => unreachable!("unify_var_utype failed on non-nested ValueType {other:?}"),
            },
        }
        Ok(())
    }

    /// Unifies `Constraint::OrdKey` with `c`, which decides between its two cases, an unsigned
    /// integer and a byte string, unless `c` is vacuous or `OrdKey` itself.
    ///
    /// Returns the constraint that represents their unified form.
    fn unify_ordkey(&mut self, c: Constraint) -> TCResult<Constraint> {
        let unsatisfiable = |c: Constraint| -> TCResult<Constraint> {
            Err(UnificationError::Unsatisfiable(Constraint::OrdKey, c).into())
        };
        match c {
            Constraint::OrdKey => Ok(Constraint::OrdKey),
            // the integer case
            Constraint::Elem(bs) => Ok(bs.unify(BaseSet::UAny)?.to_constraint()),
            Constraint::NumTree(is) => self.unify_baseset_intset(BaseSet::UAny, is),
            // the byte-string case: its elements are `U8`, and its shape is kept as it is
            Constraint::Proj(ProjShape::SeqOf(elem_v)) => {
                self.unify_var_baseset(elem_v, BaseSet::Single(BaseType::U8))?;
                Ok(Constraint::Proj(ProjShape::SeqOf(elem_v)))
            }
            c @ Constraint::Proj(_) => unsatisfiable(c),
            Constraint::Equiv(ut) => match ut.as_ref() {
                UType::Var(v) => self.unify_var_constraint(*v, Constraint::OrdKey),
                // vacuous (`Empty` is the type of `Format::Fail`), so nothing is decided
                UType::Hole | UType::Empty => Ok(Constraint::OrdKey),
                UType::Base(_) | UType::Int(_) => self.unify_utype_baseset(ut, BaseSet::UAny),
                UType::Seq(elem_t, _) => {
                    self.unify_utype_baseset(elem_t.clone(), BaseSet::Single(BaseType::U8))?;
                    Ok(Constraint::Equiv(ut))
                }
                _ => unsatisfiable(Constraint::Equiv(ut)),
            },
        }
    }

    /// Takes two standalone `Constraint` objects and attempts to unify them, unifying any intermediate
    /// constraints that may occur in the same position in their expansion.
    ///
    /// Returns the value of the constraint that represents their unified form.
    ///
    /// If any subordinate unification results in an error, short-circuits and returns this error to the caller instead.
    fn unify_constraint_pair(&mut self, c1: Constraint, c2: Constraint) -> TCResult<Constraint> {
        match (c1, c2) {
            (Constraint::OrdKey, c) | (c, Constraint::OrdKey) => self.unify_ordkey(c),
            // SECTION - homogenous recursive unification
            (Constraint::Equiv(t1), Constraint::Equiv(t2)) => {
                if t1 == t2 {
                    Ok(Constraint::Equiv(t1.clone()))
                } else {
                    let t0 = try_with!( self.unify_utype(t1.clone(), t2.clone()) => "unify_constraint_pair" );
                    Ok(Constraint::Equiv(t0))
                }
            }
            (Constraint::Elem(bs1), Constraint::Elem(bs2)) => {
                let bs0 = bs1.unify(bs2)?;
                Ok(bs0.to_constraint())
            }
            (Constraint::Proj(p1), Constraint::Proj(p2)) => match p1 {
                ProjShape::TupleWith(t1) => match p2 {
                    ProjShape::TupleWith(t2) => {
                        if t1 == t2 {
                            return Ok(Constraint::Proj(ProjShape::TupleWith(t1)));
                        }

                        let mut t0 = BTreeMap::new();

                        let keys_t1 = t1.keys().copied().collect::<HashSet<_>>();
                        let keys_t2 = t2.keys().copied().collect::<HashSet<_>>();

                        let keys_t0 = HashSet::union(&keys_t1, &keys_t2);

                        for key in keys_t0.into_iter() {
                            match (t1.get(key), t2.get(key)) {
                                (Some(var1), Some(var2)) => {
                                    self.unify_var_pair(*var1, *var2)?;
                                    t0.insert(*key, Ord::min(*var1, *var2));
                                }
                                (Some(var), None) | (None, Some(var)) => {
                                    t0.insert(*key, *var);
                                }
                                _ => unreachable!("key must be in at least one of t1, t2"),
                            }
                        }

                        Ok(Constraint::Proj(ProjShape::TupleWith(t0)))
                    }
                    _ => Err(UnificationError::Unsatisfiable(
                        Constraint::Proj(ProjShape::TupleWith(t1)),
                        Constraint::Proj(p2),
                    )
                    .into()),
                },
                ProjShape::RecordWith(r1) => match p2 {
                    ProjShape::RecordWith(r2) => {
                        if r1 == r2 {
                            return Ok(Constraint::Proj(ProjShape::RecordWith(r1)));
                        }

                        let mut r0 = BTreeMap::new();

                        let keys_r1 = r1.keys().cloned().collect::<HashSet<_>>();
                        let keys_r2 = r2.keys().cloned().collect::<HashSet<_>>();

                        let keys_r0 = HashSet::union(&keys_r1, &keys_r2);

                        for key in keys_r0.into_iter() {
                            match (r1.get(key), r2.get(key)) {
                                (Some(var1), Some(var2)) => {
                                    self.unify_var_pair(*var1, *var2)?;
                                    r0.insert(key.clone(), Ord::min(*var1, *var2));
                                }
                                (Some(var), None) | (None, Some(var)) => {
                                    r0.insert(key.clone(), *var);
                                }
                                _ => unreachable!("key must be in at least one of r1, r2"),
                            }
                        }

                        Ok(Constraint::Proj(ProjShape::RecordWith(r0)))
                    }
                    _ => Err(UnificationError::Unsatisfiable(
                        Constraint::Proj(ProjShape::RecordWith(r1)),
                        Constraint::Proj(p2),
                    )
                    .into()),
                },
                ProjShape::SeqOf(elt_var1) => match p2 {
                    ProjShape::SeqOf(elt_var2) => {
                        self.unify_var_pair(elt_var1, elt_var2)?;
                        Ok(Constraint::Proj(ProjShape::SeqOf(elt_var1)))
                    }
                    _ => Err(UnificationError::Unsatisfiable(
                        Constraint::Proj(ProjShape::SeqOf(elt_var1)),
                        Constraint::Proj(p1),
                    )
                    .into()),
                },
                ProjShape::OptOf(param_var1) => match p2 {
                    ProjShape::OptOf(param_var2) => {
                        self.unify_var_pair(param_var1, param_var2)?;
                        Ok(Constraint::Proj(ProjShape::OptOf(param_var1)))
                    }
                    _ => Err(UnificationError::Unsatisfiable(
                        Constraint::Proj(ProjShape::OptOf(param_var1)),
                        Constraint::Proj(p2),
                    )
                    .into()),
                },
            },
            // !SECTION

            // SECTION - compatible heterogenous constraint-pairs
            (Constraint::Equiv(ut), Constraint::Elem(bs))
            | (Constraint::Elem(bs), Constraint::Equiv(ut)) => {
                Ok(self.unify_utype_baseset(ut.clone(), bs)?)
            }

            (ref c1 @ Constraint::Proj(ref p), ref c2 @ Constraint::Equiv(ref ut))
            | (ref c1 @ Constraint::Equiv(ref ut), ref c2 @ Constraint::Proj(ref p)) => {
                match (p, ut.as_ref()) {
                    (proj, UType::Var(var)) => {
                        self.unify_var_constraint(*var, Constraint::Proj(proj.clone()))
                    }
                    // `Empty` (the type of `Format::Fail`) is bottom, as in `unify_utype`.
                    (proj, UType::Empty) => Ok(Constraint::Proj(proj.clone())),
                    (ProjShape::RecordWith(fld_p), typ) => match typ {
                        UType::Record(fld_ut) => {
                            let keys_p = fld_p.keys().cloned().collect::<HashSet<_>>();
                            let mut keys_ut = HashSet::new();

                            for (fld, ut) in fld_ut.iter() {
                                keys_ut.insert(fld.clone());
                                if let Some(var) = fld_p.get(fld) {
                                    let _tmp = (
                                        "unify_constraint_pair@Proj<->Equiv",
                                        fld.clone(),
                                        *var,
                                        format!("{:?}", ut),
                                    );
                                    try_with!(self.unify_var_utype(*var, ut.clone()) => _tmp);
                                }
                            }

                            if keys_ut.is_superset(&keys_p) {
                                Ok(Constraint::Equiv(ut.clone()))
                            } else {
                                Err(UnificationError::Unsatisfiable(c1.clone(), c2.clone()).into())
                            }
                        }

                        other => {
                            unreachable!("could not match Record-Shape {fld_p:?} against {other:?}")
                        }
                    },
                    (ProjShape::TupleWith(elt_p), typ) => match typ {
                        UType::Tuple(elt_ut) => {
                            let keys_p = elt_p.keys().copied().collect::<HashSet<_>>();
                            let mut keys_ut = HashSet::new();

                            for (ix, ut) in elt_ut.iter().enumerate() {
                                keys_ut.insert(ix);
                                if let Some(var) = elt_p.get(&ix) {
                                    self.unify_var_utype(*var, ut.clone())?;
                                }
                            }

                            if keys_ut.is_superset(&keys_p) {
                                Ok(Constraint::Equiv(ut.clone()))
                            } else {
                                Err(UnificationError::Unsatisfiable(c1.clone(), c2.clone()).into())
                            }
                        }
                        other => {
                            unreachable!("could not match Tuple-Shape {elt_p:?} against {other:?}")
                        }
                    },
                    (ProjShape::SeqOf(elem_v), typ) => match typ {
                        UType::Seq(elem_t, _) => {
                            self.unify_var_utype(*elem_v, elem_t.clone())?;
                            Ok(Constraint::Equiv(ut.clone()))
                        }
                        other => {
                            unreachable!("could not match Seq-Shape against {other:?}")
                        }
                    },
                    (ProjShape::OptOf(param_v), typ) => match typ {
                        UType::Option(param_t) => {
                            self.unify_var_utype(*param_v, param_t.clone())?;
                            Ok(Constraint::Equiv(ut.clone()))
                        }
                        other => {
                            unreachable!("could not match Opt-Shape against {other:?}")
                        }
                    },
                }
            }
            (
                ref c1 @ (Constraint::Elem(_) | Constraint::NumTree(_)),
                ref c2 @ Constraint::Proj(_),
            )
            | (
                ref c1 @ Constraint::Proj(_),
                ref c2 @ (Constraint::Elem(_) | Constraint::NumTree(_)),
            ) => Err(UnificationError::Unsatisfiable(c1.clone(), c2.clone()).into()),
            (Constraint::NumTree(is1), Constraint::NumTree(is2)) => {
                if is1 == is2 {
                    return Ok(Constraint::NumTree(is1));
                }
                match (is1.is_empty(), is2.is_empty()) {
                    (true, true) => {
                        log::warn!("unify_constraint_pair: unification between two empty IntSets")
                    }
                    (true, false) | (false, true) => log::warn!(
                        "unify_constraint_pair: unification between empty and non-empty IntSet: `{is1}`, `{is2}`"
                    ),
                    _ => {}
                }

                let ret = is1.unify(is2)?;
                if ret.is_empty() {
                    log::warn!(
                        "unify_constraint_pair: unification between IntSets resulted in empty IntSet: `{is1}`, `{is2}`"
                    );
                }
                Ok(Constraint::NumTree(ret))
            }

            (Constraint::Equiv(ut), Constraint::NumTree(set))
            | (Constraint::NumTree(set), Constraint::Equiv(ut)) => self.unify_utype_intset(ut, set),

            (Constraint::Elem(base_set), Constraint::NumTree(int_set))
            | (Constraint::NumTree(int_set), Constraint::Elem(base_set)) => {
                self.unify_baseset_intset(base_set, int_set)
            }
        }
    }

    /// Takes two pairs UVar and VMId, which are implicitly equated within each pair (i.e. `v1 ~ vmid1` and `v2 ~ vmid2`)
    /// and performs VarMap unification, erasing the unused map after all updates are made, and returning the new VMId
    /// of the remaining VarMap that both variables should now be equated with.
    fn unify_varmaps(&mut self, v1: UVar, vmid1: VMId, v2: UVar, vmid2: VMId) -> TCResult<VMId> {
        if vmid1 == vmid2 {
            return Ok(vmid1);
        }

        let (lo, hi) = if vmid1 < vmid2 {
            (vmid1, vmid2)
        } else {
            (vmid2, vmid1)
        };

        let vm_hi = self.varmaps.get_varmap_mut(hi);
        let hi_entries = vm_hi.drain().collect::<Vec<_>>();

        for (vname, inner) in hi_entries.into_iter() {
            if let Some(t_lo) = self.varmaps.get_varmap(lo).get(&vname) {
                let t_hi = inner;
                let unified = try_with!(self.unify_utype(t_lo.clone(), t_hi.clone()) => ("unify_varmaps", v1, vmid1, v2, vmid2));
                let _ = self.varmaps.get_varmap_mut(lo).insert(vname, unified);
            } else {
                self.varmaps.get_varmap_mut(lo).insert(vname, inner);
            }
        }

        // delete varmap at hi to end up in a clean-ish state
        let Some(_hi) = self.varmaps.as_inner_mut().remove(&hi.0) else {
            unreachable!("missing varmap {hi} could not be removed")
        };

        // ensure both variables now point to lo
        self.repoint_vmid(v1, lo);
        self.repoint_vmid(v2, lo);

        // return the de-facto vmid for both variables
        Ok(lo)
    }

    /// Trial unification between a `BaseSet` and an `IntSet`, primarily for use in unifying `Elem` and `NumTree` constraints against each other.
    fn unify_baseset_intset(&self, base: BaseSet, int: IntSet) -> TCResult<Constraint> {
        if base.is_empty() {
            return Err(CrossLayerNumericError::EmptyBase.into());
        }
        if int.is_empty() {
            return Err(CrossLayerNumericError::EmptyInt.into());
        }

        cfg_if::cfg_if! {
            if #[cfg(feature = "__unify_mixed_to_int")] {
                // -> NumTree
                let other = IntSet::from_base_set(base);
                let res = int.unify(other)?;
                Ok(Constraint::NumTree(res))
            } else {
                // -> Elem
                let other = try_with!( int.to_base_set().map_err(TCError::from) => ("unify_baseset_intset @ IntSet::to_base_set", int) );
                let res = base.unify(other)?;
                Ok(Constraint::Elem(res))
            }
        }
    }

    /// Trial unification of a `BaseType` against an `IntSet`.
    fn unify_basetype_intset(b: BaseType, ints: IntSet) -> Result<Constraint, TCError> {
        let p = PrimInt::try_from(b)?;

        let ret = ints.unify(IntSet::Single(p))?;
        if ret.is_empty() {
            return Err(CrossLayerNumericError::BaseNotInIntSet(b, ints).into());
        };
        Ok(ret.to_constraint())
    }
}

// SECTION - mid-to-high-level model-type inference rules
impl TypeChecker {
    fn infer_var_expr_acc(
        &mut self,
        e: &Expr,
        vt: &ValueType,
        scope: &UScope<'_>,
    ) -> TCResult<UVar> {
        let uv = self.infer_var_expr(e, scope)?;
        self.unify_var_valuetype(uv, vt)?;
        Ok(uv)
    }

    fn infer_var_expr<'a>(&mut self, e: &Expr, scope: &'a UScope<'a>) -> TCResult<UVar> {
        Ok(match e {
            Expr::Var(lbl) => {
                let occ_var = self.get_new_uvar();
                match scope.get_uvar_by_name(lbl) {
                    Some(uv) => {
                        self.unify_var_pair(uv, occ_var)?;
                    }
                    None => unreachable!("variable {lbl} not in scope"),
                }
                occ_var
            }
            Expr::Bool(_) => self.init_var_simple(UType::Base(BaseType::Bool))?.0,
            Expr::U8(_) => self.init_var_simple(UType::Base(BaseType::U8))?.0,
            Expr::U16(_) => self.init_var_simple(UType::Base(BaseType::U16))?.0,
            Expr::U32(_) => self.init_var_simple(UType::Base(BaseType::U32))?.0,
            Expr::U64(_) => self.init_var_simple(UType::Base(BaseType::U64))?.0,
            Expr::Numeric(expr) => {
                // instantiate a new var for the Expr anchoring the root of the NumExpr
                let anchor_var = self.get_new_uvar();
                let (root_var, _rep) = self.infer_var_num_tree(expr, scope)?;
                self.unify_var_pair(anchor_var, root_var)?;
                anchor_var
            }
            Expr::Tuple(ts) => {
                let newvar = self.get_new_uvar();
                let mut uts = Vec::with_capacity(ts.len());
                for t in ts {
                    uts.push(self.infer_utype_expr(t, scope)?);
                }
                self.unify_var_utype(newvar, Rc::new(UType::Tuple(uts)))?;
                newvar
            }
            Expr::TupleProj(e_tup, ix) => {
                let newvar = self.get_new_uvar();
                let v_tup = self.infer_var_expr(e_tup, scope)?;
                self.unify_var_proj_index(v_tup, *ix, newvar)?;
                newvar
            }
            Expr::Record(fs) => {
                let newvar = self.get_new_uvar();
                let mut fields = Vec::with_capacity(fs.len());
                let mut child = UMultiScope::with_capacity(scope, fs.len());
                for (lbl, f) in fs {
                    let scope = UScope::Multi(&child);
                    let f_var = self.infer_var_expr(f, &scope)?;
                    child.push(lbl.clone(), f_var);
                    fields.push((lbl.clone(), f_var.into()));
                }
                self.unify_var_utype(newvar, Rc::new(UType::Record(fields)))?;
                newvar
            }
            Expr::RecordProj(e_rec, fname) => {
                let newvar = self.get_new_uvar();
                let rec_var = self.infer_var_expr(e_rec, scope)?;
                self.unify_var_proj_field(rec_var, fname.clone(), newvar)?;
                newvar
            }
            Expr::Seq(elems) => {
                let seq_uvar = self.get_new_uvar();
                let elem_uvar = self.get_new_uvar();
                for elem in elems.iter() {
                    let elem_t = self.infer_utype_expr(elem, scope)?;
                    self.unify_var_utype(elem_uvar, elem_t)?;
                }
                if elems.is_empty() {
                    self.unify_var_utype(
                        seq_uvar,
                        Rc::new(UType::seq_empty(Rc::new(UType::Var(elem_uvar)))),
                    )?;
                } else {
                    self.unify_var_utype(
                        seq_uvar,
                        Rc::new(UType::seq(Rc::new(UType::Var(elem_uvar)))),
                    )?;
                }
                seq_uvar
            }
            Expr::Match(head, branches) => {
                let newvar = self.get_new_uvar();
                let head_t = self.infer_utype_expr(head, scope)?;
                for (pat, rhs_expr) in branches.iter() {
                    self.unify_utype_expr_match_case(head_t.clone(), pat, newvar, rhs_expr, scope)?;
                }
                newvar
            }
            Expr::Destructure(head, pattern, rhs_expr) => {
                let newvar = self.get_new_uvar();
                let head_t = self.infer_utype_expr(head, scope)?;
                self.unify_utype_expr_match_case(head_t, pattern, newvar, rhs_expr, scope)?;
                newvar
            }
            Expr::Lambda(_, _) => {
                unreachable!("infer_utype_expr: cannot directly infer utype of lambda expression")
            }
            Expr::Variant(vname, inner) => {
                let newvar = self.get_new_uvar();
                let inner_t = self.infer_utype_expr(inner, scope)?;
                self.add_uvar_variant(newvar, vname.clone(), inner_t)?;
                newvar
            }
            Expr::Arith(Arith::BoolAnd | Arith::BoolOr, x, y) => {
                let zvar = self.get_new_uvar();

                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                let _cx = self.unify_var_baseset(xvar, BaseSet::Single(BaseType::Bool))?;

                let yvar = self.infer_var_expr(y.as_ref(), scope)?;
                let _cy = self.unify_var_baseset(yvar, BaseSet::Single(BaseType::Bool))?;

                self.unify_var_constraint(zvar, BaseSet::Single(BaseType::Bool).to_constraint())?;
                zvar
            }
            Expr::Unary(UnaryOp::BoolNot, x) => {
                let newvar = self.get_new_uvar();
                let xvar = self.infer_var_expr(x.as_ref(), scope)?;

                self.unify_var_constraint(xvar, BaseSet::Single(BaseType::Bool).to_constraint())?;
                self.unify_var_constraint(newvar, BaseSet::Single(BaseType::Bool).to_constraint())?;
                newvar
            }
            Expr::Unary(UnaryOp::IntSucc | UnaryOp::IntPred, x) => {
                let newvar = self.get_new_uvar();

                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                let _cx = self.unify_var_baseset(xvar, BaseSet::UAny)?;

                self.unify_var_pair(newvar, xvar)?;
                newvar
            }
            Expr::Arith(_, x, y) => {
                let zvar = self.get_new_uvar();

                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                let _cx = self.unify_var_baseset(xvar, BaseSet::UAny)?;

                let yvar = self.infer_var_expr(y.as_ref(), scope)?;
                let _cy = self.unify_var_baseset(yvar, BaseSet::UAny)?;

                self.unify_var_pair(zvar, xvar)?;
                self.unify_var_pair(zvar, yvar)?;
                zvar
            }
            Expr::IntRel(_rel, x, y) => {
                let zvar = self.get_new_uvar();

                // NOTE - signed operands are allowed, but both operands must still have the same type
                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                let _cx = self.unify_var_intset(xvar, IntSet::ZAny)?;

                let yvar = self.infer_var_expr(y.as_ref(), scope)?;
                let _cy = self.unify_var_intset(yvar, IntSet::ZAny)?;

                let _cxy = self.unify_var_pair(xvar, yvar)?;

                let cz = Constraint::Elem(BaseSet::Single(BaseType::Bool));
                self.unify_var_constraint(zvar, cz)?;

                zvar
            }
            Expr::AsU8(x) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::U8))?.0;
                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                // hint toward U8 to break any otherwise-unresolved tie, making the cast a no-op
                let xset = PrimIntSet::ANY.with_hint(BitWidth::Bits8, newvar);
                let _cx = self.unify_var_intset(xvar, IntSet::Z(xset))?;
                newvar
            }
            Expr::AsU16(x) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::U16))?.0;
                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                // hint toward U16 to break any otherwise-unresolved tie, making the cast a no-op
                let xset = PrimIntSet::ANY.with_hint(BitWidth::Bits16, newvar);
                let _cx = self.unify_var_intset(xvar, IntSet::Z(xset))?;
                newvar
            }
            Expr::AsU32(x) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::U32))?.0;
                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                // hint toward U32 to break any otherwise-unresolved tie, making the cast a no-op
                let xset = PrimIntSet::ANY.with_hint(BitWidth::Bits32, newvar);
                let _cx = self.unify_var_intset(xvar, IntSet::Z(xset))?;
                newvar
            }
            Expr::AsU64(x) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::U64))?.0;
                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                // hint toward U64 to break any otherwise-unresolved tie, making the cast a no-op
                let xset = PrimIntSet::ANY.with_hint(BitWidth::Bits64, newvar);
                let _cx = self.unify_var_intset(xvar, IntSet::Z(xset))?;
                newvar
            }
            Expr::AsChar(x) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::Char))?.0;
                let xvar = self.infer_var_expr(x.as_ref(), scope)?;
                let _cx = self.unify_var_baseset(xvar, BaseSet::UAny)?;
                newvar
            }

            Expr::U16Be(bytes) | Expr::U16Le(bytes) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::U16))?.0;
                let ut = self.infer_utype_expr(bytes.as_ref(), scope)?;
                self.unify_utype(ut, Rc::new(UType::tuple([BaseType::U8; 2])))?;
                newvar
            }
            Expr::U32Be(bytes) | Expr::U32Le(bytes) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::U32))?.0;
                let ut = self.infer_utype_expr(bytes.as_ref(), scope)?;
                self.unify_utype(ut, Rc::new(UType::tuple([BaseType::U8; 4])))?;
                newvar
            }
            Expr::U64Be(bytes) | Expr::U64Le(bytes) => {
                let newvar = self.init_var_simple(UType::Base(BaseType::U64))?.0;
                let ut = self.infer_utype_expr(bytes.as_ref(), scope)?;
                self.unify_utype(ut, Rc::new(UType::tuple([BaseType::U8; 8])))?;
                newvar
            }
            Expr::SeqLength(seq_expr) => {
                let newvar = self.get_new_uvar();

                // we have extracted the BaseSet as a local const to make it more visible,
                // so it is easier for us to change the constraints we apply to SeqLength later.
                const SEQ_LEN_BASESET: BaseSet = BaseSet::UAny32;
                self.unify_var_baseset(newvar, SEQ_LEN_BASESET)?;
                let seq_var = self.infer_var_expr(seq_expr.as_ref(), scope)?;
                let elem_var = self.get_new_uvar();
                self.unify_var_proj_elem(seq_var, elem_var)?;
                newvar
            }
            Expr::SeqIx(seq_expr, index_expr) => {
                let newvar = self.get_new_uvar();
                let seq_var = self.infer_var_expr(seq_expr.as_ref(), scope)?;

                let index_t = self.infer_utype_expr(index_expr.as_ref(), scope)?;
                self.unify_utype_baseset(index_t, BaseSet::UAny32)?;

                // directly project newvar as the element-type of seq_var
                self.unify_var_proj_elem(seq_var, newvar)?;

                newvar
            }
            Expr::SubSeq(seq_expr, start_expr, len_expr) => {
                let newvar = self.get_new_uvar();
                let seq_var = self.infer_var_expr(seq_expr.as_ref(), scope)?;

                let start_t = self.infer_utype_expr(start_expr.as_ref(), scope)?;
                let len_t = self.infer_utype_expr(len_expr.as_ref(), scope)?;

                // start_t and len_t must both be unsigned integers, but are not currently required to unify with each other
                self.unify_utype_baseset(start_t, BaseSet::UAny32)?;
                self.unify_utype_baseset(len_t, BaseSet::UAny32)?;

                // ensure that seq_t is a sequence type, and then equate seq_t to newvar
                let elem_var = self.get_new_uvar();
                self.unify_var_proj_elem(seq_var, elem_var)?;
                self.unify_var_pair(newvar, seq_var)?;

                newvar
            }
            Expr::SubSeqInflate(seq_expr, start_expr, len_expr) => {
                let newvar = self.get_new_uvar();
                let seq_var = self.infer_var_expr(seq_expr.as_ref(), scope)?;

                let start_t = self.infer_utype_expr(start_expr.as_ref(), scope)?;
                let len_t = self.infer_utype_expr(len_expr.as_ref(), scope)?;

                // start_t and len_t must both be unsigned integers, but are not currently required to unify with each other
                self.unify_utype_baseset(start_t, BaseSet::UAny32)?;
                self.unify_utype_baseset(len_t, BaseSet::UAny32)?;

                // ensure that seq_t is a sequence type, and then equate it to newvar
                let elem_var = self.get_new_uvar();
                self.unify_var_proj_elem(seq_var, elem_var)?;
                self.unify_var_pair(newvar, seq_var)?;

                newvar
            }
            Expr::Append(seq0, seq1) => {
                let newvar = self.get_new_uvar();
                let seq0_var = self.infer_var_expr(seq0.as_ref(), scope)?;
                let seq1_var = self.infer_var_expr(seq1.as_ref(), scope)?;

                let elem_var = self.get_new_uvar();

                self.unify_var_pair(seq0_var, seq1_var)?;
                self.unify_var_proj_elem(seq0_var, elem_var)?;
                self.unify_var_proj_elem(newvar, elem_var)?;

                newvar
            }
            Expr::FlatMap(f_expr, seq_expr) => {
                let newvar = self.get_new_uvar();

                let (in_v, out_v) = self.infer_vars_expr_lambda(f_expr.as_ref(), scope)?;
                let seq_v = self.infer_var_expr(seq_expr.as_ref(), scope)?;

                let out_elem_v = self.get_new_uvar();

                self.unify_var_proj_elem(seq_v, in_v)?;
                self.unify_var_proj_elem(out_v, out_elem_v)?;
                self.unify_var_pair(newvar, out_v)?;

                newvar
            }
            Expr::FlatMapAccum(f_expr, acc_expr, acc_vt, seq_expr) => {
                /*
                    FlatMapAccum
                    :: ((acc, x) -> (acc, [y]))     (f_expr)
                    -> acc                          (acc_expr)
                    -> Vt(acc)                      (acc_vt)
                    -> [x]                          (seq_expr)
                    -> [y]                          ($ys_var)
                */
                let ys_var = self.get_new_uvar();

                let (acc_x_var, acc_ys_var) = self.infer_vars_expr_lambda(f_expr, scope)?;
                let acc_var = self.infer_var_expr_acc(acc_expr, acc_vt.as_ref(), scope)?;
                let xs_var = self.infer_var_expr(seq_expr, scope)?;
                let x_var = self.get_new_uvar();
                let y_var = self.get_new_uvar();

                self.unify_var_proj_elem(ys_var, y_var)?;
                self.unify_var_proj_elem(xs_var, x_var)?;

                // constrain the shape to be exactly the tuple we expect
                self.unify_var_utype(
                    acc_x_var,
                    Rc::new(UType::Tuple(vec![acc_var.into(), x_var.into()])),
                )?;
                self.unify_var_utype(
                    acc_ys_var,
                    Rc::new(UType::Tuple(vec![acc_var.into(), ys_var.into()])),
                )?;

                ys_var
            }
            Expr::LeftFold(f_expr, acc_expr, acc_vt, seq_expr) => {
                /*
                    LeftFold
                    :: ((acc, x) -> acc)            (f_expr)
                    -> acc                          (acc_expr)
                    -> Vt(acc)                      (acc_vt)
                    -> [x]                          (seq_expr)
                    -> acc                          ($newvar)
                */
                let newvar = self.get_new_uvar();

                let (acc_x_var, ret_var) = self.infer_vars_expr_lambda(f_expr, scope)?;
                let acc_var = self.infer_var_expr_acc(acc_expr, acc_vt.as_ref(), scope)?;
                let xs_var = self.infer_var_expr(seq_expr, scope)?;
                let x_var = self.get_new_uvar();

                self.unify_var_proj_elem(xs_var, x_var)?;

                self.unify_var_utype(
                    acc_x_var,
                    Rc::new(UType::Tuple(vec![acc_var.into(), x_var.into()])),
                )?;
                self.unify_var_pair(acc_var, ret_var)?;
                self.unify_var_pair(newvar, acc_var)?;

                newvar
            }
            Expr::FindByKey(_mode, f_get_key, query_key, seq_expr) => {
                // NOTE - KeySearch ~> (x -> key) -> key -> [x] -> Option(T), where key ~ OrdKey
                let newvar = self.get_new_uvar();

                let (elem_var, ret_var) = self.infer_vars_expr_lambda(f_get_key, scope)?;
                let key_var = self.infer_var_expr(query_key, scope)?;
                self.unify_var_constraint(key_var, Constraint::OrdKey)?;
                let xs_var = self.infer_var_expr(seq_expr, scope)?;

                let x_var = self.get_new_uvar();

                self.unify_var_proj_elem(xs_var, x_var)?;
                self.unify_var_pair(ret_var, key_var)?;
                self.unify_var_pair(elem_var, x_var)?;
                self.unify_var_utype(newvar, Rc::new(UType::Option(x_var.into())))?;

                newvar
            }
            Expr::FlatMapList(f_expr, ret_type, seq_expr) => {
                // NOTE - (([y], x) -> [y]) -> Vt(y) -> [x] -> [y]
                let ys_var = self.get_new_uvar();

                let (init_x_var, tail_var) = self.infer_vars_expr_lambda(f_expr, scope)?;
                let xs_var = self.infer_var_expr(seq_expr, scope)?;
                let x_var = self.get_new_uvar();
                let y_var = self.get_new_uvar();

                self.unify_var_proj_elem(ys_var, y_var)?;
                self.unify_var_proj_elem(xs_var, x_var)?;
                self.unify_var_valuetype(y_var, ret_type.as_ref())?;
                self.unify_var_pair(ys_var, tail_var)?;

                // constrain the shape of the lambda head-var type (`init_x_var` from `f_expr`) to match the expected tuple-shape `([y], x)`
                self.unify_var_utype(
                    init_x_var,
                    Rc::new(UType::Tuple(vec![ys_var.into(), x_var.into()])),
                )?;

                ys_var
            }
            Expr::EnumFromTo(start, stop) => {
                let newvar = self.get_new_uvar();
                let start_var = self.infer_var_expr(start, scope)?;
                let stop_var = self.infer_var_expr(stop, scope)?;

                self.unify_var_baseset(start_var, BaseSet::UAny32)?;
                self.unify_var_pair(start_var, stop_var)?;

                self.unify_var_proj_elem(newvar, start_var)?;

                newvar
            }
            Expr::Dup(count, x) => {
                let newvar = self.get_new_uvar();
                let count_var = self.infer_var_expr(count, scope)?;
                let x_var = self.infer_var_expr(x, scope)?;

                self.unify_var_baseset(count_var, BaseSet::UAny32)?;
                self.unify_var_proj_elem(newvar, x_var)?;

                newvar
            }
            Expr::LiftOption(opt) => {
                let newvar = self.get_new_uvar();

                let inner_var = if let Some(expr) = opt.as_ref() {
                    self.infer_var_expr(expr, scope)?
                } else {
                    self.get_new_uvar()
                };

                self.unify_var_utype(
                    newvar,
                    Rc::new(UType::Option(Rc::new(UType::Var(inner_var)))),
                )?;

                newvar
            }
        })
    }

    fn infer_utype_expr(&mut self, e: &Expr, scope: &'_ UScope<'_>) -> TCResult<Rc<UType>> {
        let var = self.infer_var_expr(e, scope)?;
        Ok(Rc::new(UType::Var(var)))
    }

    fn infer_var_num_tree(&mut self, e: &NExpr, scope: &'_ UScope<'_>) -> TCResult<(UVar, NumRep)> {
        let (top_var, top_rep) = match e {
            NExpr::NumVar(v_ident) => {
                let occ_var = self.get_new_uvar_numtree();
                match scope.get_uvar_by_name(v_ident) {
                    Some(uv) => {
                        self.unify_var_pair(occ_var, uv)?;
                        let rep = self.get_var_numrep(occ_var)?;
                        (occ_var, rep)
                    }
                    None => {
                        return Err(TCErrorKind::Inference(
                            occ_var,
                            InferenceError::UnscopedVariable(v_ident.clone()),
                        )
                        .into());
                    }
                }
            }
            NExpr::Const(tc) => {
                let rep = tc.get_rep();
                let var = match rep {
                    NumRep::AUTO => {
                        let this_var = self.get_new_uvar_numtree();
                        let bounds = ZBounds::singleton(tc.as_raw_value().clone());
                        self.unify_var_constraint(
                            this_var,
                            Constraint::NumTree(IntSet::from_bounds(&bounds)),
                        )?;
                        this_var
                    }
                    NumRep::U8 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::U8)))?
                            .0
                    }
                    NumRep::I8 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::I8)))?
                            .0
                    }
                    NumRep::U16 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::U16)))?
                            .0
                    }
                    NumRep::I16 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::I16)))?
                            .0
                    }
                    NumRep::U32 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::U32)))?
                            .0
                    }
                    NumRep::I32 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::I32)))?
                            .0
                    }
                    NumRep::U64 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::U64)))?
                            .0
                    }
                    NumRep::I64 => {
                        self.init_var_simple(UType::Int(IntType::Prim(PrimInt::I64)))?
                            .0
                    }
                };
                (var, rep)
            }
            NExpr::BinOp(bin_op, lhs, rhs) => {
                let this_var = self.get_new_uvar_numtree();
                let (l_var, l_rep) = self.infer_var_num_tree(&lhs, scope)?;
                let (r_var, r_rep) = self.infer_var_num_tree(&rhs, scope)?;
                let cast_rep = bin_op.cast_rep();
                let this_rep = match (l_rep, r_rep) {
                    (NumRep::AUTO, NumRep::AUTO) => {
                        self.unify_var_pair(this_var, l_var)?;
                        self.unify_var_pair(this_var, r_var)?;
                        if let Some(rep) = cast_rep {
                            self.unify_var_rep(this_var, NumRep::Concrete(rep))?;
                            NumRep::Concrete(rep)
                        } else {
                            NumRep::AUTO
                        }
                    }
                    (rep0, rep1) if rep0 == rep1 => {
                        if let Some(rep) = cast_rep {
                            let rep = rep.into();
                            self.unify_var_rep(this_var, rep)?;
                            rep
                        } else {
                            self.unify_var_rep(this_var, rep0)?;
                            rep0
                        }
                    }
                    (rep0, rep1) => {
                        if let Some(rep) = cast_rep {
                            let rep = rep.into();
                            self.unify_var_rep(this_var, rep)?;
                            if l_rep.is_auto() {
                                debug_assert!(!r_rep.is_auto());
                                self.unify_var_pair(this_var, l_var)?;
                            }
                            if r_rep.is_auto() {
                                debug_assert!(!l_rep.is_auto());
                                self.unify_var_pair(this_var, r_var)?;
                            }
                            rep
                        } else {
                            if l_rep.is_auto() {
                                debug_assert!(!r_rep.is_auto());
                                self.unify_var_rep(this_var, rep1)?;
                                self.unify_var_rep(l_var, rep1)?;
                                rep1
                            } else if r_rep.is_auto() {
                                self.unify_var_rep(this_var, rep0)?;
                                self.unify_var_rep(r_var, rep0)?;
                                rep0
                            } else {
                                return Err(TCErrorKind::from((
                                    this_var,
                                    InferenceError::Ambiguous,
                                ))
                                .into());
                            }
                        }
                    }
                };
                (this_var, this_rep)
            }
            NExpr::UnaryOp(unary_op, expr) => {
                let this_var = self.get_new_uvar_numtree();
                let (inner_var, inner_rep) = self.infer_var_num_tree(expr, scope)?;
                let cast_rep = unary_op.cast_rep();
                let this_rep = match inner_rep {
                    NumRep::AUTO => {
                        self.unify_var_pair(this_var, inner_var)?;
                        if let Some(m_rep) = cast_rep {
                            let n_rep = NumRep::Concrete(m_rep);
                            self.unify_var_rep(this_var, n_rep)?;
                            n_rep
                        } else {
                            NumRep::AUTO
                        }
                    }
                    rep0 => {
                        if let Some(m_rep) = cast_rep {
                            let n_rep = m_rep.into();
                            self.unify_var_rep(this_var, n_rep)?;
                            n_rep
                        } else {
                            self.unify_var_rep(this_var, rep0)?;
                            rep0
                        }
                    }
                };
                (this_var, this_rep)
            }
            &NExpr::Cast(cast_op, ref expr) => {
                let this_var = self.get_new_uvar_numtree();
                let (inner_var, inner_rep) = self.infer_var_num_tree(expr, scope)?;
                let m_rep = cast_op.out_rep;
                let cast_rep = NumRep::Concrete(m_rep);
                if inner_rep.is_auto() {
                    // not yet known; see `pending_cast_defaults`
                    self.check_var_is_numeric(inner_var)?;
                    self.pending_cast_defaults.push((inner_var, cast_rep));
                }
                self.unify_var_rep(this_var, cast_rep)?;
                (this_var, cast_rep)
            }
        };
        Ok((top_var, top_rep))
    }

    /// Given a NumRep, attempts to unify its implied type with the metavariable.
    ///
    /// Will only fail for `NumRep::Auto` when the the variable has non-numeric constraints already
    fn unify_var_rep(&mut self, var: UVar, rep: NumRep) -> TCResult<()> {
        if rep.is_auto() {
            self.check_var_is_numeric(var)?;
            return Ok(());
        }
        let t = UType::Int(IntType::Prim(PrimInt::try_from(rep).unwrap()));
        self.unify_var_utype(var, Rc::new(t))
    }

    fn check_var_is_numeric(&self, var: UVar) -> TCResult<()> {
        let var0 = self.get_canonical_uvar(var);
        let cx = &self.constraints[var0.0];
        match cx {
            Constraints::Indefinite => {}
            Constraints::Variant(..) => return Err(TCErrorKind::NonNumeric(var, cx.clone()).into()),
            Constraints::Invariant(c) => match c {
                Constraint::Equiv(ut) => match ut.as_ref() {
                    UType::Empty => {
                        log::warn!("check_var_is_numeric: {var} ~ Empty");
                    }
                    UType::Hole => {
                        log::warn!("check_var_is_numeric: {var} ~ Hole");
                    }
                    UType::Var(v) => {
                        unreachable!(
                            "var-var equivalence should have been aliased instead: {var} -> {var0} ~ {v}"
                        )
                    }
                    UType::Int(..) => {}
                    UType::Base(b) if b.is_numeric() => {}
                    _ => return Err(TCErrorKind::NonNumeric(var, cx.clone()).into()),
                },
                Constraint::Elem(bs) => match bs {
                    BaseSet::Single(b) if b.is_numeric() => {}
                    BaseSet::U(set) if !set.is_empty() => {}
                    BaseSet::U(set) => {
                        log::warn!("check_var_is_numeric: {var} ~ {set}");
                    }
                    _ => return Err(TCErrorKind::NonNumeric(var, cx.clone()).into()),
                },
                Constraint::Proj(_proj) => {
                    return Err(TCErrorKind::NonNumeric(var, cx.clone()).into());
                }
                // read as `Elem(BaseSet::UAny)` until decided
                Constraint::NumTree(..) | Constraint::OrdKey => {}
            },
        }
        Ok(())
    }

    /// Speculatively determines the `NumRep` corresponding to the type of a meta-variable.
    ///
    /// If a single solution is not found, returns `NumRep::Auto`.
    fn get_var_numrep(&self, uv: UVar) -> TCResult<NumRep> {
        let var = self.get_canonical_uvar(uv);
        let cx = &self.constraints[var.0];
        match cx {
            Constraints::Indefinite => Ok(NumRep::Auto),
            Constraints::Variant(_id) => Err(TCErrorKind::NonNumeric(uv, cx.clone()).into()),
            Constraints::Invariant(c) => match c {
                Constraint::Equiv(ut) => match ut.as_ref() {
                    UType::Empty => {
                        log::warn!("get_var_numrep: {uv} ~ Empty");
                        Ok(NumRep::Auto)
                    }
                    UType::Hole => {
                        log::warn!("get_var_numrep: {uv} ~ Hole");
                        Ok(NumRep::Auto)
                    }
                    UType::ViewObj => Err(TCErrorKind::NonNumeric(uv, cx.clone()).into()),
                    UType::Var(uvar) => {
                        log::warn!("get_var_numrep: {uv} -> {var} ~ Var({uvar})");
                        if *uvar == var {
                            unreachable!("canonical uvar {var} equated to itself");
                        } else if self.get_canonical_uvar(*uvar) == var {
                            unreachable!(
                                "canonical uvar {var} equated to member of its own alias-group ({uvar})"
                            );
                        } else {
                            unreachable!(
                                "get_var_numrep: {uv} ~ Var({uvar}) (not in its alias-group)"
                            );
                        }
                    }
                    UType::Base(bt) => match bt {
                        BaseType::Char | BaseType::Bool => {
                            Err(TCErrorKind::NonNumeric(uv, cx.clone()).into())
                        }
                        _ => {
                            // unwrap is safe because char and bool are precluded already
                            let pt = PrimInt::try_from(*bt).unwrap();
                            let rep = MachineRep::from(pt);
                            Ok(NumRep::Concrete(rep))
                        }
                    },
                    UType::Tuple(..)
                    | UType::Record(..)
                    | UType::Seq(..)
                    | UType::Option(..)
                    | UType::PhantomData(..) => Err(TCErrorKind::NonNumeric(uv, cx.clone()).into()),
                    UType::Int(it) => Ok(NumRep::Concrete(it.to_prim().into())),
                },
                Constraint::Elem(bs) => match bs {
                    BaseSet::Single(bt) => {
                        let prim = PrimInt::try_from(*bt)
                            .map_err(|_| TCErrorKind::NonNumeric(uv, cx.clone()))?;
                        let rep = MachineRep::from(prim);
                        Ok(NumRep::Concrete(rep))
                    }
                    BaseSet::U(set) => match set.as_singleton() {
                        Some(bt) => {
                            // Uintset only contains numeric base-types, so this unwrap is safe
                            let prim = PrimInt::try_from(bt).unwrap();
                            let rep = MachineRep::from(prim);
                            Ok(NumRep::Concrete(rep))
                        }
                        None => {
                            if set.is_empty() {
                                Err(TCErrorKind::NoSolution(uv).into())
                            } else {
                                log::info!(
                                    "get_var_numrep: {uv} ~ Elem({set}) has multiple potential solutions, inferring Auto"
                                );
                                Ok(NumRep::Auto)
                            }
                        }
                    },
                },
                Constraint::Proj(..) => Err(TCErrorKind::NonNumeric(uv, cx.clone()).into()),
                // read as `Elem(BaseSet::UAny)` until decided, which has several solutions
                Constraint::OrdKey => Ok(NumRep::Auto),
                Constraint::NumTree(is) => match is {
                    IntSet::Single(pt) => {
                        let rep = MachineRep::from(*pt);
                        Ok(NumRep::Concrete(rep))
                    }
                    IntSet::Z(set) => match set.as_singleton() {
                        Some(pt) => {
                            let rep = MachineRep::from(pt);
                            Ok(NumRep::Concrete(rep))
                        }
                        None => {
                            if set.is_empty() {
                                Err(TCErrorKind::NoSolution(uv).into())
                            } else {
                                log::info!(
                                    "get_var_numrep: {uv} ~ NumTree({set:?}) has multiple potential solutions, inferring Auto"
                                );
                                Ok(NumRep::Auto)
                            }
                        }
                    },
                },
            },
        }
    }

    fn infer_vars_expr_lambda<'a>(
        &mut self,
        expr: &Expr,
        scope: &'a UScope<'a>,
    ) -> TCResult<(UVar, UVar)> {
        match expr {
            Expr::Lambda(head, body) => {
                let head_var = self.get_new_uvar();
                let body_scope = USingleScope::new(scope, head, head_var);
                let body_var = self.infer_var_expr(body.as_ref(), &UScope::Single(body_scope))?;

                Ok((head_var, body_var))
            }
            _ => unreachable!("infer_utype_expr_lambda: unexpected non-lambda expr {expr:?}"),
        }
    }

    /// Attempt to substitute a variable for a VType with at least one more level of refinement
    ///
    /// If there is no possible direct substitution for a VType (i.e. no known constraints),
    /// or multiple possible non-base solutions that cannot be easily tie-broken, returns Ok(None).
    ///
    /// If the only possible refinement would be the identity transformation modulo aliasing, likewise returns
    /// Ok(None).
    ///
    /// If an occurs check fails, returns the corresponding `Err(_)` value.
    ///
    /// Otherwise, returns `Ok(Some(t))` where `t` is a UType other than UType::Var(_) on `v` or an alias thereof
    pub(crate) fn substitute_uvar_vtype(&self, v: UVar) -> Result<Option<VType>, TCError> {
        self.occurs(v)?;
        Ok(match &self.constraints[self.get_canonical_uvar(v).0] {
            Constraints::Indefinite => None,
            Constraints::Variant(vmid) => Some(VType::IndefiniteUnion(*vmid)),
            Constraints::Invariant(c) => match c {
                Constraint::Equiv(ut) => Some(self.to_whnf_vtype(ut.clone())),
                Constraint::Elem(bs) => Some(VType::Base(*bs)),
                Constraint::OrdKey => Some(VType::Base(BaseSet::UAny)),
                Constraint::NumTree(is) => Some(VType::Int(*is)),
                Constraint::Proj(ps) => Some(self.proj_shape_to_vtype(ps)),
            },
        })
    }
}
// !SECTION

// SECTION - low-level methods dealing with UVar aliasing concerns
impl TypeChecker {
    /// Performs re-aliasing, recanonicalization, and any other constraint propagation as necessary,
    /// to establish direct equality requirements between two external variables
    ///
    /// Returns the canonical external variable that both `ext1` and `ext2` should now be aliased
    /// with.
    #[cfg(any())]
    fn unify_tree_var_pair(&mut self, ext1: TVar, ext2: TVar) -> TCResult<TVar> {
        self.sub_extension.resolve_alias(ext1, ext2)?;
        Ok(self.sub_extension.get_canonical_treevar(ext1))
    }

    /// Performs re-aliasing, recanonicalization, constraint propagation, and constraint unification
    /// to establish direct equality requirements between two meta-variables.
    fn unify_var_pair(&mut self, v1: UVar, v2: UVar) -> TCResult<&Constraints> {
        if v1 == v2 {
            return Ok(&self.constraints[v1.0]);
        }

        // short-circuit if already equated
        match (&self.aliases[v1.0], &self.aliases[v2.0]) {
            (Alias::Ground, Alias::Ground) => {
                if v1 < v2 {
                    unsafe {
                        self.repoint(v1.0, v2.0);
                        self.transfer_constraints(v1.0, v2.0)
                    }
                } else {
                    unsafe {
                        self.repoint(v2.0, v1.0);
                        self.transfer_constraints(v2.0, v1.0)
                    }
                }
            }
            (Alias::Ground, &Alias::BackRef(can_ix)) if v1.0 > can_ix => unsafe {
                self.repoint(can_ix, v1.0);
                self.transfer_constraints(can_ix, v1.0)
            },
            (Alias::Ground, &Alias::BackRef(can_ix)) if v1.0 < can_ix => {
                debug_assert!(
                    self.aliases[can_ix].is_canonical_nonempty(),
                    "half-alias ?{can_ix}-|<-{v2}"
                );
                debug_assert!(
                    !self.aliases[can_ix].contains_fwd_ref(v1.0),
                    "retrograde half-aliased 'forward' ref ?{can_ix}->|-{v1}"
                );
                unsafe { self.recanonicalize(v1.0, can_ix) }
            }
            (Alias::Ground, &Alias::BackRef(_can_ix)) => {
                unreachable!("unexpected half-alias {v1}-|<-{v2}");
            }
            (&Alias::BackRef(can_ix), Alias::Ground) if v2.0 > can_ix => unsafe {
                self.repoint(can_ix, v2.0);
                self.transfer_constraints(can_ix, v2.0)
            },
            (&Alias::BackRef(can_ix), Alias::Ground) if v2.0 < can_ix => {
                debug_assert!(
                    self.aliases[can_ix].is_canonical_nonempty(),
                    "half-alias ?{can_ix}-|<-{v1}"
                );
                debug_assert!(
                    !self.aliases[can_ix].contains_fwd_ref(v2.0),
                    "retrograde half-aliased 'forward' ref ?{can_ix}->|-{v2}"
                );
                unsafe { self.recanonicalize(v2.0, can_ix) }
            }
            (&Alias::BackRef(_can_ix), Alias::Ground) => {
                unreachable!("unexpected half-alias {v2}-|<-{v1}");
            }
            (Alias::Ground, Alias::Canonical(_)) => {
                if v1.0 < v2.0 {
                    debug_assert!(
                        !self.aliases[v2.0].contains_fwd_ref(v1.0),
                        "retrograde half-aliased 'forward' ref {v2}->|-{v1}"
                    );
                    unsafe { self.recanonicalize(v1.0, v2.0) }
                } else {
                    unsafe {
                        self.repoint(v2.0, v1.0);
                        self.transfer_constraints(v2.0, v1.0)
                    }
                }
            }
            (Alias::Canonical(_), Alias::Ground) => {
                if v2.0 < v1.0 {
                    debug_assert!(
                        !self.aliases[v1.0].contains_fwd_ref(v2.0),
                        "retrograde half-aliased 'forward' ref {v1}->|-{v2}"
                    );
                    unsafe { self.recanonicalize(v2.0, v1.0) }
                } else {
                    unsafe {
                        self.repoint(v1.0, v2.0);
                        self.transfer_constraints(v1.0, v2.0)
                    }
                }
            }
            (&Alias::BackRef(ix1), &Alias::BackRef(ix2)) if ix1 < ix2 => unsafe {
                self.recanonicalize(ix1, ix2)
            },
            (&Alias::BackRef(ix1), &Alias::BackRef(ix2)) if ix2 < ix1 => unsafe {
                self.recanonicalize(ix2, ix1)
            },
            (&Alias::BackRef(ix), &Alias::BackRef(_ix)) => {
                // the two are equal so nothing needs to be changed; we will check both are forward-aliased, however
                let common = &self.aliases[ix];
                debug_assert!(
                    common.contains_fwd_ref(v1.0),
                    "unexpected half-alias ?{ix}<-{v1}"
                );
                debug_assert!(
                    common.contains_fwd_ref(v2.0),
                    "unexpected half-alias ?{ix}<-{v2}"
                );
                Ok(&self.constraints[ix])
            }
            (a1 @ Alias::BackRef(tgt), a2 @ Alias::Canonical(fwd_refs)) => {
                let left = fwd_refs.contains(&v1.0);
                let right = *tgt == v2.0;

                match (left, right) {
                    (true, true) => {
                        return Ok(&self.constraints[v2.0]);
                    }
                    (true, false) | (false, true) => unreachable!(
                        "mismatched back- and forward-references for {v1} ({a1:?}) and {v2} ({a2:?})"
                    ),
                    (false, false) => (),
                }

                let ix1 = *tgt;
                let ix2 = v2.0;

                // check not the actual indices, but the canonical indices for tie-breaking
                if ix1 < ix2 {
                    unsafe { self.recanonicalize(ix1, ix2) }
                } else {
                    unsafe { self.recanonicalize(ix2, ix1) }
                }
            }
            (a1 @ Alias::Canonical(fwd_refs), a2 @ Alias::BackRef(tgt)) => {
                let left = fwd_refs.contains(&v2.0);
                let right = *tgt == v1.0;

                match (left, right) {
                    (true, true) => {
                        return Ok(&self.constraints[v1.0]);
                    }
                    (true, false) | (false, true) => unreachable!(
                        "mismatched forward- and back-references for {v1} ({a1:?}) and {v2} ({a2:?})"
                    ),
                    (false, false) => (),
                }

                let ix1 = v1.0;
                let ix2 = *tgt;

                // check not the actual indices, but the canonical indices for tie-breaking
                if ix1 < ix2 {
                    unsafe { self.recanonicalize(ix1, ix2) }
                } else {
                    unsafe { self.recanonicalize(ix2, ix1) }
                }
            }
            (Alias::Canonical(_), Alias::Canonical(_)) => {
                if v1 < v2 {
                    unsafe { self.recanonicalize(v1.0, v2.0) }
                } else {
                    unsafe { self.recanonicalize(v2.0, v1.0) }
                }
            }
        }
    }

    /// Modifies the aliasing table of `self` so that the alias stored at `a1` is canonical and takes over
    /// the old status of canonical `a2`, modifying its back-references and unifying with its constraints
    ///
    /// # Safety
    ///
    /// As this method is designed to be internal with a specific singular use-case, there are a number of preconditions that must either be
    /// assumed or asserted, in order to ensure that the call is sound and valid. These preconditions are numerous enough to merit unsafe status for
    /// the call to this method, at least as a temporary linting-helper, to avoid unguarded calls from neutral contexts.
    ///
    /// Preconditions:
    /// - `a1 < a2`
    /// - `a1` has no back-references, and is allowed (but not required) to have forward-references
    /// - `a2` has no back-references, and is allowed (but not required) to have forward-references
    unsafe fn recanonicalize(&mut self, a1: usize, a2: usize) -> TCResult<&Constraints> {
        let tmp = self.aliases[a2].set_backref(a1);
        let iter = tmp.iter_fwd_refs();
        for a in iter {
            assert!(
                !self.aliases[a1].contains_fwd_ref(a),
                "forward ref of ?{a2} is also a forward ref of ?{a1}, somehow"
            );
            unsafe { self.repoint(a1, a) };
        }
        self.aliases[a1].add_forward_ref(a2);
        let _tmp = ("recanonicalize", UVar(a1), UVar(a2));
        Ok(try_with!( unsafe { self.transfer_constraints(a1, a2) } => _tmp))
    }

    /// Rewrites the aliasing of `self` so that `lo<->hi` is enforced, without any other changes.
    ///
    /// Assumes that this aliasing does not exist already, and may cause unexpected but not undefined behavior
    /// if called in a context that does not check certain preconditions.
    ///
    /// # Safety
    ///
    /// Like [`Self::recanonicalize`], this method is niche enough to not be suitable for calls in a neutral context,
    /// and may be marked safe after code stabilizes. Otherwise it is not known to lead to any UB.
    /// guards are enforced in advance.
    unsafe fn repoint(&mut self, lo: usize, hi: usize) {
        self.aliases[hi].set_backref(lo);
        self.aliases[lo].add_forward_ref(hi);
    }

    /// Ensures that all constraints on `a2` are inherited by `a1`, with the reverse occurring as a side-effect.
    ///
    /// # Safety
    ///
    /// While no inherently unsafe functions are called, the caller must ensure that certain preconditions are met,
    ///
    unsafe fn transfer_constraints(&mut self, a1: usize, a2: usize) -> TCResult<&Constraints> {
        let v1 = UVar(a1);
        let v2 = UVar(a2);
        if v1 == v2 {
            return Ok(&self.constraints[v1.0]);
        }

        match (&self.constraints[v1.0], &self.constraints[v2.0]) {
            (Constraints::Indefinite, Constraints::Indefinite) => Ok(&Constraints::Indefinite),
            (Constraints::Indefinite, _) => Ok(self.replace_constraints_from_index(v1.0, v2.0)),
            (_, Constraints::Indefinite) => Ok(self.replace_constraints_from_index(v2.0, v1.0)),
            (Constraints::Variant(vmid1), Constraints::Variant(vmid2)) => {
                let _ = self.unify_varmaps(v1, *vmid1, v2, *vmid2)?;
                Ok(&self.constraints[v1.0])
            }
            // A vacuous constraint (`Equiv` of `Hole` or `Empty`, the type of `Format::Fail`) is
            // equivalent to `Indefinite`, so these mirror the `Indefinite` arms above: the
            // union is copied onto the vacuous side, which (as the canonical variable, when it
            // is `v1`) would otherwise keep `Empty` and lose the union.
            (Constraints::Variant(vmid), Constraints::Invariant(c)) => {
                if c.is_vacuous() {
                    Ok(self.replace_constraints_from_index(v2.0, v1.0))
                } else {
                    Err(TCErrorKind::VarianceMismatch(
                        Ord::min(v1, v2),
                        *vmid,
                        self.varmaps.get_varmap(*vmid).clone(),
                        c.clone(),
                        Polarity::PriorVariant,
                    )
                    .into())
                }
            }
            (Constraints::Invariant(c), Constraints::Variant(vmid)) => {
                if c.is_vacuous() {
                    Ok(self.replace_constraints_from_index(v1.0, v2.0))
                } else {
                    Err(TCErrorKind::VarianceMismatch(
                        Ord::min(v1, v2),
                        *vmid,
                        self.varmaps.get_varmap(*vmid).clone(),
                        c.clone(),
                        Polarity::PriorInvariant,
                    )
                    .into())
                }
            }
            (Constraints::Invariant(c1), Constraints::Invariant(c2)) => {
                let _tmp = ("transfer_constraints", UVar(a1), UVar(a2));
                let c0 = try_with!(self.unify_constraint_pair(c1.clone(), c2.clone()) => _tmp);
                let _ =
                    self.replace_constraints_with_value(v1.0, Constraints::Invariant(c0.clone()));
                let _ = self.replace_constraints_with_value(v2.0, Constraints::Invariant(c0));
                Ok(&self.constraints[v1.0])
            }
        }
    }

    /// Overwrites the [`Constraints`] at the specified index `tgt_ix` with the immediate value at the specified index `src_ix`, returning
    /// an up-to-date reference to the value at the rewritten index.
    #[must_use]
    fn replace_constraints_from_index(&mut self, tgt_ix: usize, src_ix: usize) -> &Constraints {
        assert_ne!(tgt_ix, src_ix);
        let val = self.constraints[src_ix].clone();
        self.replace_constraints_with_value(tgt_ix, val)
    }

    /// Overwrites the constraints at the specified index with the provided value, returning
    /// an up-to-date reference to the target-indexed [`Constraints`]` element.
    #[must_use]
    fn replace_constraints_with_value(&mut self, ix: usize, val: Constraints) -> &Constraints {
        self.constraints[ix] = val;
        &self.constraints[ix]
    }

    pub fn get_canonical_uvar(&self, v: UVar) -> UVar {
        match self.aliases[v.0] {
            Alias::Canonical(_) | Alias::Ground => v,
            Alias::BackRef(ix) => UVar(ix),
        }
    }

    /// Public interface for [`SubExtension::get_canonical_treevar`].
    #[cfg(any())]
    pub fn get_canonical_treevar(&self, ext_v: TVar) -> TVar {
        self.sub_extension.get_canonical_treevar(ext_v)
    }

    /// Checks whether two UVars are equated via aliasing.
    ///
    /// Returns true for implicit reflexive aliasing, as well as direct referential aliasing.
    fn is_aliased(&self, v: UVar, v1: UVar) -> bool {
        if v == v1 {
            return true;
        }

        let a = &self.aliases[v.0];
        let a1 = &self.aliases[v1.0];

        match (a, a1) {
            (Alias::Ground, _) | (_, Alias::Ground) => false,
            (Alias::BackRef(tgt1), Alias::BackRef(tgt2)) => tgt1 == tgt2,
            (Alias::BackRef(tgt), Alias::Canonical(..)) => *tgt == v1.0,
            (Alias::Canonical(..), Alias::BackRef(tgt)) => *tgt == v.0,
            (Alias::Canonical(_), Alias::Canonical(_)) => false,
        }
    }
}
// !SECTION

// SECTION - interface between the typechecker and the rest of the crate
impl TypeChecker {
    pub(crate) fn infer_var_format_union(
        &mut self,
        branches: &[Format],
        ctxt: Ctxt<'_>,
    ) -> TCResult<UVar> {
        let newvar = self.get_new_uvar();

        for f in branches {
            match f {
                Format::Variant(lbl, inner) => {
                    let typ = self.infer_utype_format(inner.as_ref(), ctxt)?;
                    self.add_uvar_variant(newvar, lbl.clone(), typ)?;
                }
                other => {
                    let branch_type = self.infer_utype_format(other, ctxt)?;
                    self.unify_var_utype(newvar, branch_type)?;
                }
            }
        }
        Ok(newvar)
    }

    /// Assigns new meta-variables and simple constraints for a format, and returns the novel toplevel UVar
    pub(crate) fn infer_var_format(&mut self, f: &Format, ctxt: Ctxt<'_>) -> TCResult<UVar> {
        match f {
            Format::Phantom(inner) => {
                let newvar = self.get_new_uvar();
                let inner_var = self.infer_var_format(inner, ctxt)?;
                self.unify_var_utype(newvar, Rc::new(UType::PhantomData(inner_var.into())))?;
                Ok(newvar)
            }
            Format::ItemVar(level, args, views) => {
                let newvar = self.get_new_uvar();
                let level_var = if !args.is_empty() || !views.is_empty() {
                    let mut arg_scope = UMultiScope::new(ctxt.scope);
                    let mut view_scope = ViewMultiScope::new(&ctxt.views);
                    let expected = ctxt.module.get_args(*level);
                    for ((lbl, vt), arg) in Iterator::zip(expected.iter(), args.iter()) {
                        let v_arg = self.infer_var_expr(arg, ctxt.scope)?;
                        arg_scope.push(lbl.clone(), v_arg);
                        self.unify_var_valuetype(v_arg, vt)?;
                    }
                    let expected = ctxt.module.get_view_args(*level);
                    for (lbl, view_x) in Iterator::zip(expected.iter(), views.iter()) {
                        self.traverse_view_expr(view_x, ctxt)?;
                        view_scope.push_view(lbl.clone());
                    }
                    let new_scope = UScope::Multi(&arg_scope);
                    let tmp = ctxt.with_scope(&new_scope);
                    let new_ctxt = tmp.with_view_bindings(&view_scope);
                    self.infer_var_format_level(*level, new_ctxt, Some(newvar))?
                } else {
                    self.infer_var_format_level(*level, ctxt, Some(newvar))?
                };
                self.unify_var_pair(newvar, level_var)?;
                Ok(newvar)
            }
            Format::RecVar(_) => unreachable!(
                "Format::RecVar is rewritten to ItemVar at batch registration; never appears in a stored Format"
            ),
            Format::ForEach(expr, lbl, inner) => {
                let newvar = self.get_new_uvar();
                let v_expr = self.infer_var_expr(expr, ctxt.scope)?;
                let v_elem = self.get_new_uvar();
                self.unify_var_proj_elem(v_expr, v_elem)?;
                let new_scope = UScope::Single(USingleScope::new(ctxt.scope, lbl, v_elem));
                let new_ctxt = ctxt.with_scope(&new_scope);
                let t_inner = self.infer_utype_format(inner.as_ref(), new_ctxt)?;
                self.unify_var_utype(newvar, Rc::new(UType::seq(t_inner)))?;
                Ok(newvar)
            }
            Format::FailWith(_) => Ok(self.init_var_simple(UType::Empty)?.0),
            Format::SkipRemainder | Format::EndOfInput | Format::Align(_) => {
                Ok(self.init_var_simple(UType::UNIT)?.0)
            }
            Format::DecodeBytes(expr, inner) => {
                let newvar = self.get_new_uvar();

                let v_expr = self.infer_var_expr(expr, ctxt.scope)?;
                let v_inner = self.infer_var_format(inner.as_ref(), ctxt)?;

                // we can only apply DecodeBytes to expressions of type `Seq(U8)`.
                self.unify_var_utype(
                    v_expr,
                    Rc::new(UType::seq(Rc::new(UType::Base(BaseType::U8)))),
                )?;

                // provided the previous unification succeeded, our output type is equivalent to the inferred type of the inner format
                self.unify_var_pair(newvar, v_inner)?;

                Ok(newvar)
            }
            Format::ParseFromView(view, inner) => {
                let newvar = self.get_new_uvar();

                // view requires discovery but will always have View-kind
                self.traverse_view_expr(view, ctxt)?;

                // infer inner-format type and equate it with newvar
                let v_inner = self.infer_var_format(inner.as_ref(), ctxt)?;
                self.unify_var_pair(newvar, v_inner)?;

                Ok(newvar)
            }
            Format::Byte(_set) => {
                // REVIEW - is there a better approach when matching an empty set of bytes?
                if _set.is_empty() {
                    Ok(self.init_var_simple(UType::Empty)?.0)
                } else {
                    Ok(self.init_var_simple(UType::Base(BaseType::U8))?.0)
                }
            }
            Format::Variant(cname, inner) => {
                let newvar = self.get_new_uvar();
                let t_inner = self.infer_utype_format(inner.as_ref(), ctxt)?;
                self.add_uvar_variant(newvar, cname.clone(), t_inner)?;
                Ok(newvar)
            }
            Format::Union(branches) | Format::UnionNondet(branches) => {
                let newvar = self.infer_var_format_union(branches, ctxt)?;
                Ok(newvar)
            }
            Format::Tuple(ts) => {
                let newvar = self.get_new_uvar();
                let mut uts = Vec::with_capacity(ts.len());
                for t in ts {
                    uts.push(self.infer_utype_format(t, ctxt)?);
                }
                self.unify_var_utype(newvar, Rc::new(UType::Tuple(uts)))?;
                Ok(newvar)
            }
            Format::Sequence(ts) => {
                let newvar = self.get_new_uvar();
                let elem_v = self.get_new_uvar();
                for t in ts {
                    let v = self.infer_var_format(t, ctxt)?;
                    self.unify_var_pair(elem_v, v)?;
                }
                self.unify_var_utype(newvar, Rc::new(UType::seq(Rc::new(UType::Var(elem_v)))))?;
                Ok(newvar)
            }
            Format::Repeat(inner) | Format::Repeat1(inner) => {
                let newvar = self.get_new_uvar();
                let t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(newvar, Rc::new(UType::seq(t)))?;
                Ok(newvar)
            }
            Format::RepeatCount(n, inner) => {
                let newvar = self.get_new_uvar();
                let n_type = self.infer_utype_expr(n, ctxt.scope)?;
                // NOTE - we don't care about the constraint, only whether it was successfully computed
                let _constraint = self.unify_utype_baseset(n_type, BaseSet::UAny)?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(newvar, Rc::new(UType::seq(inner_t)))?;
                Ok(newvar)
            }
            Format::RepeatBetween(_range, inner) => {
                let newvar = self.get_new_uvar();
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(newvar, Rc::new(UType::seq(inner_t)))?;
                Ok(newvar)
            }
            Format::RepeatUntilLast(f, inner) => {
                let newvar = self.get_new_uvar();
                let (in_var, out_var) = self.infer_vars_expr_lambda(f, ctxt.scope)?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(in_var, inner_t.clone())?;
                self.unify_var_utype(out_var, Rc::new(UType::Base(BaseType::Bool)))?;
                self.unify_var_utype(newvar, Rc::new(UType::seq(inner_t)))?;
                Ok(newvar)
            }
            Format::RepeatUntilSeq(f, inner) => {
                let newvar = self.get_new_uvar();
                let (in_var, out_var) = self.infer_vars_expr_lambda(f, ctxt.scope)?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(in_var, Rc::new(UType::seq(inner_t.clone())))?;
                self.unify_var_utype(out_var, Rc::new(UType::Base(BaseType::Bool)))?;
                self.unify_var_utype(newvar, Rc::new(UType::seq(inner_t)))?;
                Ok(newvar)
            }
            Format::AccumUntil(lambda_acc_seq, lambda_acc_elt, init_acc, vt_acc, inner) => {
                // NOTE - ((acc, [x]) -> bool) -> ((acc. x) -> acc) -> acc -> Vt(acc) -> x -> (acc, [x])
                let newvar = self.get_new_uvar();
                let (acc_seq_var, done_var) =
                    self.infer_vars_expr_lambda(lambda_acc_seq, ctxt.scope)?;
                let (acc_elt_var, update_var) =
                    self.infer_vars_expr_lambda(lambda_acc_elt, ctxt.scope)?;
                let acc_var = self.infer_var_expr(init_acc, ctxt.scope)?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;

                // establish known equivalences

                // Initial accumulator value has the declared type
                self.unify_var_valuetype(acc_var, vt_acc.as_ref())?;

                // terminal predicate is (acc, [x]) -> bool
                self.unify_var_utype(
                    acc_seq_var,
                    Rc::new(UType::tuple([
                        UType::Var(acc_var),
                        UType::seq(inner_t.clone()),
                    ])),
                )?;
                self.unify_var_utype(done_var, Rc::new(UType::Base(BaseType::Bool)))?;

                // update function is (acc, x) -> acc
                self.unify_var_utype(
                    acc_elt_var,
                    Rc::new(UType::tuple([UType::Var(acc_var), (*inner_t).clone()])),
                )?;
                self.unify_var_pair(update_var, acc_var)?;

                // assign correct type to newvar
                self.unify_var_pair(newvar, acc_seq_var)?;
                Ok(newvar)
            }
            Format::Maybe(cond, inner) => {
                let newvar = self.get_new_uvar();
                let cond_var = self.infer_var_expr(cond, ctxt.scope)?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(cond_var, Rc::new(UType::Base(BaseType::Bool)))?;
                self.unify_var_utype(newvar, Rc::new(UType::Option(inner_t)))?;
                Ok(newvar)
            }
            Format::Peek(peek) => {
                let newvar = self.get_new_uvar();
                let peek_t = self.infer_utype_format(peek, ctxt)?;
                self.unify_var_utype(newvar, peek_t)?;
                Ok(newvar)
            }
            Format::SkipTo(inner) => {
                // (count, value), with `count` typed as `Format::Pos` is
                let newvar = self.get_new_uvar();
                let count_var = self.get_new_uvar();
                self.unify_var_baseset(
                    count_var,
                    BaseSet::U(UintSet::any_default(BitWidth::Bits64)),
                )?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(
                    newvar,
                    Rc::new(UType::Tuple(vec![Rc::new(UType::Var(count_var)), inner_t])),
                )?;
                Ok(newvar)
            }
            Format::PeekNot(peek) => {
                let newvar = self.init_var_simple(UType::UNIT)?.0;
                let _peek_t = self.infer_utype_format(peek, ctxt)?;
                Ok(newvar)
            }
            Format::Slice(sz, inner) => {
                let newvar = self.get_new_uvar();
                let sz_t = self.infer_utype_expr(sz, ctxt.scope)?;
                self.unify_utype_baseset(sz_t, BaseSet::UAny32)?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(newvar, inner_t)?;
                Ok(newvar)
            }
            Format::Bits(inner) => {
                let newvar = self.get_new_uvar();
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(newvar, inner_t)?;
                Ok(newvar)
            }
            Format::WithRelativeOffset(addr, offs, inner) => {
                let newvar = self.get_new_uvar();
                let addr_var = self.infer_var_expr(addr, ctxt.scope)?;
                let offs_var = self.infer_var_expr(offs, ctxt.scope)?;
                self.unify_var_baseset(addr_var, BaseSet::UAny32)?;
                self.unify_var_baseset(offs_var, BaseSet::UAny32)?;
                // REVIEW - without unification below, the current implementation fails to resolve unique solutions for at least one metavariable
                self.unify_var_pair(addr_var, offs_var)?;
                let inner_t = self.infer_utype_format(inner, ctxt)?;
                self.unify_var_utype(newvar, inner_t)?;
                Ok(newvar)
            }
            Format::Map(inner, f) => {
                let newvar = self.get_new_uvar();
                let inner_t = self.infer_utype_format(inner, ctxt)?;

                let (in_v, out_var) = self.infer_vars_expr_lambda(f, ctxt.scope)?;
                self.unify_var_utype(in_v, inner_t)?;
                self.unify_var_pair(newvar, out_var)?;
                Ok(newvar)
            }
            Format::Where(inner, cond) => {
                let newvar = self.get_new_uvar();
                let inner_t = self.infer_utype_format(inner, ctxt)?;

                let (in_v, out_var) = self.infer_vars_expr_lambda(cond.as_ref(), ctxt.scope)?;
                self.unify_var_pair(newvar, in_v)?;
                self.unify_var_utype(newvar, inner_t)?;
                self.unify_var_utype(out_var, Rc::new(UType::Base(BaseType::Bool)))?;
                Ok(newvar)
            }
            Format::Compute(x) => {
                let newvar = self.get_new_uvar();
                let xt = self.infer_utype_expr(x, ctxt.scope)?;
                self.unify_var_utype(newvar, xt)?;
                Ok(newvar)
            }
            Format::Let(lab, x, inner) => {
                let newvar = self.get_new_uvar();
                let xvar = self.infer_var_expr(x, ctxt.scope)?;
                let new_scope = UScope::Single(USingleScope::new(ctxt.scope, lab, xvar));
                let new_ctxt = ctxt.with_scope(&new_scope);
                let inner_t = self.infer_utype_format(inner, new_ctxt)?;
                self.unify_var_utype(newvar, inner_t)?;
                Ok(newvar)
            }
            Format::LetView(lab, inner) => {
                let newvar = self.get_new_uvar();
                let new_ctxt = ctxt.with_view_binding(lab);
                let inner_t = self.infer_utype_format(inner, new_ctxt)?;
                self.unify_var_utype(newvar, inner_t)?;
                Ok(newvar)
            }
            Format::Match(x, branches) => {
                let newvar = self.get_new_uvar();
                let tx = self.infer_utype_expr(x, ctxt.scope)?;
                for (pat, rhs) in branches.iter() {
                    self.unify_utype_format_match_case(tx.clone(), pat, newvar, rhs, ctxt)?;
                }
                Ok(newvar)
            }
            Format::Dynamic(lbl, dynf, inner) => {
                let newvar = self.get_new_uvar();
                let uv_dynf = self.infer_var_dyn_format(dynf, ctxt)?;
                let new_ctxt = ctxt.with_dyn_binding(lbl, uv_dynf);
                let inner_t = self.infer_utype_format(inner, new_ctxt)?;
                self.unify_var_utype(newvar, inner_t)?;
                Ok(newvar)
            }
            Format::Apply(label) => {
                let newvar = self.get_new_uvar();
                let uv_dynf = ctxt
                    .dyn_s
                    .get_dynf_var_by_name(label)
                    .unwrap_or_else(|| panic!("missing dynformat {label}"));
                self.unify_var_pair(newvar, uv_dynf)?;
                Ok(newvar)
            }
            Format::Pos => {
                let newvar = self.get_new_uvar();
                self.unify_var_baseset(newvar, BaseSet::U(UintSet::any_default(BitWidth::Bits64)))?;
                Ok(newvar)
            }
            Format::LetFormat(f0, name, f) => {
                let newvar = self.get_new_uvar();
                let f0_v = self.infer_var_format(f0, ctxt)?;
                let scope = UScope::Single(USingleScope::new(ctxt.scope, name, f0_v));
                let new_ctxt = ctxt.with_scope(&scope);
                let f_v = self.infer_var_format(f, new_ctxt)?;
                self.unify_var_pair(newvar, f_v)?;
                Ok(newvar)
            }
            Format::MonadSeq(f0, f) => {
                let newvar = self.get_new_uvar();
                let _f0_v = self.infer_var_format(f0, ctxt)?;
                let f_v = self.infer_var_format(f, ctxt)?;
                self.unify_var_pair(newvar, f_v)?;
                Ok(newvar)
            }
            Format::Hint(.., inner) => {
                let newvar = self.get_new_uvar();
                let inner_v = self.infer_var_format(inner, ctxt)?;
                self.unify_var_pair(newvar, inner_v)?;
                Ok(newvar)
            }
            #[cfg(feature = "format_enforce")]
            Format::Enforce(inner) => {
                let newvar = self.get_new_uvar();
                let inner_v = self.infer_var_format(inner, ctxt)?;
                self.unify_var_pair(newvar, inner_v)?;
                Ok(newvar)
            }
            Format::Permit(inner, dft) => {
                let newvar = self.get_new_uvar();
                let inner_v = self.infer_var_format(inner, ctxt)?;
                let dft_v = self.infer_var_expr(dft, ctxt.scope)?;
                self.unify_var_pair(newvar, inner_v)?;
                self.unify_var_pair(newvar, dft_v)?;
                Ok(newvar)
            }
            Format::LiftedOption(opt_f) => {
                let newvar = self.get_new_uvar();
                let inner_var = match opt_f {
                    None => self.get_new_uvar(),
                    Some(inner_f) => self.infer_var_format(inner_f, ctxt)?,
                };
                self.unify_var_utype(newvar, Rc::new(UType::Option(inner_var.into())))?;
                Ok(newvar)
            }
            Format::WithView(view, vf) => {
                let newvar = self.get_new_uvar();

                // fully explore the ViewExpr
                self.traverse_view_expr(view, ctxt)?;

                let vf_var = self.infer_var_view_format(vf, ctxt)?;
                self.unify_var_pair(newvar, vf_var)?;
                Ok(newvar)
            }
        }
    }

    pub(crate) fn infer_utype_format(
        &mut self,
        format: &Format,
        ctxt: Ctxt<'_>,
    ) -> TCResult<Rc<UType>> {
        let uv = self.infer_var_format(format, ctxt)?;
        Ok(uv.into())
    }

    /// Infers the type of `level`, which no call has reached, with its parameters bound to
    /// their declared types (as the `Format::ItemVar` arm would bind them to a call's
    /// arguments).
    fn infer_unreached_level(&mut self, level: usize, module: &FormatModule) -> TCResult<UVar> {
        let scope = UScope::Empty;
        let ctxt = Ctxt::new(module, &scope);
        let mut arg_scope = UMultiScope::new(&scope);
        for (lbl, vt) in module.get_args(level) {
            let v_arg = self.get_new_uvar();
            self.unify_var_valuetype(v_arg, vt)?;
            arg_scope.push(lbl.clone(), v_arg);
        }
        let level_scope = UScope::Multi(&arg_scope);
        self.infer_var_format_level(level, ctxt.with_scope(&level_scope), None)
    }

    /// Unifies each [`Self::pending_recs`] entry with its level's variable, inferring any level
    /// that hasn't been reached (which may add further entries).
    ///
    /// In [`Self::infer_module`], every level has been inferred by the time this runs, so it
    /// allocates no `UVar`s there and leaves the `Elaborator`'s lockstep count intact.
    fn resolve_pending_recs(&mut self, module: &FormatModule) -> TCResult<()> {
        while let Some((uv, level)) = self.pending_recs.pop() {
            let level_var = match self.level_vars.get(&level) {
                Some(&v) => v,
                None => self.infer_unreached_level(level, module)?,
            };
            self.unify_var_pair(uv, level_var)?;
        }
        Ok(())
    }

    /// Gives each [`Self::pending_cast_defaults`] operand that is still without a
    /// representation the representation of its cast. Allocates no `UVar`s.
    fn apply_cast_defaults(&mut self) -> TCResult<()> {
        for (uv, rep) in std::mem::take(&mut self.pending_cast_defaults) {
            if self.get_var_numrep(uv)?.is_auto() {
                self.unify_var_rep(uv, rep)?;
            }
        }
        Ok(())
    }

    pub(crate) fn infer_module(module: &FormatModule, top_format: &Format) -> TCResult<Self> {
        let mut this = Self::new();
        let scope = UScope::Empty;
        let ctxt = Ctxt::new(module, &scope);

        let mut unexplored = BTreeSet::from_iter(0..module.formats.len());

        let _ = this.infer_var_format(top_format, ctxt)?;
        let mut seen_levels = this.level_vars.keys().copied().collect::<BTreeSet<usize>>();
        for already_seen in seen_levels.iter() {
            unexplored.remove(already_seen);
        }

        loop {
            let Some(next_level) = unexplored.pop_first() else {
                break;
            };
            let var = this.infer_var_format(module.get_format(next_level), ctxt)?;
            // Record `next_level` (unreachable from `top_format`) as if it had been reached via `ItemVar`, so that
            // later references to it hit the cache in `infer_var_format_level` rather than re-inferring its body, and
            // so that `lookup_level_var` can find it. An entry may already exist if the body is self-referential
            // (via `Phantom`), in which case it is kept.
            //
            // NOTE - `Elaborator::elaborate_module` must record `t_formats` identically, or `UVar` allocation and
            // `Elaborator::next_index` will desynchronize.
            this.level_vars.entry(next_level).or_insert(var);
            let all_seen_levels = this.level_vars.keys().copied().collect::<BTreeSet<usize>>();
            for just_seen in all_seen_levels.difference(&seen_levels) {
                unexplored.remove(just_seen);
            }
            seen_levels = all_seen_levels;
        }
        this.resolve_pending_recs(module)?;
        this.apply_cast_defaults()?;
        this.check_unique_solutions()?;
        Ok(this)
    }

    /// Typechecks the recursive-batch members at `levels` of `module` (and every level they
    /// reference), and returns each member's type in the form registration's own inference
    /// (`FormatModule::infer_format_type`) gives a format, except that a reference back to a batch
    /// level whose type is still being expanded is [`ValueType::Rec`] rather than a placeholder
    /// (see [`Self::legacy_valuetype_var`]). Used by `FormatModule::infer_batch_types`.
    ///
    /// Unlike [`Self::infer_module`], this runs no `Elaborator` afterwards, so it checks only that
    /// a consistent typing exists: it does not require unique numeric solutions
    /// (`check_unique_solutions`), and it accepts recursive cycles through anonymous types
    /// (`nominal_cycles_only` unset), both of which only codegen needs.
    pub(crate) fn solve_batch_types(
        module: &FormatModule,
        levels: std::ops::Range<usize>,
    ) -> TCResult<Vec<ValueType>> {
        let mut this = Self::new();
        this.nominal_cycles_only = false;
        for level in levels.clone() {
            if this.level_vars.contains_key(&level) {
                // Already inferred, as the callee of an earlier member, with that call's
                // arguments bound to its parameters.
                continue;
            }
            // Not reached through any call yet, so its parameters are bound to their declared types
            this.infer_unreached_level(level, module)?;
        }
        this.resolve_pending_recs(module)?;
        this.apply_cast_defaults()?;

        let mut level_of: HashMap<UVar, Vec<usize>> = HashMap::new();
        for (&level, &uv) in this.level_vars.iter() {
            level_of
                .entry(this.get_canonical_uvar(uv))
                .or_default()
                .push(level);
        }
        let cx = LegacyCtxt {
            module,
            batch: levels.clone(),
            level_of,
        };
        Ok(levels
            .map(|level| {
                this.legacy_valuetype_var(this.level_vars[&level], &cx, &mut HashSet::new())
            })
            .collect())
    }

    /// Converts a solved `UType` into the `ValueType` registration's own inference would assign
    /// it. See [`Self::legacy_valuetype_var`].
    fn legacy_valuetype(
        &self,
        t: &UType,
        cx: &LegacyCtxt<'_>,
        expanding: &mut HashSet<UVar>,
    ) -> ValueType {
        match t {
            UType::Hole => ValueType::Any,
            UType::Empty => ValueType::Empty,
            UType::ViewObj => ValueType::ViewObj,
            &UType::Base(b) => ValueType::Base(b),
            &UType::Int(it) => ValueType::from(it),
            &UType::Var(uv) => self.legacy_valuetype_var(uv, cx, expanding),
            UType::Tuple(ts) => ValueType::Tuple(
                ts.iter()
                    .map(|t| self.legacy_valuetype(t, cx, expanding))
                    .collect(),
            ),
            UType::Record(fs) => ValueType::Record(
                fs.iter()
                    .map(|(lbl, t)| (lbl.clone(), self.legacy_valuetype(t, cx, expanding)))
                    .collect(),
            ),
            UType::Seq(t, _) => ValueType::Seq(Box::new(self.legacy_valuetype(t, cx, expanding))),
            UType::Option(t) => {
                ValueType::Option(Box::new(self.legacy_valuetype(t, cx, expanding)))
            }
            UType::PhantomData(t) => {
                ValueType::PhantomData(Box::new(self.legacy_valuetype(t, cx, expanding)))
            }
        }
    }

    /// Converts the solution of `uv` into the `ValueType` registration's own inference would
    /// assign it, given the levels in `cx`.
    ///
    /// Mirrors that inference's conventions rather than [`Self::reify`]'s:
    /// - an unconstrained variable is `Any`, as is one that is only known to have some tuple or
    ///   record projection;
    /// - a numeric variable whose candidate set is not a singleton is `NumericHole`, even where
    ///   the set has a default (highest-priority) solution;
    /// - a union keeps every branch, including any judged uninhabitable;
    /// - a level outside the batch is its registered type, as inlined by `ItemVar`.
    ///
    /// A batch level reached again while its own type is being expanded (in `expanding`) becomes
    /// [`ValueType::Rec`]; reached otherwise, it is expanded in place. Every cycle in the solution
    /// closes at a level's placeholder variable (see [`Self::infer_var_format_level`]), so this
    /// always terminates.
    fn legacy_valuetype_var(
        &self,
        uv: UVar,
        cx: &LegacyCtxt<'_>,
        expanding: &mut HashSet<UVar>,
    ) -> ValueType {
        let v = self.get_canonical_uvar(uv);
        if let Some(levels) = cx.level_of.get(&v) {
            match levels.iter().find(|level| cx.batch.contains(level)) {
                Some(&level) if expanding.contains(&v) => return ValueType::Rec(level),
                Some(_) => {}
                None => return cx.module.get_format_type(levels[0]).clone(),
            }
        }
        if !expanding.insert(v) {
            unreachable!("cycle through {v:?} does not pass through any batch level's variable");
        }
        let ret = match &self.constraints[v.0] {
            Constraints::Indefinite => ValueType::Any,
            Constraints::Variant(vmid) => ValueType::Union(
                self.varmaps
                    .get_varmap(*vmid)
                    .iter()
                    .map(|(lbl, t)| (lbl.clone(), self.legacy_valuetype(t, cx, expanding)))
                    .collect(),
            ),
            Constraints::Invariant(c) => match c {
                Constraint::Equiv(t) => self.legacy_valuetype(t, cx, expanding),
                &Constraint::Elem(BaseSet::Single(b)) => ValueType::Base(b),
                Constraint::Elem(BaseSet::U(us)) => us
                    .as_singleton()
                    .map_or(ValueType::NumericHole, ValueType::Base),
                Constraint::OrdKey => ValueType::NumericHole,
                &Constraint::NumTree(IntSet::Single(prim)) => ValueType::from(prim),
                Constraint::NumTree(IntSet::Z(zs)) => zs
                    .as_singleton()
                    .map_or(ValueType::NumericHole, ValueType::from),
                &Constraint::Proj(ProjShape::SeqOf(elem)) => {
                    ValueType::Seq(Box::new(self.legacy_valuetype_var(elem, cx, expanding)))
                }
                &Constraint::Proj(ProjShape::OptOf(param)) => {
                    ValueType::Option(Box::new(self.legacy_valuetype_var(param, cx, expanding)))
                }
                // Projected from, but with no type of its own, such as the value of a `Format::Fail`
                // (whose `Empty` is dropped by `unify_var_proj_index` and `unify_var_proj_field`)
                Constraint::Proj(ProjShape::TupleWith(..) | ProjShape::RecordWith(..)) => {
                    ValueType::Any
                }
            },
        };
        expanding.remove(&v);
        ret
    }

    /// Checks that every canonical variable with an `Elem` or `NumTree` constraint has a unique solution,
    /// so that [`TypeChecker::expand_var`] cannot fail on them during elaboration.
    fn check_unique_solutions(&self) -> TCResult<()> {
        for (ix, constraints) in self.constraints.iter().enumerate() {
            let v = UVar(ix);
            if self.get_canonical_uvar(v) != v {
                continue;
            }
            match constraints {
                Constraints::Invariant(Constraint::Elem(bs)) => {
                    bs.get_unique_solution(v)?;
                }
                // an undecided key, read as `Elem(BaseSet::UAny)` (which has no unique solution)
                Constraints::Invariant(Constraint::OrdKey) => {
                    BaseSet::UAny.get_unique_solution(v)?;
                }
                Constraints::Invariant(Constraint::NumTree(is)) => {
                    is.get_unique_solution(v)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn lookup_level_var(&self, level: usize) -> Option<UVar> {
        self.level_vars.get(&level).copied()
    }

    /// Attempt to fully solve a `UType` until all free meta-variables are replaced with concrete type-assignments
    ///
    /// Returns None if at least one meta-variable cannot be reduced without more information, or if any constraint
    /// is insoluble as-is.
    ///
    /// # Panics
    ///
    /// Will panic if any `UVar` has an unresolved record- or tuple- `ProjShape` constraint.
    pub(crate) fn reify(&self, t: Rc<UType>) -> Option<AugValueType> {
        self.reify_rec(t, &mut HashSet::new())
    }

    /// Low-level helper for [`TypeChecker::reify`] that additionally tracks which canonical
    /// [`UVar`]s are currently being expanded, so that a self-reference reached through a
    /// [`UType::PhantomData`] (the only way a `UType` graph can legitimately be cyclic, per
    /// `Format::Phantom`/`define_format_phantom_rec`) resolves to `None` instead of re-entering
    /// the same expansion without bound.
    fn reify_rec(&self, t: Rc<UType>, visiting: &mut HashSet<UVar>) -> Option<AugValueType> {
        match t.as_ref() {
            UType::Hole => {
                log::error!(
                    "attempted to reify a UType::Hole, which should have been erased by unification with any non-Hole type! This likely indicates a bug in the unification algorithm, or an attempt to reify a type before unification is complete."
                );
                None
            }
            UType::ViewObj => Some(AugValueType::ViewObj),
            &UType::Int(it) => Some(AugValueType::Int(it.to_prim())),
            &UType::Var(uv) => {
                let v = self.get_canonical_uvar(uv);
                if !visiting.insert(v) {
                    // `v` is already being expanded further up this same call-stack, i.e. we've
                    // gone all the way around a self-referential (`Phantom`-guarded) type - there
                    // is no finite `AugValueType` that can represent this, so give up cleanly
                    // rather than recursing forever.
                    return None;
                }
                let ret = match self.substitute_uvar_vtype(v) {
                    Ok(Some(t0)) => match t0 {
                        VType::Base(bs) => match bs.get_unique_solution(uv) {
                            Ok(b) => Some(AugValueType::from(b)),
                            Err(_e) => None,
                        },
                        VType::Int(is) => match is.get_unique_solution(uv) {
                            Ok(i) => Some(AugValueType::Int(i)),
                            Err(_e) => None,
                        },
                        VType::Abstract(ut) => self.reify_rec(ut, visiting),
                        VType::IndefiniteUnion(vmid) => self.reify_union(vmid, visiting),
                        VType::ImplicitRecord(..) | VType::ImplicitTuple(..) => unreachable!(
                            "Unsolved implicit Tuple or Record leftover from un-unified projection: {t0:?}"
                        ),
                    },
                    Err(_) => None,
                    Ok(None) => {
                        // substitute_uvar_utype returns none for assumed-partial union types, so handle that case proactively
                        match &self.constraints[v.0] {
                            Constraints::Variant(vmid) => self.reify_union(*vmid, visiting),
                            _ => None,
                        }
                    }
                };
                visiting.remove(&v);
                ret
            }
            &UType::Base(base_t) => Some(AugValueType::from(base_t)),
            UType::Empty => Some(AugValueType::Empty),
            UType::Tuple(ts) => {
                let mut vts = Vec::with_capacity(ts.len());
                for elt in ts.iter() {
                    vts.push(self.reify_rec(elt.clone(), visiting)?);
                }
                Some(AugValueType::Tuple(vts))
            }
            UType::Record(fs) => {
                let mut vfs = Vec::with_capacity(fs.len());
                for (lab, ft) in fs.iter() {
                    vfs.push((lab.clone(), self.reify_rec(ft.clone(), visiting)?));
                }
                Some(AugValueType::Record(vfs))
            }
            UType::Seq(t0, h) => Some(AugValueType::Seq(
                Box::new(self.reify_rec(t0.clone(), visiting)?),
                *h,
            )),
            UType::Option(t0) => Some(AugValueType::Option(Box::new(
                self.reify_rec(t0.clone(), visiting)?,
            ))),
            UType::PhantomData(t0) => Some(AugValueType::PhantomData(Box::new(
                self.reify_rec(t0.clone(), visiting)?,
            ))),
        }
    }

    fn reify_union(&self, vmid: VMId, visiting: &mut HashSet<UVar>) -> Option<AugValueType> {
        let vm = self.varmaps.get_varmap(vmid);
        let mut branches = BTreeMap::new();
        for (label, ut) in vm.iter() {
            let variant_type = self.reify_rec(ut.clone(), visiting)?;
            // NOTE - only add a variant to the union-type if its inner type is inhabitable, by the same judgement as `expand_union`
            //
            // `is_empty_var` panics (via `expand_var`) on Indefinite or ambiguous meta-variables, where `reify` would
            // return `None`; it is only safe to call here because `reify_rec` has already succeeded on `ut`, and the
            // void-judgement never visits anything that `reify_rec` did not.
            if !self.is_empty_var(WHNFSolution::coerce(ut)) {
                branches.insert(label.clone(), variant_type);
            }
        }
        Some(AugValueType::Union(branches))
    }
}
// !SECTION

/// Atomic solution-type for unsolved terms in a [`UType`] that is being expanded step-by-step.
///
/// Used to fill in gaps in an [`Expansion`], recording either a concrete
/// ground-type (base or int), or a meta-variable that must be further expanded.
#[derive(Debug, Clone, Copy)]
pub(crate) enum WHNFSolution {
    Var(UVar),
    Base(BaseType),
    Int(IntType),
}

impl WHNFSolution {
    pub fn coerce(ty: &UType) -> Self {
        match ty {
            UType::Var(v) => Self::Var(*v),
            UType::Base(b) => Self::Base(*b),
            UType::Int(i) => Self::Int(*i),
            _ => panic!("non-whnf utype encountered during coercion: {ty:?}"),
        }
    }

    /// Co-recursive dual to [`Expansion::instantiates_void`], which bypasses laziness and performs (memoized) DFS
    /// to determine whether `self` contains an unconditional `Expansion::Empty` upon expansion.
    pub(crate) fn instantiates_void(&self, tc: &TypeChecker) -> bool {
        match self {
            Self::Var(var) => tc.var_instantiates_void(*var),
            Self::Base(..) | Self::Int(..) => false,
        }
    }
}

/// Per-`UVar` entry in the memo-table backing [`TypeChecker::is_empty_var`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum VoidState {
    #[default]
    Unvisited,
    /// Judgement currently in progress further up the call-stack.
    InProgress,
    Void,
    NonVoid,
}

/// Output type for step-by-step expansion.
///
/// Hybrid between UType and VType specialized for stepwise reification (expansion).
#[derive(Debug, Clone)]
pub(crate) enum Expansion {
    Empty,
    Base(BaseType),
    Int(PrimInt),
    Record(Vec<(Label, WHNFSolution)>),
    Union(BTreeMap<Label, WHNFSolution>),
    Seq(WHNFSolution, SeqBorrowHint),
    Option(WHNFSolution),
    Tuple(Vec<WHNFSolution>),
    ViewObj,
    PhantomData(WHNFSolution),
}

impl Expansion {
    /// Given a fully-resolved [`TypeChecker`] returns `true` if and only if
    /// a value whose type-expansion is `self` would have to contain a value
    /// whose type-expansion is `Expansion::Empty`.
    ///
    /// A more rigorous heuristic than the one used by `TypeChecker::is_empty_var`.
    pub(crate) fn instantiates_void(&self, tc: &TypeChecker) -> bool {
        match self {
            Self::Empty => true,
            Self::Record(fields) => fields.iter().any(|(_, w)| w.instantiates_void(tc)),
            Self::Tuple(elems) => elems.iter().any(|w| w.instantiates_void(tc)),
            Self::Seq(w, _) => w.instantiates_void(tc),
            Self::Union(map) => map.iter().all(|(_, w)| w.instantiates_void(tc)),
            Self::Base(..)
            | Self::Int(..)
            | Self::ViewObj
            | Self::PhantomData(..)
            | Self::Option(..) => false,
        }
    }
}

// SECTION - specialized methods for elaboration and codegen purposes
impl TypeChecker {
    pub(crate) fn expand_var(&self, var: UVar) -> Expansion {
        let v = self.get_canonical_uvar(var);
        match &self.constraints[v.0] {
            Constraints::Indefinite => panic!("expand_var: indefinite constraint on {v}"),
            Constraints::Variant(vmid) => self.expand_union(*vmid),
            Constraints::Invariant(constraint) => match constraint {
                Constraint::Equiv(utype) => self.expand_type(utype.clone()),
                Constraint::Elem(bs) => match bs.get_unique_solution(v) {
                    Ok(b) => Expansion::Base(b),
                    Err(e) => unreachable!("{e} (should be caught by check_unique_solutions)"),
                },
                Constraint::OrdKey => match BaseSet::UAny.get_unique_solution(v) {
                    Ok(b) => Expansion::Base(b),
                    Err(e) => unreachable!("{e} (should be caught by check_unique_solutions)"),
                },
                Constraint::NumTree(is) => match is.get_unique_solution(v) {
                    Ok(i) => Expansion::Int(i),
                    Err(e) => unreachable!("{e} (should be caught by check_unique_solutions)"),
                },
                Constraint::Proj(proj_shape) => match proj_shape {
                    ProjShape::TupleWith(ix_vars) => {
                        let mut flat = Vec::new();
                        for (ix, var) in ix_vars.iter() {
                            if *ix > flat.len() {
                                panic!("missing index {ix} in {v}")
                            }
                            flat.push(WHNFSolution::Var(*var));
                        }
                        Expansion::Tuple(flat)
                    }
                    ProjShape::RecordWith(fld_vars) => {
                        let mut flat = Vec::new();
                        for (lbl, var) in fld_vars.iter() {
                            flat.push((lbl.clone(), WHNFSolution::Var(*var)));
                        }
                        Expansion::Record(flat)
                    }
                    ProjShape::SeqOf(v) => {
                        Expansion::Seq(WHNFSolution::Var(*v), SeqBorrowHint::Constructed)
                    }
                    ProjShape::OptOf(v) => Expansion::Option(WHNFSolution::Var(*v)),
                },
            },
        }
    }

    /// Given a `UType`, produces its corresponding [`Expansion`] after one step of unravelling.
    ///
    /// # Notes
    ///
    /// This method may lead to unexpected panics based on the hidden requirements of [`WHNFSolution::coerce`], which
    /// does not accept any shapeful UTypes within the body of a shapeful UType (only `Base`, `Int`, and unexpanded `Var`s).
    ///
    /// As such, the implem
    fn expand_type(&self, ty: Rc<UType>) -> Expansion {
        match ty.as_ref() {
            UType::Hole => {
                // REVIEW - should this simply return None instead? or maybe ValueType::Any?
                unreachable!(
                    "expand_type: UType::Hole should be erased by any non-Hole unification!"
                );
            }
            UType::ViewObj => Expansion::ViewObj,
            UType::Var(uv) => self.expand_var(*uv),
            UType::Int(int_t) => Expansion::Int(int_t.to_prim()),
            UType::Base(base_t) => Expansion::Base(*base_t),
            UType::Empty => Expansion::Empty,
            UType::Tuple(ts) => {
                let mut vts = Vec::with_capacity(ts.len());
                for elt in ts.iter() {
                    let sol = WHNFSolution::coerce(&elt);
                    vts.push(sol);
                }
                Expansion::Tuple(vts)
            }
            UType::Record(fs) => {
                let mut vfs = Vec::with_capacity(fs.len());
                for (lab, ft) in fs.iter() {
                    let sol = WHNFSolution::coerce(&ft);
                    vfs.push((lab.clone(), sol));
                }
                Expansion::Record(vfs)
            }
            UType::Seq(t0, h) => {
                let v0 = WHNFSolution::coerce(&t0);
                Expansion::Seq(v0, *h)
            }
            UType::Option(t0) => {
                let v0 = WHNFSolution::coerce(&t0);
                Expansion::Option(v0)
            }
            UType::PhantomData(t0) => {
                let v0 = WHNFSolution::coerce(&t0);
                Expansion::PhantomData(v0)
            }
        }
    }

    /// Internal check to selectively prune dead-ended named-variants from an algebraic type-expansion.
    ///
    /// Given the [`WHNFSolution`] tied to the 'inner type' of a constructor-keyed entry in a VarMap,
    /// returns `true` when `var := WHNFSolution(var0)` and `?var0 ~ UType::Empty`.
    ///
    /// This is the case for any linear-type whose instantiation would unconditionally require `Format::Fail` to return
    /// a value.
    ///
    /// Judgements are memoized per canonical `UVar` (see [`TypeChecker::var_instantiates_void`]), so each
    /// meta-variable is expanded at most once across all queries.
    fn is_empty_var(&self, whnf: WHNFSolution) -> bool {
        whnf.instantiates_void(self)
    }

    /// Memoized void-judgement for a single meta-variable, backing [`WHNFSolution::instantiates_void`].
    ///
    /// The memo-table is initialized on first call; this is sound only because void-queries are made exclusively
    /// after full-module inference, so the meta-context is frozen by then (see `void_table`).
    ///
    /// # Cycles
    ///
    /// A meta-variable reached again while its own judgement is in progress is optimistically judged non-void.
    /// Because a variable can only become void by way of `UType::Empty` (i.e. `Format::Fail`), every assumption
    /// of this kind can only under-report voidness, so this method never prunes a constructible variant, even
    /// if results computed under such an assumption are memoized.
    ///
    /// On this branch, cycles only arise through `PhantomData` (which is never void anyway), so the judgement
    /// is exact. Under true recursion, it is still sound but incomplete: a productive recursion whose only base
    /// case is `Fail` (e.g. `V := Stop(Fail) | More(u8, V)`) is judged non-void.
    /// [`TypeChecker::compute_void_table`] is exact in that case, and should be preferred if that matters.
    fn var_instantiates_void(&self, var: UVar) -> bool {
        let v = self.get_canonical_uvar(var);
        let table = self
            .void_table
            .get_or_init(|| vec![Cell::new(VoidState::Unvisited); self.constraints.len()]);
        debug_assert_eq!(
            table.len(),
            self.constraints.len(),
            "void_table is stale: meta-context was modified after the first void-query"
        );
        let cell = &table[v.0];
        match cell.get() {
            VoidState::Void => return true,
            VoidState::NonVoid | VoidState::InProgress => return false,
            VoidState::Unvisited => cell.set(VoidState::InProgress),
        }
        let is_void = self.expand_var(v).instantiates_void(self);
        cell.set(if is_void {
            VoidState::Void
        } else {
            VoidState::NonVoid
        });
        is_void
    }

    /// Computes the exact void-judgement for every meta-variable in the (fully-inferred) meta-context at once,
    /// as a greatest fixpoint over the whole constraint-graph, indexed by `UVar` (non-canonical entries mirror
    /// their canonical representative).
    ///
    /// Agrees with [`TypeChecker::is_empty_var`] on acyclic constraint-graphs, but unlike it, is exact under
    /// true (non-`PhantomData`) recursion, regardless of traversal order (see `var_instantiates_void`).
    /// It is computed as the complement of the least fixpoint of inhabitation: every variable starts out
    /// uninhabited, and is marked inhabited once its constraint can be satisfied by the current marking,
    /// until no further variables change. Each pass is linear in the size of the meta-context, and the number
    /// of passes is bounded by the length of the longest dependency-chain; if that proves too slow, a worklist
    /// driven by reverse-dependency edges brings it down to linear overall.
    ///
    /// Unlike `is_empty_var`, never panics on `Indefinite` or ambiguous meta-variables: those are judged
    /// inhabited (non-void), which is the conservative choice for pruning.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn compute_void_table(&self) -> Vec<bool> {
        let n = self.constraints.len();
        let mut inhabited = vec![false; n];
        loop {
            let mut changed = false;
            for ix in 0..n {
                let v = UVar(ix);
                if self.get_canonical_uvar(v) != v || inhabited[ix] {
                    continue;
                }
                if self.var_inhabited_step(v, &inhabited) {
                    inhabited[ix] = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        (0..n)
            .map(|ix| !inhabited[self.get_canonical_uvar(UVar(ix)).0])
            .collect()
    }

    /// One step of [`TypeChecker::compute_void_table`]: whether canonical `v` is inhabited, given the current marking.
    fn var_inhabited_step(&self, v: UVar, inhabited: &[bool]) -> bool {
        let var_inhabited = |w: &UVar| inhabited[self.get_canonical_uvar(*w).0];
        match &self.constraints[v.0] {
            Constraints::Indefinite => true,
            Constraints::Variant(vmid) => self
                .varmaps
                .get_varmap(*vmid)
                .iter()
                .any(|(_, ut)| self.utype_inhabited_step(ut, inhabited)),
            Constraints::Invariant(constraint) => match constraint {
                Constraint::Equiv(ut) => self.utype_inhabited_step(ut, inhabited),
                Constraint::Elem(..) | Constraint::NumTree(..) | Constraint::OrdKey => true,
                Constraint::Proj(proj_shape) => match proj_shape {
                    ProjShape::TupleWith(ix_vars) => ix_vars.values().all(var_inhabited),
                    ProjShape::RecordWith(fld_vars) => fld_vars.values().all(var_inhabited),
                    ProjShape::SeqOf(elem) => var_inhabited(elem),
                    ProjShape::OptOf(..) => true,
                },
            },
        }
    }

    /// Helper for [`TypeChecker::var_inhabited_step`] over an arbitrarily-nested `UType`.
    ///
    /// Mirrors [`Expansion::instantiates_void`] (negated), including its treatment of `Seq(Empty)` as void.
    fn utype_inhabited_step(&self, ut: &UType, inhabited: &[bool]) -> bool {
        match ut {
            UType::Empty => false,
            UType::Var(w) => inhabited[self.get_canonical_uvar(*w).0],
            UType::Tuple(ts) => ts.iter().all(|t| self.utype_inhabited_step(t, inhabited)),
            UType::Record(fs) => fs
                .iter()
                .all(|(_, t)| self.utype_inhabited_step(t, inhabited)),
            UType::Seq(t, _) => self.utype_inhabited_step(t, inhabited),
            UType::Hole
            | UType::ViewObj
            | UType::Int(..)
            | UType::Base(..)
            | UType::Option(..)
            | UType::PhantomData(..) => true,
        }
    }

    fn expand_union(&self, vmid: VMId) -> Expansion {
        let vm = self.varmaps.get_varmap(vmid);
        let mut branches = BTreeMap::new();
        for (label, branch_t) in vm.iter() {
            let var = WHNFSolution::coerce(&branch_t);
            // NOTE - only add a variant to the union-type if its inner type is inhabitable
            if !self.is_empty_var(var) {
                branches.insert(label.clone(), var);
            }
        }
        Expansion::Union(branches)
    }
}

/// Perform a standalone type-inference on a format within a format-module, returning
/// the inferred value-type, if one could be inferred.
///
/// Will return `Ok(None)` if there were no typechecking errors, but a concrete ValueType
/// could not be inferred.
///
/// Will return `Err(_)` if any type-error is encountered.
///
/// Otherwise returns `Ok(Some(vt))` where `vt` is the inferred value-type of `f`
pub fn typecheck(module: &FormatModule, f: &Format) -> TCResult<Option<ValueType>> {
    let mut tc = TypeChecker::new();
    let scope = UScope::new();
    let ctxt = Ctxt::new(module, &scope);
    let _ut = tc.infer_utype_format(f, ctxt)?;
    tc.resolve_pending_recs(module)?;
    tc.apply_cast_defaults()?;
    // FIXME - there should be a lot more that goes on under the covers here, especially since we want to detect errors
    let ret = Ok(tc.reify(_ut).map(|aug_t| aug_t.into()));
    tc.check_uvar_sanity();
    ret
}

pub type TCResult<T> = Result<T, TCError>;

mod __impl {
    use std::borrow::{Borrow, BorrowMut};
    use std::rc::Rc;

    use crate::{BaseType, FormatModule};

    use super::{Constraint, Constraints, Ctxt, NVar, ProjShape, UScope, UType, UVar, VMId};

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

    impl<'a> From<&'a FormatModule> for Ctxt<'a> {
        fn from(value: &'a FormatModule) -> Self {
            let scope = &UScope::Empty;
            Self::new(value, scope)
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::byte_set::ByteSet;
    use crate::helper::compute;
    use crate::{Arith, TypeHint};

    use super::*;

    fn adhoc_union(iter: impl IntoIterator<Item = (&'static str, Format)>) -> Format {
        let tmp = iter
            .into_iter()
            .map(|(str, fmt)| Format::Variant(Label::from(str), Box::new(fmt)))
            .collect();
        Format::Union(tmp)
    }

    #[test]
    fn test_union() -> TCResult<()> {
        let mut tc = TypeChecker::new();
        let format = adhoc_union([
            ("A", Format::Byte(ByteSet::full())),
            ("B", Format::EndOfInput),
        ]);
        let mut module = FormatModule::new();
        module.define_format("foo", format.clone());
        let scope = UScope::new();
        let ut = tc.infer_utype_format(&format, Ctxt::new(&module, &scope))?;
        println!("ut: {ut:?}");
        println!("tc: {tc:?}");
        let output = tc
            .reify(ut)
            .unwrap_or_else(|| panic!("reify returned None"));
        let expected = AugValueType::Union(BTreeMap::from([
            ("A".into(), AugValueType::from(BaseType::U8)),
            ("B".into(), AugValueType::Tuple(vec![])),
        ]));
        assert_eq!(output, expected);
        Ok(())
    }

    #[test]
    fn test_non_union_complex() -> TCResult<()> {
        let mut tc = TypeChecker::new();
        let format = Format::record(vec![
            ("number", Format::Byte(ByteSet::full())),
            (
                "isEven",
                compute(Expr::Match(
                    Box::new(Expr::Arith(
                        Arith::Rem,
                        Box::new(Expr::Var("number".into())),
                        Box::new(Expr::U8(2)),
                    )),
                    vec![
                        (Pattern::U8(0), Expr::Bool(true)),
                        (Pattern::Wildcard, Expr::Bool(false)),
                    ],
                )),
            ),
        ]);
        let mut module = FormatModule::new();
        module.define_format("foo", format.clone());
        let scope = UScope::new();
        let ut = tc.infer_utype_format(&format, Ctxt::new(&module, &scope))?;
        println!("ut: {ut:?}");
        println!("tc: {tc:?}");
        let output = tc
            .reify(ut)
            .unwrap_or_else(|| panic!("reify returned None"));
        let expected = AugValueType::Record(vec![
            ("number".into(), AugValueType::from(BaseType::U8)),
            ("isEven".into(), AugValueType::from(BaseType::Bool)),
        ]);
        assert_eq!(output, expected);
        Ok(())
    }

    #[test]
    fn test_union_complex() -> TCResult<()> {
        let mut tc = TypeChecker::new();
        let format = Format::record(vec![
            ("number", Format::Byte(ByteSet::full())),
            (
                "parity",
                compute(Expr::Match(
                    Box::new(Expr::Arith(
                        Arith::Rem,
                        Box::new(Expr::Var("number".into())),
                        Box::new(Expr::U8(2)),
                    )),
                    vec![
                        (
                            Pattern::U8(0),
                            Expr::Variant("Even".into(), Box::new(Expr::UNIT)),
                        ),
                        (
                            Pattern::Wildcard,
                            Expr::Variant("Odd".into(), Box::new(Expr::UNIT)),
                        ),
                    ],
                )),
            ),
        ]);
        let mut module = FormatModule::new();
        module.define_format("foo", format.clone());
        let scope = UScope::new();
        let ut = tc.infer_utype_format(&format, Ctxt::new(&module, &scope))?;
        println!("ut: {ut:?}");
        println!("tc: {tc:?}");
        let output = tc
            .reify(ut)
            .unwrap_or_else(|| panic!("reify returned None"));
        let expected = AugValueType::Record(vec![
            ("number".into(), AugValueType::from(BaseType::U8)),
            (
                "parity".into(),
                AugValueType::Union(BTreeMap::from([
                    ("Even".into(), AugValueType::UNIT),
                    ("Odd".into(), AugValueType::UNIT),
                ])),
            ),
        ]);
        assert_eq!(output, expected);
        Ok(())
    }

    fn mk_format_u32() -> Format {
        Format::Map(
            Box::new(Format::Tuple(vec![Format::Byte(ByteSet::full()); 4])),
            Box::new(Expr::Lambda(
                "x".into(),
                Box::new(Expr::U32Be(Box::new(Expr::Var("x".into())))),
            )),
        )
    }

    #[test]
    fn test_lambda_accum() -> TCResult<()> {
        let mut tc = TypeChecker::new();
        let format = Format::Map(
            Box::new(Format::Repeat(Box::new(mk_format_u32()))),
            Box::new(Expr::Lambda(
                "xs".into(),
                Box::new(Expr::FlatMapAccum(
                    Box::new(Expr::Lambda(
                        "acc_x".into(),
                        Box::new(Expr::Tuple(vec![
                            Expr::Arith(
                                Arith::Mul,
                                Box::new(Expr::TupleProj(Box::new(Expr::Var("acc_x".into())), 0)),
                                Box::new(Expr::TupleProj(Box::new(Expr::Var("acc_x".into())), 1)),
                            ),
                            Expr::Seq(vec![Expr::Arith(
                                Arith::Add,
                                Box::new(Expr::U32(1)),
                                Box::new(Expr::Arith(
                                    Arith::Mul,
                                    Box::new(Expr::TupleProj(
                                        Box::new(Expr::Var("acc_x".into())),
                                        0,
                                    )),
                                    Box::new(Expr::TupleProj(
                                        Box::new(Expr::Var("acc_x".into())),
                                        1,
                                    )),
                                )),
                            )]),
                        ])),
                    )),
                    Box::new(Expr::U32(1)),
                    TypeHint::from(ValueType::Base(BaseType::U32)),
                    Box::new(Expr::Var("xs".into())),
                )),
            )),
        );
        let module = FormatModule::new();
        // module.define_format("prod32", format.clone());
        let scope = UScope::new();
        let ut = tc.infer_utype_format(&format, Ctxt::new(&module, &scope))?;
        let _trace = format!("ut: {ut:?}\ntc: {tc:?}");
        let output = tc
            .reify(ut)
            .unwrap_or_else(|| panic!("reify returned None"));
        let expected = AugValueType::Seq(
            Box::new(AugValueType::from(BaseType::U32)),
            SeqBorrowHint::Constructed,
        );
        assert_eq!(output, expected);
        Ok(())
    }

    /// Standalone test that checks that even when a given node is ascribed auto with no default
    /// resolution, if a variable bound to that node is later used in a context that is only soundly typed
    /// for a specific Rep, the inference will succeed and the unique solution will be back-patched into
    /// the original node being referenced-by-variable.
    #[test]
    fn test_standalone_auto_arith_inference() -> TCResult<()> {
        use crate::helper::{add, compute, poly_zero, record, var};

        let mut tc = TypeChecker::new();
        let f: Format = record([
            ("x", compute(poly_zero())),
            ("y", compute(add(var("x"), Expr::U32(1)))),
        ]);
        let module = FormatModule::new();
        let scope = UScope::new();
        let ut = tc.infer_utype_format(&f, Ctxt::new(&module, &scope))?;
        let output = tc
            .reify(ut)
            .unwrap_or_else(|| panic!("reify returned None"));
        let expected = AugValueType::Record(vec![
            ("x".into(), AugValueType::from(BaseType::U32)),
            ("y".into(), AugValueType::from(BaseType::U32)),
        ]);
        assert_eq!(output, expected);
        Ok(())
    }

    /// Unifies `OrdKey` with the constraint `other` builds, in both orders on fresh `TypeChecker`s,
    /// checks that the two agree, and returns the result (with the `TypeChecker` and the variable
    /// `other` was given, if any).
    fn meet_ordkey(
        other: impl Fn(&mut TypeChecker, UVar) -> Constraint,
    ) -> TCResult<(TypeChecker, UVar, Constraint)> {
        let mut results = Vec::new();
        for ordkey_first in [true, false] {
            let mut tc = TypeChecker::new();
            let v = tc.get_new_uvar();
            let inner = tc.get_new_uvar();
            let c = other(&mut tc, inner);
            let order = if ordkey_first {
                [Constraint::OrdKey, c]
            } else {
                [c, Constraint::OrdKey]
            };
            let mut out = None;
            for c in order {
                out = Some(tc.unify_var_constraint(v, c));
            }
            results.push((tc, inner, out.unwrap()));
        }
        let (tc2, _, r2) = results.pop().unwrap();
        let (tc1, inner, r1) = results.pop().unwrap();
        match (r1, r2) {
            (Ok(c1), Ok(c2)) => {
                assert_eq!(c1, c2, "order-dependent result");
                let resolved = |tc: &TypeChecker| tc.substitute_uvar_vtype(inner).ok().flatten();
                assert_eq!(
                    resolved(&tc1),
                    resolved(&tc2),
                    "order-dependent inner variable"
                );
                Ok((tc1, inner, c1))
            }
            (Err(e), Err(_)) => Err(e),
            (r1, r2) => panic!("order-dependent outcome: {r1:?} vs {r2:?}"),
        }
    }

    fn is_u8(tc: &TypeChecker, v: UVar) -> bool {
        match &tc.constraints[tc.get_canonical_uvar(v).0] {
            Constraints::Invariant(c) => {
                c.clone().normalize() == Constraint::Elem(BaseSet::Single(BaseType::U8))
            }
            _ => false,
        }
    }

    /// `OrdKey` meets every other kind of constraint as `unify_ordkey` specifies, with the same
    /// outcome in either order.
    #[test]
    fn ordkey_collapses_by_partner() -> TCResult<()> {
        let u = |b| Rc::new(UType::Base(b));
        // the integer case
        let (_, _, c) = meet_ordkey(|_, _| Constraint::Elem(BaseSet::Single(BaseType::U16)))?;
        assert_eq!(
            c.normalize(),
            Constraint::Elem(BaseSet::Single(BaseType::U16))
        );
        let (_, _, c) = meet_ordkey(|_, _| Constraint::Equiv(u(BaseType::U32)))?;
        assert_eq!(
            c.normalize(),
            Constraint::Elem(BaseSet::Single(BaseType::U32))
        );
        let (_, _, c) = meet_ordkey(|_, _| Constraint::NumTree(IntSet::ZAny))?;
        assert!(
            matches!(c, Constraint::Elem(_) | Constraint::NumTree(_)),
            "{c:?}"
        );
        assert!(meet_ordkey(|_, _| Constraint::Elem(BaseSet::Single(BaseType::Bool))).is_err());
        assert!(meet_ordkey(|_, _| Constraint::Equiv(u(BaseType::Char))).is_err());
        // the byte-string case: the element becomes `U8`, and the shape is kept
        let (tc, e, c) = meet_ordkey(|_, e| {
            Constraint::Equiv(Rc::new(UType::Seq(
                Rc::new(UType::Var(e)),
                Default::default(),
            )))
        })?;
        assert!(matches!(c, Constraint::Equiv(_)) && is_u8(&tc, e), "{c:?}");
        let (tc, e, c) = meet_ordkey(|_, e| Constraint::Proj(ProjShape::SeqOf(e)))?;
        assert_eq!(c, Constraint::Proj(ProjShape::SeqOf(e)));
        assert!(is_u8(&tc, e));
        assert!(
            meet_ordkey(|_, _| Constraint::Equiv(Rc::new(UType::Seq(
                u(BaseType::U16),
                Default::default()
            ))))
            .is_err()
        );
        // neither case
        assert!(meet_ordkey(|_, p| Constraint::Proj(ProjShape::OptOf(p))).is_err());
        assert!(meet_ordkey(|_, _| Constraint::Equiv(Rc::new(UType::Tuple(vec![])))).is_err());
        // vacuous, so undecided
        let (_, _, c) = meet_ordkey(|_, _| Constraint::Equiv(Rc::new(UType::Empty)))?;
        assert_eq!(c, Constraint::OrdKey);
        // through a variable, which is then decided
        let (tc, e, _) = meet_ordkey(|_, e| Constraint::Equiv(Rc::new(UType::Var(e))))?;
        assert!(matches!(
            tc.substitute_uvar_vtype(e),
            Ok(Some(VType::Base(BaseSet::UAny)))
        ));
        Ok(())
    }

    /// Once one case of `OrdKey` is decided, the other is excluded.
    #[test]
    fn ordkey_decided_excludes_other_case() {
        let mut tc = TypeChecker::new();
        let v = tc.get_new_uvar();
        let e = tc.get_new_uvar();
        tc.unify_var_constraint(v, Constraint::OrdKey).unwrap();
        tc.unify_var_proj_elem(v, e).unwrap();
        assert!(is_u8(&tc, e));
        assert!(
            tc.unify_var_constraint(v, Constraint::Elem(BaseSet::UAny))
                .is_err()
        );

        let mut tc = TypeChecker::new();
        let v = tc.get_new_uvar();
        let e = tc.get_new_uvar();
        tc.unify_var_constraint(v, Constraint::OrdKey).unwrap();
        tc.unify_var_constraint(v, Constraint::Elem(BaseSet::UAny))
            .unwrap();
        assert!(
            tc.unify_var_constraint(v, Constraint::Proj(ProjShape::SeqOf(e)))
                .is_err()
        );
    }

    /// A projection other than a sequence element's is an error on an undecided key, not a panic.
    #[test]
    fn ordkey_rejects_other_projections() {
        let mut tc = TypeChecker::new();
        let v = tc.get_new_uvar();
        let w = tc.get_new_uvar();
        tc.unify_var_constraint(v, Constraint::OrdKey).unwrap();
        assert!(tc.unify_var_proj_param(v, w).is_err());
        assert!(tc.unify_var_proj_index(v, 0, w).is_err());
        assert!(tc.unify_var_proj_field(v, Label::Borrowed("k"), w).is_err());
    }

    /// `FindByKey` keys: a byte string whose element type nothing else gives is `U8` (here every key
    /// is empty), an integer key takes its type from the other side, and anything else is rejected.
    #[test]
    fn find_by_key_key_types() {
        use crate::KeySearch;
        use crate::helper::{find_by_key, poly_zero, record, tuple_proj, var};
        let infer = |entries: Expr, query: Expr| {
            let f: Format = record([
                ("entries", compute(entries)),
                (
                    "found",
                    compute(find_by_key(
                        KeySearch::Last,
                        |e| tuple_proj(e, 0),
                        query,
                        var("entries"),
                    )),
                ),
            ]);
            let mut tc = TypeChecker::new();
            let module = FormatModule::new();
            let scope = UScope::new();
            let ut = tc.infer_utype_format(&f, Ctxt::new(&module, &scope))?;
            tc.check_unique_solutions()?;
            Ok::<_, TCError>(tc.reify(ut).expect("reify returned None"))
        };
        let entry = |k: Expr| Expr::Tuple(vec![k, Expr::U8(0)]);
        // the key type of the `found` entry
        let key_type = |t: AugValueType| match t {
            AugValueType::Record(fields) => match &fields[1].1 {
                AugValueType::Option(entry) => match entry.as_ref() {
                    AugValueType::Tuple(ts) => ts[0].clone(),
                    other => panic!("unexpected entry {other:?}"),
                },
                other => panic!("unexpected found {other:?}"),
            },
            other => panic!("unexpected record {other:?}"),
        };
        let empty = || Expr::Seq(vec![]);
        let k = key_type(infer(Expr::Seq(vec![entry(empty())]), empty()).unwrap());
        assert!(
            matches!(&k, AugValueType::Seq(e, _) if **e == AugValueType::from(BaseType::U8)),
            "{k:?}"
        );
        let k = key_type(infer(Expr::Seq(vec![entry(Expr::U16(1))]), poly_zero()).unwrap());
        assert_eq!(k, AugValueType::from(BaseType::U16));
        // not a key
        assert!(infer(Expr::Seq(vec![entry(Expr::Bool(true))]), Expr::Bool(true)).is_err());
        assert!(infer(Expr::Seq(vec![entry(Expr::UNIT)]), Expr::UNIT).is_err());
        let u16s = Expr::Seq(vec![Expr::U16(1)]);
        assert!(infer(Expr::Seq(vec![entry(u16s.clone())]), u16s).is_err());
        // an integer and a byte string
        assert!(infer(Expr::Seq(vec![entry(empty())]), Expr::U8(1)).is_err());
    }

    /// Checks that an auto-ascribed node that is never pinned to a specific Rep causes `infer_module`
    /// to return an error, rather than succeeding and leaving elaboration to panic.
    #[test]
    fn test_unpinned_auto_is_tc_error() {
        use crate::helper::{compute, poly_zero};

        let f: Format = compute(poly_zero());
        let module = FormatModule::new();
        match TypeChecker::infer_module(&module, &f) {
            Ok(_) => panic!("unexpected success for unpinned auto"),
            Err(e) => assert!(
                matches!(
                    e.err.as_ref(),
                    TCErrorKind::MultipleSolutions(..) | TCErrorKind::MultipleIntSolutions(..)
                ),
                "unexpected error: {e}"
            ),
        }
    }

    /// Failing any context-hints about what type an `Auto`-rep numeric (or other variable with no tiebreak default)
    /// should have, an `Expr::AsU32` cast (or similar for other integer widths) forces the type which makes the
    /// cast a no-op, via its cast-hint (see `CastHints`).
    ///
    /// E.g. `AsU32(<Auto const>)` should unify without any ambiguity.
    #[test]
    fn expr_as_cast_over_uany_forces_type() -> TCResult<()> {
        use crate::helper::{as_u32, chain, compute, poly_zero, var};
        let f = chain(
            // NOTE - an Auto const has no rank-default, so without the cast-hint `x` is ambiguous;
            // a source with a default (e.g. SeqLength's `UAny32`) would resolve by rank alone and not test the hint
            compute(poly_zero()),
            "x",
            compute(as_u32(var("x"))),
        );
        let module = FormatModule::new();
        let uscope = UScope::new();
        let ctxt = Ctxt::new(&module, &uscope);
        let mut tc = TypeChecker::new();
        let f_var = tc.infer_var_format(&f, ctxt)?;
        tc.check_unique_solutions()?;
        match tc.expand_var(f_var) {
            Expansion::Base(BaseType::U32) => Ok(()),
            other => unreachable!("unexpected expansion {other:?}"),
        }
    }

    mod is_empty {
        use super::*;
        // assertion helper for testing `is_empty_var` in concert with `edge_case_is_empty_var_false_negative_on_union`
        fn assert_is_empty(f: Format) -> TCResult<()> {
            let mut module = FormatModule::new();

            // capture `f` as a string before ownership is moved into `module`
            let _f = format!("{f:?}");

            let fref = module.define_format("f", f);
            let tc = TypeChecker::infer_module(&module, &fref.call())?;

            let Some(var) = tc.lookup_level_var(fref.0) else {
                panic!("missing level for `f` ({})", fref.0)
            };
            let whnf = WHNFSolution::Var(var);
            assert!(
                tc.is_empty_var(whnf),
                "metavariable bound to assumptive void-constructing format `{_f}` judged non-empty: {whnf:?}"
            );
            assert_tables_agree(&tc);
            Ok(())
        }

        // cross-checks `compute_void_table` against the memoized `is_empty_var` over every meta-variable
        pub(super) fn assert_tables_agree(tc: &TypeChecker) {
            let table = tc.compute_void_table();
            for (ix, &is_void) in table.iter().enumerate() {
                let whnf = WHNFSolution::Var(UVar(ix));
                assert_eq!(
                    tc.is_empty_var(whnf),
                    is_void,
                    "is_empty_var and compute_void_table disagree on {whnf:?}"
                );
            }
        }

        #[test]
        fn bare_fail_is_empty() -> TCResult<()> {
            let f = Format::Fail;
            assert_is_empty(f)
        }

        #[test]
        fn one_tuple_around_fail_is_empty() -> TCResult<()> {
            let f = crate::helper::tuple([Format::Fail]);
            assert_is_empty(f)
        }

        #[test]
        fn seq_around_fail_is_empty() -> TCResult<()> {
            let f = crate::helper::seq([Format::Fail]);
            assert_is_empty(f)
        }

        #[test]
        fn record_around_fail_is_empty() -> TCResult<()> {
            let f = crate::helper::record([("fail", Format::Fail)]);
            assert_is_empty(f)
        }

        #[test]
        fn union_over_fail_is_empty() -> TCResult<()> {
            use crate::helper::{alts_nondet, seq, tuple};
            let f = alts_nondet([
                ("every", Format::Fail),
                ("branch", tuple([Format::Fail])),
                ("fails", seq([Format::Fail])),
            ]);
            assert_is_empty(f)
        }
    }

    /// Reproducibility test for an edge-case in `TypeChecker::is_empty_var` where ADT-bound variables
    /// will never report they are empty, even when every branch in the union has an unskippable Fail
    #[test]
    fn edge_case_is_empty_var_false_negative_on_union() -> TCResult<()> {
        use crate::helper::{alts_nondet, seq, tuple};

        // Step 0: build an unconditionally-failing union to see how Expansion handles it
        let fail_union = alts_nondet([
            ("every", Format::Fail),
            ("branch", tuple([Format::Fail])),
            ("fails", seq([Format::Fail])),
        ]);
        let mut tc = TypeChecker::new();
        let module = FormatModule::new();
        let uscope = UScope::new();
        let ctxt = Ctxt::new(&module, &uscope);
        let fail_var = tc.infer_var_format(&fail_union, ctxt)?;
        let exp = tc.expand_var(fail_var);
        eprintln!("{exp:?}");
        std::mem::drop(tc);

        // Step 1: build a module to include fail-union and a union that constructs a variant around a `.call()` to it, and see what happens there.
        let mut module = FormatModule::new();
        let fail_level = module.define_format("test.fail-union", fail_union);
        let wrapper_adt_level = module.define_format(
            "test.wrapper-adt",
            alts_nondet([("Void", fail_level.call()), ("Singleton", Format::ANY_BYTE)]),
        );
        let tc = TypeChecker::infer_module(&module, &wrapper_adt_level.call())?;

        // metavariable bound to the level for fail_union
        let Some(fail_var) = tc.lookup_level_var(fail_level.0) else {
            panic!("missing level for fail-union")
        };
        let Some(wrapper_var) = tc.lookup_level_var(wrapper_adt_level.0) else {
            panic!("missing level for wrapper-adt")
        };

        let reified_fail = tc
            .reify(Rc::new(fail_var.into()))
            .expect("unable to reify fail-union");

        match reified_fail {
            AugValueType::Union(map) => assert!(
                map.is_empty(),
                "inexhaustive judgment logic for empty-variant analysis over always-fail union: {map:?}"
            ),
            other => panic!("unexpected fail-union reification {other:?}"),
        }

        let reified_adt = tc
            .reify(Rc::new(wrapper_var.into()))
            .expect("unable to reify wrapper-adt");

        match reified_adt {
            AugValueType::Union(map) => match map.len() {
                0 => unreachable!("empty union found, expecting at least one member"),
                1 => {
                    eprintln!("{map:?}");
                    return Ok(());
                }
                2 => {
                    eprintln!("{map:?}");
                    panic!("variant `Void` should be pruned due to vacuity, but it was left in")
                }
                _ => unreachable!(),
            },
            other => panic!("unexpected wrapper-adt reification {other:?}"),
        }
    }

    /// Regression test: `lookup_level_var` used to hard-code level 0 to `UVar(0)`, which is wrong whenever the
    /// top-level format passed to `infer_module` is not itself the level-0 format.
    #[test]
    fn lookup_level_var_level_zero_not_top() -> TCResult<()> {
        let mut module = FormatModule::new();
        let first = module.define_format("test.first", Format::Fail);
        let second = module.define_format("test.second", Format::ANY_BYTE);
        let tc = TypeChecker::infer_module(&module, &second.call())?;

        let first_var = tc.lookup_level_var(first.0).expect("missing level 0");
        let second_var = tc.lookup_level_var(second.0).expect("missing level 1");
        assert_ne!(
            tc.get_canonical_uvar(first_var),
            tc.get_canonical_uvar(second_var)
        );
        assert!(matches!(tc.expand_var(first_var), Expansion::Empty));
        assert!(matches!(
            tc.expand_var(second_var),
            Expansion::Base(BaseType::U8)
        ));
        Ok(())
    }

    #[test]
    fn void_tables_agree_on_wrapper_adt() -> TCResult<()> {
        use crate::helper::{alts_nondet, record, seq, tuple};

        let mut module = FormatModule::new();
        let fail_level = module.define_format(
            "test.fail-union",
            alts_nondet([
                ("every", Format::Fail),
                ("branch", tuple([Format::Fail])),
                ("fails", seq([Format::Fail])),
            ]),
        );
        let wrapper_adt_level = module.define_format(
            "test.wrapper-adt",
            alts_nondet([
                ("Void", fail_level.call()),
                (
                    "Nested",
                    record([("x", Format::ANY_BYTE), ("v", fail_level.call())]),
                ),
                ("Singleton", Format::ANY_BYTE),
            ]),
        );
        let tc = TypeChecker::infer_module(&module, &wrapper_adt_level.call())?;
        is_empty::assert_tables_agree(&tc);
        Ok(())
    }

    /// `Expr::IntRel` accepts signed operands (its operands are constrained to `IntSet::ZAny`),
    /// but the two operands must still have the same type, so mixed-sign comparisons are rejected.
    #[test]
    fn test_intrel_on_signed() {
        use crate::helper::*;
        use crate::numeric::core::TypedConst;
        use crate::numeric::helper as num;

        let i16_zero = || numeric(num::expr_const(TypedConst::from_i16(0)));

        let mut tc = TypeChecker::new();
        let same_sign = expr_eq(i16_zero(), poly_zero());
        if let Err(e) = tc.infer_var_expr(&same_sign, &UScope::new()) {
            panic!("signed IntRel should be accepted: {e}");
        }

        let mut tc = TypeChecker::new();
        let mixed_sign = expr_eq(i16_zero(), Expr::U8(0));
        assert!(
            tc.infer_var_expr(&mixed_sign, &UScope::new()).is_err(),
            "mixed-sign IntRel should be rejected"
        );
    }

    // --- Phase 2: `occurs`/`occurs_in`/`occurs_in_constraints`'s indirection generalization,
    // exercised directly at the TypeChecker/UType level (mirroring doodle-rec's own occurs-check
    // tests) rather than through a `Format` - `occurs` isn't run automatically by
    // `unify_var_utype`/`unify_var_pair` in this engine (unlike doodle-rec's), so each test installs
    // a constraint via `unify_var_constraint` (or `add_uvar_variant` for the union case) and then
    // calls `occurs` itself, mirroring the real production call pattern.

    #[test]
    fn direct_self_alias_with_no_indirection_is_rejected() {
        let mut tc = TypeChecker::new();
        let v = tc.get_new_uvar();
        tc.unify_var_constraint(v, Constraint::Equiv(Rc::new(UType::Var(v))))
            .expect("installing the constraint itself should succeed");
        let err = tc
            .occurs(v)
            .expect_err("a bare self-alias with no Record/variant indirection must be rejected");
        assert!(
            matches!(*err.err, TCErrorKind::InfiniteType(..)),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn self_reference_behind_only_anonymous_types_is_rejected() {
        // `(Option<Self>,)` / `Vec<Self>`: no nominal type on the cycle to close it through.
        let shapes: [fn(Rc<UType>) -> UType; 2] = [
            |v| UType::Tuple(vec![Rc::new(UType::Option(v))]),
            |v| UType::Seq(v, SeqBorrowHint::Constructed),
        ];
        for shape in shapes {
            let mut tc = TypeChecker::new();
            let v = tc.get_new_uvar();
            tc.unify_var_constraint(v, Constraint::Equiv(Rc::new(shape(Rc::new(UType::Var(v))))))
                .expect("installing the constraint itself should succeed");
            let err = tc
                .occurs(v)
                .expect_err("a self-reference behind only Tuple/Seq/Option must be rejected");
            assert!(
                matches!(*err.err, TCErrorKind::InfiniteType(..)),
                "unexpected error: {err}"
            );
        }
    }

    #[test]
    fn self_reference_behind_a_record_is_accepted() {
        let mut tc = TypeChecker::new();
        let v = tc.get_new_uvar();
        tc.unify_var_constraint(
            v,
            Constraint::Equiv(Rc::new(UType::Record(vec![(
                Label::from("next"),
                Rc::new(UType::Option(Rc::new(UType::Var(v)))),
            )]))),
        )
        .expect("installing the constraint itself should succeed");
        tc.occurs(v)
            .expect("a self-reference indirected through a Record must be accepted");
    }

    #[test]
    fn self_reference_behind_a_union_variant_is_accepted() {
        // Real doodle has no `UType::Union` variant - sum-type-ness lives in `Constraints::Variant`
        // (a VarMap of labeled arms), not in `UType`'s own shape, so this is the analog of
        // doodle-rec's `self_reference_behind_a_union_variant_is_accepted`.
        let mut tc = TypeChecker::new();
        let v = tc.get_new_uvar();
        tc.add_uvar_variant(v, Label::from("S"), Rc::new(UType::Var(v)))
            .expect("adding the variant itself should succeed");
        tc.occurs(v)
            .expect("a self-reference indirected through a union variant must be accepted");
    }

    #[test]
    fn an_unrelated_pre_existing_cycle_does_not_hang_occurs_check() {
        // w1 <-> w2 form their own legitimate, indirected cycle (through w1's Record), unrelated
        // to `target`. Checking whether `target` (which merely refers to w1, behind a Tuple of its
        // own) occurs must terminate by way of `visited`, not loop forever chasing the w1/w2 cycle.
        let mut tc = TypeChecker::new();
        let w1 = tc.get_new_uvar();
        let w2 = tc.get_new_uvar();
        tc.unify_var_constraint(
            w1,
            Constraint::Equiv(Rc::new(UType::Record(vec![(
                Label::from("w2"),
                Rc::new(UType::Var(w2)),
            )]))),
        )
        .unwrap();
        tc.unify_var_constraint(
            w2,
            Constraint::Equiv(Rc::new(UType::Tuple(vec![Rc::new(UType::Var(w1))]))),
        )
        .unwrap();
        tc.occurs(w1)
            .expect("w1/w2's own legitimate, indirected cycle must not error on itself");

        let target = tc.get_new_uvar();
        tc.unify_var_constraint(
            target,
            Constraint::Equiv(Rc::new(UType::Tuple(vec![Rc::new(UType::Var(w1))]))),
        )
        .unwrap();
        tc.occurs(target).expect(
            "target is unrelated to the w1/w2 cycle and checking it should terminate cleanly",
        );
    }

    /// The actual unblock, end-to-end: a genuinely self-recursive format (built via Phase 1.5's
    /// `FormatModule::define_batch_recvar`, indirected through a union arm exactly as
    /// `self_reference_behind_a_union_variant_is_accepted` tests in isolation) now typechecks through the
    /// real production entry point, `TypeChecker::infer_module` - not just the raw `UType`-level
    /// `occurs` check above. Before this phase, this format could be registered (Phase 1.5) and
    /// interpreted (Phase 1), but not typechecked for codegen purposes at all.
    #[test]
    fn peano_shaped_self_recursion_typechecks_via_infer_module() {
        use crate::helper::is_byte;

        let mut module = FormatModule::new();
        let peano_body = Format::Union(vec![
            Format::Variant(Label::from("Z"), Box::new(is_byte(b'Z'))),
            Format::Variant(
                Label::from("S"),
                Box::new(Format::Tuple(vec![is_byte(b'S'), Format::RecVar(0)])),
            ),
        ]);
        let refs = module.define_batch_recvar(vec![("test.peano", peano_body)]);
        let peano_ref = refs[0];

        TypeChecker::infer_module(&module, &peano_ref.call())
            .expect("a self-recursive format indirected through a union arm must typecheck");
    }

    /// The value of `Format::Fail` (`UType::Empty`) is used as `kind` requires: an arithmetic
    /// operand (`Constraint::Elem`) or a comparison operand (`Constraint::NumTree`). `Empty` is
    /// bottom, so each must typecheck. (Using it directly as a sequence is rejected earlier, by
    /// registration's own inference; `fail_branch_of_flattened_sequence_typechecks` covers the
    /// `ProjShape::SeqOf` case.)
    fn typecheck_use_of_fail_value(kind: &str) -> TCResult<()> {
        use crate::helper::{add, chain, expr_eq, var};

        let body = match kind {
            "arith" => compute(add(var("v"), Expr::U8(1))),
            "intrel" => compute(expr_eq(var("v"), Expr::U8(1))),
            _ => unreachable!(),
        };
        let mut module = FormatModule::new();
        let f = module.define_format("test.fail_value", chain(Format::Fail, "v", body));
        TypeChecker::infer_module(&module, &f.call()).map(|_| ())
    }

    #[test]
    fn fail_value_unifies_with_arith_operand() {
        typecheck_use_of_fail_value("arith").expect("Empty is bottom");
    }

    #[test]
    fn fail_value_unifies_with_intrel_operand() {
        typecheck_use_of_fail_value("intrel").expect("Empty is bottom");
    }

    /// The shape that found the `SeqOf` case: a `Fail` branch of an `if_then_else` whose
    /// sequence-valued result is appended to and flattened (from the PDF prototype's
    /// `string_in_parens`/`string_chars`).
    #[test]
    fn fail_branch_of_flattened_sequence_typechecks() {
        use crate::helper::{
            byte_in, cons, expr_eq, flat_map, if_then_else, is_byte, lambda, map, repeat, snoc, var,
        };

        let lim = || vec![(Label::from("lim"), ValueType::Base(BaseType::U64))];
        let mut module = FormatModule::new();
        let inner = module.define_format_args(
            "test.inner",
            lim(),
            if_then_else(
                expr_eq(var("lim"), Expr::U64(0)),
                Format::Fail,
                cons(
                    is_byte(b'('),
                    snoc(repeat(byte_in(b'a'..=b'z')), is_byte(b')')),
                ),
            ),
        );
        let chars = module.define_format_args(
            "test.chars",
            lim(),
            map(
                repeat(inner.call_args(vec![var("lim")])),
                lambda("xs", flat_map(lambda("x", var("x")), var("xs"))),
            ),
        );
        TypeChecker::infer_module(&module, &chars.call_args(vec![Expr::U64(2)]))
            .expect("a Fail branch is bottom");
    }

    /// A member of a recursive batch can keep the value of `Format::Fail` in its result and also
    /// project from it, which leaves that value's type as a projection of nothing in particular.
    #[test]
    fn batch_member_projects_from_fail_value() {
        use crate::helper::{is_byte, record, record_proj, tuple_proj, var};

        for (what, proj) in [
            ("tuple", tuple_proj(var("v"), 0)),
            ("record", record_proj(var("v"), "field")),
        ] {
            let mut module = FormatModule::new();
            let dead = record([("v", Format::Fail), ("x", compute(proj))]);
            let body = Format::Union(vec![
                Format::Variant("leaf".into(), Box::new(is_byte(b'L'))),
                Format::Variant(
                    "node".into(),
                    Box::new(Format::Tuple(vec![is_byte(b'N'), Format::RecVar(0)])),
                ),
                Format::Variant(
                    "dead".into(),
                    Box::new(Format::Tuple(vec![is_byte(b'D'), dead])),
                ),
            ]);
            let refs = module.define_batch_recvar(vec![("test.rec", body)]);
            let ValueType::Union(branches) = module.get_format_type(refs[0].get_level()) else {
                panic!("{what}: not a union");
            };
            assert_eq!(branches["leaf"], ValueType::U8, "{what}");

            let program =
                crate::decoder::Compiler::compile_program(&module, &refs[0].call()).unwrap();
            let decodes = |input: &[u8]| program.run(crate::read::ReadCtxt::new(input)).is_ok();
            assert!(decodes(b"NNL"), "{what}");
            assert!(!decodes(b"ND"), "{what}");
        }
    }
}
