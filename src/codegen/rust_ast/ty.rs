use super::*;

/// Set of types that are eligible for `ReadArray<'a, _>`.
///
/// Includes native [`MarkerType`]s as well as machine-generated adhoc types that
/// are the result of successful compilation of `ViewFormat::ReadArray(_len, FixedReadKind::FixedFormat(_t))`
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FixedSizeType {
    Marker(MarkerType),
    Adhoc(LocalType),
}

impl FixedSizeType {
    pub(crate) fn type_name(&self) -> Label {
        match self {
            FixedSizeType::Marker(mt) => Label::Borrowed(mt.name()),
            FixedSizeType::Adhoc(lt) => Label::Owned(lt.to_fragment().to_string()),
        }
    }
}

impl ToFragment for FixedSizeType {
    fn to_fragment(&self) -> Fragment {
        match self {
            FixedSizeType::Marker(mt) => mt.to_fragment(),
            FixedSizeType::Adhoc(lt) => lt.to_fragment(),
        }
    }
}

/// Entry-type for representing type-level constructions in Rust, for use in function signatures and return types,
/// the field-types of struct definitions, and expression-level type annotations.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum RustType {
    Atom(AtomType),
    AnonTuple(Vec<RustType>),
    /// Catch-all for generics that we may not be able or willing to hardcode
    Verbatim(Label, Option<Box<UseParams>>),
    ReadArray(RustLt, FixedSizeType),
    ViewObject(RustLt),
}

impl RustType {
    pub const UNIT: RustType = RustType::Atom(AtomType::Prim(PrimType::Unit));

    /// Returns the RustType representation of an externally-defined and imported type `<name>`.
    pub fn imported(name: impl Into<Label>) -> Self {
        Self::Atom(AtomType::TypeRef(LocalType::External(name.into())))
    }

    /// Returns the RustType representation of a locally-defined type whose index in the code-generation table
    /// is `ix` and whose identifier is `name`.
    pub fn defined(ix: usize, name: impl Into<Label>, params: UseParams) -> Self {
        let params = if params.is_empty() {
            None
        } else {
            Some(Box::new(params))
        };
        Self::Atom(AtomType::TypeRef(LocalType::LocalDef(
            ix,
            name.into(),
            params,
        )))
    }

    pub fn as_local_type(&self) -> Option<&LocalType> {
        match self {
            RustType::Atom(AtomType::TypeRef(lt)) => Some(lt),
            _ => None,
        }
    }

    pub fn as_decl_index(&self) -> Option<usize> {
        match self {
            RustType::Atom(AtomType::TypeRef(LocalType::LocalDef(ix, ..))) => Some(*ix),
            _ => None,
        }
    }

    /// Maps the provided RustType according to the transformation `T -> Vec<T>`
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn vec_of(inner: Self) -> Self {
        Self::Atom(AtomType::Comp(CompType::Vec(Box::new(inner))))
    }

    /// Constructs an anonymous tuple-type representative over an iterable collection of RustType elements.
    pub fn anon_tuple(elts: impl IntoIterator<Item = Self>) -> Self {
        Self::AnonTuple(elts.into_iter().collect())
    }

    /// Returns a RustType given a verbatim string-form of the type-level constructor to use,
    /// with an optional list of generic arguments to parameterize it with.
    pub fn verbatim(con: impl Into<Label>, params: Option<UseParams>) -> Self {
        Self::Verbatim(con.into(), params.map(Box::new))
    }

    /// Predicate function that determines whether concrete values of the given RustType should be borrowed
    /// before being used in signatures of, or when passed in as arguments to, top-level decoder functions.
    pub fn should_borrow_for_arg(&self) -> bool {
        match self {
            RustType::Atom(atom_type) => match atom_type {
                AtomType::Comp(ct) => match ct {
                    // REVIEW - arbitrarily altering the types of parameters from their elaborated type in generated code leads to extraneous clones where references occur
                    CompType::Vec(..) => true,
                    CompType::RecBox(..) => {
                        // NOTE - it doesn't seem likely that RecBox will ever crop up in a Decoder function argument, but we neither want to ignore that happening nor panic
                        log::warn!(
                            "RecBox unexpected to occur in param-lists, but it does here: {self:?}"
                        );
                        true
                    }
                    CompType::Borrow(..) => false,
                    CompType::Option(t) => t.should_borrow_for_arg(),
                    CompType::Result(t_ok, _t_err) => t_ok.should_borrow_for_arg(),
                    CompType::RawSlice(..) => {
                        unreachable!("raw slice should always be behind a ref")
                    }
                    CompType::PhantomData(..) => {
                        unreachable!("phantom-data should not be used as argument")
                    }
                },
                AtomType::TypeRef(local) => match local {
                    // REVIEW - shallow wrappers around vec should be treated as if vec, but that is difficult to achieve without more state-info from generation process
                    LocalType::LocalDef(_ix, ..) => false,
                    LocalType::External(..) => false,
                },
                AtomType::Prim(..) | AtomType::Signed(..) => false,
            },
            // REVIEW - are there cases where we want to selectively borrow anon-tuples (and if so, distributive or unified)?
            RustType::AnonTuple(_elts) => false,
            RustType::Verbatim(..) => false,
            RustType::ReadArray(..) => !READ_ARRAY_IS_COPY,
            RustType::ViewObject(..) => false,
        }
    }

    /// Converts any special-cases of `RustType` that should be borrowed before being used in signatures of, or when passed in as arguments to, top-level decoder functions.
    ///
    /// Returns `ty` if no conversion is necessary (i.e. the type need not be borrowed or has no special-case rules), and a borrow of `ty` for lifetime `lt` and mutability `m` otherwise.
    pub fn selective_borrow(lt: Option<RustLt>, m: Mut, ty: RustType) -> Self {
        if ty.should_borrow_for_arg() {
            Self::borrow_of(lt, m, ty)
        } else {
            ty
        }
    }

    /// Helper for calling [`RustType::borrow_of`] without a named lifetime and with [`Mut::Immutable`].
    pub fn borrow_immutable_elided(self) -> Self {
        Self::borrow_of(None, Mut::Immutable, self)
    }

    /// Constructs a `RustType` representing `&'a (mut|) T` from parameters representing `'a` (optional),
    /// the mutability of the reference, and `T`, respectively.
    ///
    /// # Notes
    ///
    /// For immutable borrows only, performs an implicit dereference of `ty` when constructing the actual `RustType`.
    /// For example, `Vec<T>` is mapped to `[T]` before the (immutable) borrow is applied.
    pub fn borrow_of(lt: Option<RustLt>, m: Mut, ty: RustType) -> Self {
        let ty = if m.is_mutable() { ty } else { ty.deref_tgt() };
        Self::Atom(AtomType::Comp(CompType::Borrow(lt, m, Box::new(ty))))
    }

    /// Constructs a `RustType` representing `Result<T, E>` from parameters representing `T` and `E`, respectively.
    pub fn result_of(ok_type: RustType, err_type: RustType) -> RustType {
        Self::Atom(AtomType::Comp(CompType::Result(
            Box::new(ok_type),
            Box::new(err_type),
        )))
    }

    /// Returns `Some(PrimType)` if `self` is a primitive type, and `None` otherwise.
    pub fn try_as_prim(&self) -> Option<PrimType> {
        match self {
            RustType::Atom(AtomType::Prim(pt)) => Some(*pt),
            _ => None,
        }
    }

    /// Returns `true` if seq-formats ([`Format::Sequence`](crate::Format::Sequence)) of type `Seq(<self>)` should prefer to use
    /// fixed-size arrays (`[T; N]`) over vectors (`Vec<T>`) during construction. An additional parameter,
    /// the length of the sequence (`len`), is passed in to guide the decision, as simple types can be
    /// preferable as vectors depending more on the length of the sequence than anything else.
    pub(crate) fn prefer_array(&self, _n: usize) -> bool {
        // REVIEW - currently, we would need to orchestrate the correct decision at multiple layers, which would take a lot of work
        false
    }

    /// Returns `true` if `self` is a known-`Copy` `RustType`.
    ///
    /// # Note
    ///
    /// Though superficially similar to [`can_be_copy`](Self::can_be_copy), these methods serve starkly different purposes.
    ///
    /// The in-crate use-case for `RustType::is_copy` is as a direct heuristic on pattern-introspection on
    /// `Some` (or similar) should be destructive (when `true`) or referential (when `false`) to allow for
    /// the more natural type of the bound value to be available in the rhs block without having to explicitly
    /// dereference, clone, or otherwise perturb the usage-sites of the bound variables.
    ///
    /// In contrast, the in-crate use-case for `RustType::can_be_copy` is to determine whether the presence
    /// of a `RustType` (i.e. the received `self`) as a recursive element within the body of some abstract
    /// `RustTypeDef` would preclude a `Copy` implementation on that definition.
    pub(crate) fn is_copy(&self) -> bool {
        match self.try_as_prim() {
            // NOTE - all PrimTypes are Copy, and only PrimTypes care specifically about being owned or referenced in terms of what operations we perform on them in the RHS
            Some(_pt) => true,
            _ => false,
        }
    }

    /// Returns `true` if self is a sequence or slice type, i.e. `Vec<T>` or `[T]` (or a borrow of either).
    pub(crate) fn is_seq_or_slice(&self) -> bool {
        match self {
            RustType::Atom(AtomType::Comp(CompType::Vec(..) | CompType::RawSlice(..))) => true,
            RustType::Atom(AtomType::Comp(CompType::Borrow(_, _, inner))) => {
                inner.is_seq_or_slice()
            }
            _ => false,
        }
    }

    /// For types with a more natural dereference for borrowing (e.g. `[T]` instead of `Vec<T>`), returns the dereferenced type.
    ///
    /// Otherwise, returns `self`.
    fn deref_tgt(self) -> RustType {
        match self {
            RustType::Atom(AtomType::Comp(CompType::Vec(t))) => {
                RustType::Atom(AtomType::Comp(CompType::RawSlice(t)))
            }
            this => this,
        }
    }

    /// Returns the first named lifetime occurring in `self`, if any.
    ///
    /// This is the lifetime parameter that any type or function embedding `self` must declare;
    /// built-in lifetimes ([`RustLt::Static`], [`RustLt::Wild`]) are skipped over, as they are never declared.
    pub(crate) fn lt_param(&self) -> Option<&LtIdent> {
        match self {
            RustType::Atom(atom_type) => atom_type.lt_param(),
            RustType::AnonTuple(rust_types) => rust_types.iter().find_map(|t| t.lt_param()),
            RustType::Verbatim(_, rust_params) => rust_params
                .as_deref()?
                .lt_params
                .iter()
                .find_map(RustLt::as_named),
            RustType::ReadArray(lt, _) | RustType::ViewObject(lt) => lt.as_named(),
        }
    }

    /// Mutatably performs an alpha-conversion (re-labeling) of the lifetime parameter associated with `self`, if any, to `new_lt`.
    ///
    /// If `self` has no lifetime parameter, this is a no-op.
    pub(crate) fn alpha_convert_lifetime(&mut self, new_lt: RustLt) {
        match self {
            RustType::Atom(atom_type) => atom_type.alpha_convert_lifetime(new_lt),
            RustType::AnonTuple(rust_types) => rust_types
                .iter_mut()
                .for_each(|t| t.alpha_convert_lifetime(new_lt.clone())),
            RustType::Verbatim(_, rust_params) => {
                if let Some(rust_params) = rust_params.as_deref_mut() {
                    assert_eq!(rust_params.lt_params.len(), 1);
                    rust_params.lt_params[0] = new_lt;
                }
            }
            RustType::ReadArray(lt, _) | RustType::ViewObject(lt) => *lt = new_lt,
        }
    }

    /// Attempts to convert `self` into a `NumType`, returning `Some(NumType)` if successful and `None` otherwise.
    pub(crate) fn try_as_num(&self) -> Option<NumType> {
        match self {
            RustType::Atom(at) => match at {
                AtomType::Prim(PrimType::Unsigned(ut)) => Some(NumType::U(*ut)),
                AtomType::Signed(it) => Some(NumType::I(*it)),
                AtomType::Prim(_other) => None,
                AtomType::Comp(..) | AtomType::TypeRef(..) => None,
            },
            RustType::AnonTuple(..)
            | RustType::ReadArray(..)
            | RustType::Verbatim(..)
            | RustType::ViewObject(..) => None,
        }
    }

    /// If `self` is directly `Vec<T>` for some `T`, returns `Some(T)`.
    ///
    /// Otherwise, returns `None`.
    pub(crate) fn as_vec_type(&self) -> Option<&RustType> {
        match self {
            RustType::Atom(AtomType::Comp(CompType::Vec(inner))) => Some(inner),
            _ => None,
        }
    }
}

/// Takes an optional parameter-list and replaces a single lifetime parameter (if any) with `new_lt`.
///
/// If the parameter-list is `None`, or it is `Some` but contains no lifetime parameters, this is a no-op.
fn hotswap_lt(params: &mut Option<Box<UseParams>>, new_lt: RustLt) {
    if let Some(params) = params.as_deref_mut() {
        assert_eq!(params.lt_params.len(), 1);
        params.lt_params[0] = new_lt;
    }
}

impl RustType {
    /// Conservative heuristic for determining whether it is possible to implement the `Copy` trait
    /// on a `RustTypeDef` containing embedded values of this `RustType` without causing a compiler error.
    ///
    /// Returns `true` if `self` is a primitive type, an immutable reference,
    /// or if it is an anonymous tuple, `Option`, or `Result` of such value-types.
    ///
    /// # Notes
    ///
    /// Because inference is performed locally, all [`LocalType::LocalDef`] items are reported as not copyable,
    /// even when they are locally-defined with a `#[derive(Copy)]` attribute.
    ///
    /// For a true answer that solves for LocalDef using additionally provided state,
    /// use [`CopyEligible::copy_hint`](analysis::CopyEligible::copy_hint) instead.
    pub(crate) fn can_be_copy(&self) -> bool {
        match self {
            RustType::Atom(at) => match at {
                AtomType::Prim(..) => true,
                AtomType::Signed(..) => true,
                // This estimate is conservative and stateless, so we cannot solve TypeRef and instead default to false, the more conservative answer
                AtomType::TypeRef(..) => false,
                AtomType::Comp(ct) => match ct {
                    CompType::Vec(_) | CompType::RecBox(_) => false,
                    CompType::Option(t) => t.can_be_copy(),
                    CompType::Result(t_ok, t_err) => t_ok.can_be_copy() && t_err.can_be_copy(),
                    CompType::Borrow(_lt, m, _t) => !m.is_mutable(),
                    CompType::RawSlice(_) => {
                        log::error!("raw slice should not exist outside of ref context");
                        false
                    }
                    CompType::PhantomData(..) => true,
                },
            },
            RustType::AnonTuple(args) => args.iter().all(|t| t.can_be_copy()),
            // NOTE - Without lexical analysis rules or more information stored in Verbatim, there is no way to judge any Verbatim Copy-safe, so we always report false
            RustType::Verbatim(..) => false,
            RustType::ReadArray(..) => READ_ARRAY_IS_COPY,
            RustType::ViewObject(..) => VIEW_OBJECT_IS_COPY,
        }
    }
}

impl ToFragment for RustType {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustType::Atom(at) => at.to_fragment(),
            RustType::AnonTuple(args) => {
                let inner = args.iter().map(|elt| elt.to_fragment());
                let mut elems = Fragment::seq(inner, Some(Fragment::string(", ")));
                // NOTE - Rust 1-tuples need an explicit ',' after the sole element
                if args.len() == 1 {
                    elems.append(Fragment::Char(','));
                }
                elems.delimit(Fragment::Char('('), Fragment::Char(')'))
            }
            // NOTE - verbatim constructors are engine-provided and printed as-is, without sanitization
            RustType::Verbatim(con, params) => Fragment::String(con.clone())
                .cat(Fragment::opt(params.as_deref(), RustParams::to_fragment)),
            RustType::ReadArray(lt, mt) => {
                let params = RustParams {
                    lt_params: vec![lt.clone()],
                    ty_params: vec![mt.clone()],
                };
                Fragment::string("ReadArray").cat(params.to_fragment())
            }
            RustType::ViewObject(lt) => {
                let params = UseParams::from_lt(lt.clone());
                // REVIEW[epic=hardcoded] - using crate::parser::view::View for View-Objects
                Fragment::string("View").cat(params.to_fragment())
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum AtomType<T = Box<RustType>, U = T>
where
    T: Sized,
    U: Sized,
{
    TypeRef(LocalType),
    Prim(PrimType),
    Signed(MachineSint),
    Comp(CompType<T, U>),
}

impl AtomType {
    fn lt_param(&self) -> Option<&LtIdent> {
        match self {
            AtomType::TypeRef(local_type) => match local_type {
                LocalType::LocalDef(_, _, params) => params
                    .as_deref()?
                    .lt_params
                    .iter()
                    .find_map(RustLt::as_named),
                _ => None,
            },
            AtomType::Prim(..) | AtomType::Signed(..) => None,
            AtomType::Comp(ct) => ct.lt_param(),
        }
    }

    fn alpha_convert_lifetime(&mut self, new_lt: RustLt) {
        match self {
            AtomType::TypeRef(local_type) => match local_type {
                LocalType::LocalDef(_, _, params) => hotswap_lt(params, new_lt),
                _ => (),
            },
            AtomType::Prim(..) | AtomType::Signed(..) => (),
            AtomType::Comp(ct) => ct.alpha_convert_lifetime(new_lt),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum LocalType {
    LocalDef(usize, Label, Option<Box<UseParams>>),
    External(Label),
}

impl ToFragment for LocalType {
    fn to_fragment(&self) -> Fragment {
        match self {
            Self::LocalDef(_, lab, params) => {
                if let Some(params) = params
                    && !params.is_empty()
                {
                    lab.to_fragment().cat(params.to_fragment())
                } else {
                    lab.to_fragment()
                }
            }
            Self::External(lab) => lab.to_fragment(),
        }
    }
}

impl<T, U> ToFragment for AtomType<T, U>
where
    T: Sized + ToFragment,
    U: Sized + ToFragment,
{
    fn to_fragment(&self) -> Fragment {
        match self {
            AtomType::TypeRef(local_type) => local_type.to_fragment(),
            AtomType::Prim(pt) => pt.to_fragment(),
            AtomType::Signed(p_ext) => p_ext.to_fragment(),
            AtomType::Comp(ct) => ct.to_fragment(),
        }
    }
}

// ANCHOR - markertype-enum
/// Representatives for `smallsorts::binary::*` marker-types.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord, Hash)]
pub(crate) enum MarkerType {
    U8,
    U16Be,
    U32Be,
    U64Be,
    I8,
    I16Be,
    I32Be,
    I64Be,
}

impl MarkerType {
    #[expect(unused)]
    pub const fn get_fixed_size(self) -> usize {
        match self {
            MarkerType::U8 => size_of::<u8>(),
            MarkerType::U16Be => size_of::<u16>(),
            MarkerType::U32Be => size_of::<u32>(),
            MarkerType::U64Be => size_of::<u64>(),
            MarkerType::I8 => size_of::<i8>(),
            MarkerType::I16Be => size_of::<i16>(),
            MarkerType::I32Be => size_of::<i32>(),
            MarkerType::I64Be => size_of::<i64>(),
        }
    }

    /// The bare identifier of the `smallsorts::binary::*` marker-type this variant represents.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            MarkerType::U8 => "U8",
            MarkerType::U16Be => "U16Be",
            MarkerType::U32Be => "U32Be",
            MarkerType::U64Be => "U64Be",
            MarkerType::I8 => "I8",
            MarkerType::I16Be => "I16Be",
            MarkerType::I32Be => "I32Be",
            MarkerType::I64Be => "I64Be",
        }
    }

    /// Converts an endian-qualified [`BaseKind`] into the corresponding marker-type.
    ///
    /// Panics on a little-endian `kind`, as the runtime does not yet support little-endian
    /// primitive reads (mirroring the `unimplemented!` arms in `model::read_array_from_view`
    /// and `decoder::read_base` for the same case).
    pub(crate) fn from_base_kind_endian(kind: BaseKind<Endian>) -> Self {
        match kind {
            BaseKind::U8 => MarkerType::U8,
            BaseKind::I8 => MarkerType::I8,
            BaseKind::U16Ext(Endian::Be) => MarkerType::U16Be,
            BaseKind::I16Ext(Endian::Be) => MarkerType::I16Be,
            BaseKind::U32Ext(Endian::Be) => MarkerType::U32Be,
            BaseKind::I32Ext(Endian::Be) => MarkerType::I32Be,
            BaseKind::U64Ext(Endian::Be) => MarkerType::U64Be,
            BaseKind::I64Ext(Endian::Be) => MarkerType::I64Be,
            // NOTE - little-endian reads are unsupported in allsorts
            BaseKind::U16Ext(Endian::Le)
            | BaseKind::U32Ext(Endian::Le)
            | BaseKind::U64Ext(Endian::Le)
            | BaseKind::I16Ext(Endian::Le)
            | BaseKind::I32Ext(Endian::Le)
            | BaseKind::I64Ext(Endian::Le) => {
                unimplemented!(
                    "from_base_kind_endian:cannot convert {:?} to MarkerType\n\t(MarkerType models allsorts::binary marker-types, which are all big-endian)",
                    kind
                )
            }
        }
    }
}

impl From<BaseKind> for MarkerType {
    fn from(bk: BaseKind) -> Self {
        match bk {
            BaseKind::U8 => MarkerType::U8,
            BaseKind::U16 => MarkerType::U16Be,
            BaseKind::U32 => MarkerType::U32Be,
            BaseKind::U64 => MarkerType::U64Be,
            BaseKind::I8 => MarkerType::I8,
            BaseKind::I16 => MarkerType::I16Be,
            BaseKind::I32 => MarkerType::I32Be,
            BaseKind::I64 => MarkerType::I64Be,
        }
    }
}

impl ToFragment for MarkerType {
    fn to_fragment(&self) -> Fragment {
        Fragment::string(self.name())
    }
}

/// Names the imported `smallsorts::binary::*` marker-type corresponding to `self`, for use as
/// e.g. an explicit turbofish type-argument (`view.as_read_array::<U16Be>(len)`).
impl From<MarkerType> for RustType {
    fn from(mt: MarkerType) -> Self {
        RustType::imported(mt.name())
    }
}

#[derive(Debug)]
pub struct InvalidMarkerTypeError(PrimType);

impl std::fmt::Display for InvalidMarkerTypeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid marker type: {:?}", self.0)
    }
}

impl std::error::Error for InvalidMarkerTypeError {}

impl TryFrom<PrimType> for MarkerType {
    type Error = InvalidMarkerTypeError;

    fn try_from(pt: PrimType) -> Result<Self, Self::Error> {
        match pt {
            PrimType::Unsigned(mu) => Ok(mu.into()),
            _ => Err(InvalidMarkerTypeError(pt)),
        }
    }
}

impl From<MachineUint> for MarkerType {
    fn from(mu: MachineUint) -> Self {
        match mu {
            MachineUint::U8 => MarkerType::U8,
            MachineUint::U16 => MarkerType::U16Be,
            MachineUint::U32 => MarkerType::U32Be,
            MachineUint::U64 => MarkerType::U64Be,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MachineUint {
    U8,
    U16,
    U32,
    U64,
}

impl MachineUint {
    pub const fn upper_bound(&self) -> usize {
        match self {
            MachineUint::U8 => u8::MAX as usize,
            MachineUint::U16 => u16::MAX as usize,
            MachineUint::U32 => u32::MAX as usize,
            MachineUint::U64 => u64::MAX as usize,
        }
    }

    pub const fn to_static_str(self) -> &'static str {
        match self {
            MachineUint::U8 => "u8",
            MachineUint::U16 => "u16",
            MachineUint::U32 => "u32",
            MachineUint::U64 => "u64",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord, Hash)]
pub(crate) enum PrimType {
    Unit,
    Bool,
    Char,
    Unsigned(MachineUint),
    Usize,
}

impl PrimType {
    pub const U8: PrimType = PrimType::Unsigned(MachineUint::U8);
    pub const U16: PrimType = PrimType::Unsigned(MachineUint::U16);
    pub const U32: PrimType = PrimType::Unsigned(MachineUint::U32);
    pub const U64: PrimType = PrimType::Unsigned(MachineUint::U64);
}

impl PrimType {
    pub(super) fn is_numeric(&self) -> bool {
        matches!(self, PrimType::Unsigned(..) | PrimType::Usize)
    }

    pub(super) fn compare_width(pt0: PrimType, pt1: PrimType) -> Option<Ordering> {
        match (pt0, pt1) {
            (PrimType::Unit, _) | (_, PrimType::Unit) => None,
            (PrimType::Char, _) | (_, PrimType::Char) => None,
            (PrimType::Bool, _) | (_, PrimType::Bool) => None,
            (PrimType::U8, PrimType::U8) => Some(Ordering::Equal),
            (PrimType::U8, _) => Some(Ordering::Less),
            (_, PrimType::U8) => Some(Ordering::Greater),
            (PrimType::U16, PrimType::U16) => Some(Ordering::Equal),
            (PrimType::U16, _) => Some(Ordering::Less),
            (_, PrimType::U16) => Some(Ordering::Greater),
            (PrimType::U32, PrimType::U32) => Some(Ordering::Equal),
            (PrimType::U32, _) => Some(Ordering::Less),
            (_, PrimType::U32) => Some(Ordering::Greater),
            (PrimType::U64 | PrimType::Usize, PrimType::U64 | PrimType::Usize) => {
                Some(Ordering::Equal)
            }
        }
    }
}

impl From<BaseType> for PrimType {
    fn from(value: BaseType) -> Self {
        match value {
            BaseType::Bool => PrimType::Bool,
            BaseType::U8 => PrimType::U8,
            BaseType::U16 => PrimType::U16,
            BaseType::U32 => PrimType::U32,
            BaseType::U64 => PrimType::U64,
            BaseType::Char => PrimType::Char,
        }
    }
}

impl ToFragment for PrimType {
    fn to_fragment(&self) -> Fragment {
        Fragment::string(match self {
            PrimType::Unit => "()",
            PrimType::Bool => "bool",
            PrimType::Char => "char",
            PrimType::Usize => "usize",
            PrimType::Unsigned(mu) => mu.to_static_str(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MachineSint {
    I8,
    I16,
    I32,
    I64,
}

impl MachineSint {
    pub const fn to_static_str(self) -> &'static str {
        match self {
            MachineSint::I8 => "i8",
            MachineSint::I16 => "i16",
            MachineSint::I32 => "i32",
            MachineSint::I64 => "i64",
        }
    }
}

impl std::fmt::Display for MachineSint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.to_static_str())
    }
}

impl ToFragment for MachineSint {
    fn to_fragment(&self) -> Fragment {
        Fragment::string(self.to_static_str())
    }
}

impl From<ExtIntType> for AtomType {
    fn from(value: ExtIntType) -> Self {
        let ExtIntType::Prim(ext_prim) = value;
        match ext_prim {
            ExtPrimInt::U8 => AtomType::Prim(PrimType::U8),
            ExtPrimInt::U16 => AtomType::Prim(PrimType::U16),
            ExtPrimInt::U32 => AtomType::Prim(PrimType::U32),
            ExtPrimInt::U64 => AtomType::Prim(PrimType::U64),
            ExtPrimInt::I8 => AtomType::Signed(MachineSint::I8),
            ExtPrimInt::I16 => AtomType::Signed(MachineSint::I16),
            ExtPrimInt::I32 => AtomType::Signed(MachineSint::I32),
            ExtPrimInt::I64 => AtomType::Signed(MachineSint::I64),
        }
    }
}

/// Given a lifetime identifier, with or without its leading tick, constructs the corresponding `RustLt`.
///
/// `static` and `_` yield [`RustLt::Static`] and [`RustLt::Wild`]; any other name yields [`RustLt::Named`].
///
/// # Example
///
/// ```ignore
/// assert_eq!(lt("'_"), RustLt::Wild);
/// assert_eq!(lt("static"), RustLt::Static);
/// assert_eq!(lt("'a"), RustLt::Named(LtIdent::new("a")));
/// ```
pub fn lt(ident: impl IntoLabel) -> RustLt {
    let ident: Label = ident.into();
    match ident.strip_prefix('\'').unwrap_or(&ident) {
        "static" => RustLt::Static,
        "_" => RustLt::Wild,
        _ => RustLt::Named(LtIdent::new(ident)),
    }
}

/// AST type for Rust Lifetimes
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RustLt {
    /// `'static`
    Static,
    /// `'_`
    Wild,
    /// A named (user-declarable) lifetime
    Named(LtIdent),
}

impl RustLt {
    /// Returns the identifier of this lifetime if it is [`RustLt::Named`] (and therefore declarable).
    pub(crate) fn as_named(&self) -> Option<&LtIdent> {
        match self {
            RustLt::Named(ident) => Some(ident),
            RustLt::Static | RustLt::Wild => None,
        }
    }
}

impl ToFragment for LtIdent {
    fn to_fragment(&self) -> Fragment {
        Fragment::String(self.render().into())
    }
}

impl ToFragment for RustLt {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustLt::Static => Fragment::string("'static"),
            RustLt::Wild => Fragment::string("'_"),
            RustLt::Named(ident) => ident.to_fragment(),
        }
    }
}

/// Compound type that is either unary over `T` or binary over `T, U`.
///
/// If not specified, `U` will implicitly have the same type as `T`
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum CompType<T = Box<RustType>, U = T> {
    /// Representation of `Vec<X>`
    Vec(T),
    /// Representation of `[X]`, which is only valid in the context of a borrow, e.g. `&[X]` or `&mut [X]`
    RawSlice(T),
    /// Representation of `Option<X>`
    Option(T),
    /// Representation of `Result<X, Y>`
    Result(T, U),
    /// Common representation of `&X` or `&mut X`, with an optional lifetime parameter
    Borrow(Option<RustLt>, Mut, T),
    /// Representation of `std::marker::PhantomData<X>`
    PhantomData(T),
    /// Representation of `Box<X>` specifically in the context of auto-recursive or mutually-recursive types (separate from the theoretical boxing done via `HeapOptimize`)
    RecBox(T),
}

impl CompType {
    fn lt_param(&self) -> Option<&LtIdent> {
        match self {
            CompType::Vec(t) => t.lt_param(),
            CompType::RawSlice(t) => t.lt_param(),
            CompType::Option(t) => t.lt_param(),
            CompType::Result(t, _) => t.lt_param(),
            CompType::Borrow(rust_lt, _, t) => rust_lt
                .as_ref()
                .and_then(RustLt::as_named)
                .or_else(|| t.lt_param()),
            CompType::PhantomData(t) => t.lt_param(),
            CompType::RecBox(t) => t.lt_param(),
        }
    }

    fn alpha_convert_lifetime(&mut self, new_lt: RustLt) {
        match self {
            CompType::Vec(t) => t.alpha_convert_lifetime(new_lt),
            CompType::RawSlice(t) => t.alpha_convert_lifetime(new_lt),
            CompType::Option(t) => t.alpha_convert_lifetime(new_lt),
            CompType::Result(t, _) => {
                t.alpha_convert_lifetime(new_lt);
            }
            CompType::Borrow(Some(rust_lt), _, t) => {
                *rust_lt = new_lt.clone();
                t.alpha_convert_lifetime(new_lt);
            }
            CompType::Borrow(None, _, t) => t.alpha_convert_lifetime(new_lt),
            CompType::PhantomData(t) => t.alpha_convert_lifetime(new_lt),
            CompType::RecBox(t) => t.alpha_convert_lifetime(new_lt),
        }
    }
}

impl<T, U> ToFragment for CompType<T, U>
where
    T: ToFragment,
    U: ToFragment,
{
    fn to_fragment(&self) -> Fragment {
        match self {
            CompType::Option(inner) => {
                let tmp = inner.to_fragment();
                tmp.delimit(Fragment::string("Option<"), Fragment::Char('>'))
            }
            CompType::Vec(inner) => {
                let tmp = inner.to_fragment();
                tmp.delimit(Fragment::string("Vec<"), Fragment::Char('>'))
            }
            CompType::RawSlice(inner) => {
                let tmp = inner.to_fragment();
                tmp.delimit(Fragment::Char('['), Fragment::Char(']'))
            }
            CompType::Result(ok, err) => {
                let tmp = ok
                    .to_fragment()
                    .intervene(Fragment::string(", "), err.to_fragment());
                tmp.delimit(Fragment::string("Result<"), Fragment::Char('>'))
            }
            CompType::Borrow(lt, _mut, ty) => {
                let f_lt = Fragment::opt(lt.as_ref(), <RustLt as ToFragment>::to_fragment);
                let f_mut = _mut.to_fragment();
                let f_aux = Fragment::intervene(f_lt, Fragment::Char(' '), f_mut);
                let f_body = Fragment::intervene(f_aux, Fragment::Char(' '), ty.to_fragment());
                Fragment::cat(Fragment::Char('&'), f_body)
            }
            CompType::PhantomData(inner) => {
                let tmp = inner.to_fragment();
                // REVIEW - do we import instead of qualifying here?
                tmp.delimit(
                    Fragment::string("std::marker::PhantomData<"),
                    Fragment::Char('>'),
                )
            }
            CompType::RecBox(inner) => {
                let tmp = inner.to_fragment();
                tmp.delimit(Fragment::string("Box<"), Fragment::Char('>'))
            }
        }
    }
}

impl From<PrimType> for AtomType {
    fn from(value: PrimType) -> Self {
        Self::Prim(value)
    }
}

impl From<CompType<Box<RustType>>> for AtomType {
    fn from(value: CompType<Box<RustType>>) -> Self {
        Self::Comp(value)
    }
}

impl From<AtomType> for RustType {
    fn from(value: AtomType) -> Self {
        Self::Atom(value)
    }
}

impl From<PrimType> for RustType {
    fn from(value: PrimType) -> Self {
        Self::from(AtomType::from(value))
    }
}

impl From<NumType> for RustType {
    fn from(value: NumType) -> Self {
        match value {
            NumType::U(u) => RustType::from(u),
            NumType::I(i) => RustType::from(i),
        }
    }
}

impl From<MachineUint> for RustType {
    fn from(value: MachineUint) -> Self {
        Self::from(AtomType::from(PrimType::Unsigned(value)))
    }
}

impl From<MachineSint> for RustType {
    fn from(value: MachineSint) -> Self {
        Self::from(AtomType::Signed(value))
    }
}

impl From<ExtIntType> for RustType {
    fn from(value: ExtIntType) -> Self {
        Self::from(AtomType::from(value))
    }
}

impl From<CompType<Box<RustType>>> for RustType {
    fn from(value: CompType<Box<RustType>>) -> Self {
        Self::from(AtomType::from(value))
    }
}

impl TryFrom<ValueType> for RustType {
    type Error = ValueType;

    fn try_from(value: ValueType) -> Result<Self, Self::Error> {
        match value {
            // NOTE - this is actually `!`, properly speaking, but `!` can silently coerce to `()` so it oughtn't be a problem
            ValueType::Empty => Ok(RustType::UNIT),
            // REVIEW[epic=hardcoded] - we have to hardcode a lifetime for now
            ValueType::ViewObj => Ok(RustType::ViewObject(lt(DEFAULT_LT))),
            ValueType::Base(BaseType::Bool) => Ok(PrimType::Bool.into()),
            ValueType::Base(BaseType::Char) => Ok(PrimType::Char.into()),
            ValueType::U8 => Ok(PrimType::U8.into()),
            ValueType::U16 => Ok(PrimType::U16.into()),
            ValueType::U32 => Ok(PrimType::U32.into()),
            ValueType::U64 => Ok(PrimType::U64.into()),
            ValueType::Signed(s) => Ok(MachineSint::from(s).into()),
            ValueType::NumericHole => Err(value),
            ValueType::Tuple(mut vs) => {
                let mut buf = Vec::with_capacity(vs.len());
                for v in vs.drain(..) {
                    buf.push(Self::try_from(v)?);
                }
                Ok(Self::AnonTuple(buf))
            }
            ValueType::Seq(t) => {
                let inner = Self::try_from(t.as_ref().clone())?;
                Ok(CompType::<Box<RustType>>::Vec(Box::new(inner)).into())
            }
            ValueType::Option(t) => {
                let inner = Self::try_from(t.as_ref().clone())?;
                Ok(RustType::Atom(AtomType::Comp(CompType::Option(Box::new(
                    inner,
                )))))
            }
            ValueType::PhantomData(t) => {
                let inner = Self::try_from(t.as_ref().clone())?;
                Ok(RustType::Atom(AtomType::Comp(CompType::PhantomData(
                    Box::new(inner),
                ))))
            }
            ValueType::Any | ValueType::Record(..) | ValueType::Union(..) | ValueType::Rec(_) => {
                Err(value)
            }
        }
    }
}
