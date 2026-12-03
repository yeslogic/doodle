use std::borrow::Cow;
use std::cmp::Ordering;
use std::rc::Rc;

pub(crate) mod analysis;
pub(crate) mod ident;
pub(crate) mod rebind;
pub(crate) mod resolve;

use crate::numeric::elaborator::IntType as ExtIntType;
use crate::numeric::elaborator::PrimInt as ExtPrimInt;
pub(crate) use ident::LtIdent;
use ident::sanitize_label;

use crate::codegen::model::{DEFAULT_LT, READ_ARRAY_IS_COPY, VIEW_OBJECT_IS_COPY};
use crate::output::{Fragment, FragmentBuilder};

use crate::precedence::{Precedence, cond_paren};
use crate::valuetype::{BaseNumType, SignedIntType};
use crate::{BaseKind, BaseType, Endian, IntoLabel, Label, ValueType};

/// Enum-type (currently degenerate) for specifying the visibility of a top-level item
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) enum Visibility {
    /// Equivalent to leaving out any visibility keywords (i.e. as if `pub(self)`)
    #[default]
    Implicit,
    Public,
}

impl Visibility {
    fn add_vis(&self, item: Fragment) -> Fragment {
        match self {
            Self::Implicit => item,
            Self::Public => Fragment::cat(Fragment::string("pub "), item),
        }
    }
}

// FIXME - this shouldn't be open-coded but it will do for now
pub(crate) struct AllowAttr(Label);

impl From<Label> for AllowAttr {
    fn from(value: Label) -> Self {
        AllowAttr(value)
    }
}

impl ToFragment for AllowAttr {
    fn to_fragment(&self) -> Fragment {
        Fragment::cat(
            Fragment::string("allow"),
            Fragment::string(self.0.clone()).delimit(Fragment::Char('('), Fragment::Char(')')),
        )
    }
}

pub(crate) enum ModuleAttr {
    /// Module-level `#![allow(...)]`
    Allow(AllowAttr),
    /// Module-level `#![cfg_attr(rustfmt, rustfmt::skip)]`
    // REVIEW - this feels a bit like a hack since it is a hard-coded one-off
    RustFmtSkip,
}

impl ToFragment for ModuleAttr {
    fn to_fragment(&self) -> Fragment {
        match self {
            ModuleAttr::Allow(allow_attr) => Fragment::string("#!").cat(
                allow_attr
                    .to_fragment()
                    .delimit(Fragment::Char('['), Fragment::Char(']')),
            ),
            ModuleAttr::RustFmtSkip => Fragment::string("#!").cat(
                // NOTE - "rustfmt::skip" by itself is flagged as unstable and breaks compilation
                Fragment::string("cfg_attr(rustfmt, rustfmt::skip)")
                    .delimit(Fragment::Char('['), Fragment::Char(']')),
            ),
        }
    }
}

pub(crate) struct RustSubmodule(Visibility, Label);

impl RustSubmodule {
    pub fn new(label: impl IntoLabel) -> Self {
        RustSubmodule(Visibility::default(), label.into())
    }

    pub fn new_pub(label: impl IntoLabel) -> Self {
        RustSubmodule(Visibility::Public, label.into())
    }
}

impl ToFragment for RustSubmodule {
    fn to_fragment(&self) -> Fragment {
        self.0
            .add_vis(Fragment::cat(
                Fragment::string("mod "),
                self.1.to_fragment(),
            ))
            .cat(Fragment::Char(';'))
    }
}

#[derive(Default)]
pub(crate) struct RustProgram {
    mod_level_attrs: Vec<ModuleAttr>,
    submodules: Vec<RustSubmodule>,
    imports: Vec<RustImport>,
    items: Vec<RustItem>,
}

impl FromIterator<RustItem> for RustProgram {
    fn from_iter<T: IntoIterator<Item = RustItem>>(iter: T) -> Self {
        Self {
            imports: Vec::new(),
            items: Vec::from_iter(iter),
            ..Default::default()
        }
    }
}

impl RustProgram {
    // pub fn new() -> Self {
    //     RustProgram {
    //         mod_level_attrs: Vec::new(),
    //         submodules: Vec::new(),
    //         imports: Vec::new(),
    //         items: Vec::new(),
    //     }
    // }

    pub fn add_module_attr(&mut self, attr: ModuleAttr) {
        self.mod_level_attrs.push(attr)
    }

    pub fn add_submodule(&mut self, submodule: RustSubmodule) {
        self.submodules.push(submodule)
    }

    pub fn add_import(&mut self, import: RustImport) {
        self.imports.push(import)
    }
}

impl ToFragment for RustProgram {
    fn to_fragment(&self) -> Fragment {
        let mut frags = FragmentBuilder::new();
        for mod_level_attr in self.mod_level_attrs.iter() {
            frags.push(mod_level_attr.to_fragment().cat_break());
        }
        if !self.mod_level_attrs.is_empty() {
            frags.push(Fragment::Empty.cat_break());
        }
        for submodule in self.submodules.iter() {
            frags.push(submodule.to_fragment().cat_break());
        }
        if !self.submodules.is_empty() {
            frags.push(Fragment::Empty.cat_break());
        }

        for import in self.imports.iter() {
            frags.push(import.to_fragment().cat_break());
        }

        if !self.imports.is_empty() {
            frags.push(Fragment::Empty.cat_break());
        }

        for item in self.items.iter() {
            frags.push(item.to_fragment().cat_break().cat_break());
        }
        frags.finalize()
    }
}

pub(crate) struct RustImport {
    pub(crate) path: Vec<Label>,
    pub(crate) uses: RustImportItems,
}

impl ToFragment for RustImport {
    fn to_fragment(&self) -> Fragment {
        let keyword = Fragment::string("use");
        let spec = Fragment::seq(
            self.path
                .iter()
                .cloned()
                .map(Fragment::String)
                .chain(std::iter::once(self.uses.to_fragment())),
            Some(Fragment::string("::")),
        );
        keyword
            .intervene(Fragment::Char(' '), spec)
            .cat(Fragment::Char(';'))
    }
}

/// Representation for the specifications of what items should be imported from a module in a top-level or block-local `use` expression.
pub(crate) enum RustImportItems {
    /// Glob-imports from a single module
    Wildcard,
    Singleton(Label),
}

impl ToFragment for RustImportItems {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustImportItems::Wildcard => Fragment::Char('*'),
            RustImportItems::Singleton(lbl) => Fragment::String(lbl.clone()),
        }
    }
}

/// Top-level declared item (e.g. struct definitions and functions)
pub(crate) struct RustItem {
    vis: Visibility,
    attrs: Vec<RustAttr>,
    doc_comment: Option<RustDocComment>,
    decl: RustDecl,
}

type CommentLine = Label;

#[derive(Clone, Debug)]
pub(crate) struct RustDocComment {
    lines: Vec<CommentLine>,
}

impl ToFragment for RustDocComment {
    fn to_fragment(&self) -> Fragment {
        // REVIEW - consider a Fragment token that is either newline (if not at column 1) or no-op (if at column 1)
        Fragment::seq(
            self.lines
                .iter()
                .map(|line| Fragment::string("/// ").cat(Fragment::String(line.clone()))),
            Some(Fragment::Char('\n')),
        )
    }
}

/// Specialized pseudo-bitflags implementation that directly implies Clone when Copy is set
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(u8)]
#[allow(dead_code)]
pub(crate) enum TraitSet {
    Empty = 0,
    Debug = 1,
    Clone = 2,
    #[default]
    DebugClone = 3,
    Copy = 6, // 4 for Copy itself, BitOr'd with 2 for the implied Clone
    DebugCopy = 7,
}

impl std::ops::BitAnd<TraitSet> for TraitSet {
    type Output = TraitSet;

    fn bitand(self, rhs: TraitSet) -> Self::Output {
        unsafe { std::mem::transmute(self as u8 & rhs as u8) }
    }
}

impl std::ops::BitOr<TraitSet> for TraitSet {
    type Output = TraitSet;

    fn bitor(self, rhs: TraitSet) -> Self::Output {
        unsafe { std::mem::transmute(self as u8 | rhs as u8) }
    }
}

impl TraitSet {
    /// Returns true if `self` contains all traits in `subset`
    pub fn contains(self, subset: TraitSet) -> bool {
        self & subset == subset
    }

    pub fn into_label_vec(self) -> Vec<Label> {
        let mut labels = Vec::with_capacity((self as u8).count_ones() as usize);
        if self.contains(Self::Debug) {
            labels.push(Label::from("Debug"));
        }
        if self.contains(Self::Copy) {
            labels.push(Label::from("Copy"));
        }
        if self.contains(Self::Clone) {
            labels.push(Label::from("Clone"));
        }
        labels
    }

    pub fn into_attr(self) -> RustAttr {
        RustAttr::DeriveTraits(DeclDerives(self.into_label_vec()))
    }
}

impl RustItem {
    /// Returns the attributes to be attached to the declaration `decl` based on the traits in `traits`
    fn generate_attrs(decl: &RustDecl, traits: TraitSet) -> Vec<RustAttr> {
        match decl {
            RustDecl::TypeDef(..) => vec![traits.into_attr()],
            RustDecl::Function(_) => Vec::new(),
            RustDecl::TraitImpl(_) => Vec::new(),
        }
    }

    /// Promotes a standalone declaration to a top-level item with implicitly 'default' visibility (i.e. `pub(self)`).
    ///
    /// Attaches the specified set of derive-traits `traits` to the declaration if it is a type definition.
    ///
    /// Equivalent to `from_decl` when called on function declarations or trait impl blocks.
    pub fn from_decl_with_traits(decl: RustDecl, traits: TraitSet) -> Self {
        let attrs = Self::generate_attrs(&decl, traits);
        Self::from_parts_no_doc(decl, Default::default(), attrs)
    }

    /// Promotes a standalone declaration to a top-level item with explicit 'pub' visibility.
    ///
    /// Attaches the specified set of derive-traits `traits` to the declaration if it is a type definition.
    ///
    /// Currently, this argument is ignored for functions.
    pub fn pub_decl_with_traits(decl: RustDecl, traits: TraitSet) -> Self {
        let attrs = Self::generate_attrs(&decl, traits);
        Self::from_parts_no_doc(decl, Visibility::Public, attrs)
    }

    /// Promotes a standalone declaration to a top-level item with the specified visibility and attributes,
    /// without any accompanying doc-comments.
    fn from_parts_no_doc(decl: RustDecl, vis: Visibility, attrs: Vec<RustAttr>) -> Self {
        Self {
            attrs,
            vis,
            doc_comment: None,
            decl,
        }
    }

    /// Promotes a type/function declaration or trait-impl to a top-level item with implicit 'pub(self)' visibility.
    ///
    /// For type declarations in particular, attaches the default set of derive-traits (currently, `Debug` and `Clone`).
    ///
    /// For more fine-control over the traits that are derived for type-declarations, use [`from_decl_with_traits`](Self::from_decl_with_traits).
    #[inline]
    pub fn from_decl(decl: RustDecl) -> Self {
        Self::from_decl_with_traits(decl, TraitSet::default())
    }

    /// Given an iterable container of `RustDecl`s, returns an iterable container of `RustItem`s produced via [`from_decl`](Self::from_decl).
    pub fn from_decls(decls: impl IntoIterator<Item = RustDecl>) -> impl Iterator<Item = Self> {
        decls.into_iter().map(Self::from_decl)
    }

    /// Promotes a type declaration to a top-level item with implicit 'pub(self)' visibility and the default set of derive-traits
    /// (currently, `Debug` and `Clone`).
    ///
    /// For more fine-control over the traits that are derived, use [`pub_decl_with_traits`](Self::pub_decl_with_traits).
    #[inline]
    #[allow(dead_code)]
    pub fn pub_decl(decl: RustDecl) -> Self {
        Self::pub_decl_with_traits(decl, TraitSet::default())
    }

    /// Given an existing `RustItem`, returns a new `RustItem` with the specified doc-comment.
    ///
    /// # Panics
    ///
    /// Will panic if the `RustItem` already has a doc-comment.
    pub fn with_comment<Text: IntoLabel>(
        mut self,
        comment: impl IntoIterator<Item = Text>,
    ) -> Self {
        if let Some(doc_comment) = self.doc_comment.as_mut() {
            // We only want to call this once because doc-comments are exclusive
            unreachable!("RustItem already has a doc comment: {doc_comment:?}");
        };
        self.doc_comment = Some(RustDocComment {
            lines: comment.into_iter().map(Text::into).collect::<Vec<Label>>(),
        });
        self
    }
}

impl ToFragment for RustItem {
    fn to_fragment(&self) -> Fragment {
        let mut builder = FragmentBuilder::new();
        if let Some(com) = &self.doc_comment {
            builder.push(com.to_fragment().cat_break());
        }
        for attr in self.attrs.iter() {
            builder.push(attr.to_fragment().cat_break());
        }
        builder
            .finalize()
            .cat(self.vis.add_vis(self.decl.to_fragment()))
    }
}

type TraitName = Label;

#[derive(Debug, Clone)]
pub enum RustAttr {
    DeriveTraits(DeclDerives),
}

impl ToFragment for RustAttr {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustAttr::DeriveTraits(derives) => derives.to_fragment(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DeclDerives(Vec<TraitName>);

impl ToFragment for DeclDerives {
    fn to_fragment(&self) -> Fragment {
        let DeclDerives(traits) = self;
        if traits.is_empty() {
            Fragment::Empty
        } else {
            ToFragment::paren_list(traits)
                .delimit(Fragment::string("#[derive"), Fragment::Char(']'))
        }
    }
}

#[derive(Clone, Debug)]
pub enum TraitItem {
    AssocType(Label, Option<Box<DefParams>>, Box<RustType>),
    /// A trait-associated const definition: `const <name>: <ty> = <expr>;`
    Const(Label, Box<RustType>, RustExpr),
    Method(RustFn),
}

impl ToFragment for TraitItem {
    fn to_fragment(&self) -> Fragment {
        match self {
            TraitItem::AssocType(name, params, ty) => Fragment::string("type ")
                .cat(name.to_fragment())
                .cat(Fragment::opt(params.as_deref(), DefParams::to_fragment))
                .cat(Fragment::string(" = "))
                .cat(ty.to_fragment())
                .cat(Fragment::Char(';')),
            TraitItem::Const(name, ty, expr) => Fragment::string("const ")
                .cat(name.to_fragment())
                .cat(Fragment::string(": "))
                .cat(ty.to_fragment())
                .cat(Fragment::string(" = "))
                .cat(expr.to_fragment_precedence(Precedence::Top))
                .cat(Fragment::Char(';')),
            TraitItem::Method(method) => method.to_fragment(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RustTraitImpl {
    pub(crate) param_bindings: Option<Box<DefParams>>,
    pub(crate) trait_name: TraitName,
    pub(crate) trait_params: Option<Box<UseParams>>,
    pub(crate) on_type: Box<RustType>,
    pub(crate) body: Vec<TraitItem>,
}

impl ToFragment for RustTraitImpl {
    fn to_fragment(&self) -> Fragment {
        let RustTraitImpl {
            param_bindings,
            trait_name,
            trait_params,
            on_type,
            body,
        } = self;
        let mut builder = FragmentBuilder::new();
        builder.push(Fragment::string("impl"));
        if let Some(bindings) = param_bindings {
            builder.push(bindings.to_fragment());
        }
        builder.push(Fragment::Char(' '));
        builder.push(trait_name.to_fragment());
        if let Some(params) = trait_params {
            builder.push(params.to_fragment());
        }
        builder.push(Fragment::string(" for "));
        builder.push(on_type.to_fragment());
        builder.push(Fragment::Char(' '));
        builder.push(<TraitItem as ToFragment>::block_sep(
            body,
            Fragment::Char('\n'),
        ));
        builder.finalize()
    }
}

#[derive(Clone, Debug)]
pub(crate) enum RustDecl {
    TypeDef(Label, RustTypeDecl),
    Function(RustFn),
    TraitImpl(RustTraitImpl),
}

impl RustDecl {
    #[expect(dead_code)]
    pub fn type_def(lab: impl IntoLabel, def: RustTypeDef) -> Self {
        Self::TypeDef(lab.into(), RustTypeDecl { def, lt: None })
    }

    /// Lifts an iterable container of `RUs`
    pub fn trait_blocks(
        trait_impls: impl IntoIterator<Item = RustTraitImpl>,
    ) -> impl Iterator<Item = RustDecl> {
        trait_impls.into_iter().map(RustDecl::TraitImpl)
    }
}

impl ToFragment for RustDecl {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustDecl::TypeDef(name, RustTypeDecl { def, lt }) => {
                let identifier = if let Some(lt) = lt {
                    name.to_fragment().cat(
                        lt.to_fragment()
                            .delimit(Fragment::Char('<'), Fragment::Char('>')),
                    )
                } else {
                    name.to_fragment()
                };
                let keyword = Fragment::string(def.keyword_for());
                keyword
                    .intervene(Fragment::Char(' '), identifier)
                    .intervene(Fragment::Char(' '), def.to_fragment())
            }
            RustDecl::Function(fn_def) => fn_def.to_fragment(),
            RustDecl::TraitImpl(trait_impl) => trait_impl.to_fragment(),
        }
    }
}

/// Generic representation for a list of lifetime- and type-parameters, generic over the types used to represent
/// each of those two components
#[derive(Clone, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct RustParams<Lt, Ty> {
    pub(crate) lt_params: Vec<Lt>,
    pub(crate) ty_params: Vec<Ty>,
}

impl<Lt, Ty> Default for RustParams<Lt, Ty> {
    fn default() -> Self {
        Self {
            lt_params: Default::default(),
            ty_params: Default::default(),
        }
    }
}

/// Representation of the abstract, name-only parameters used in the definition of a type or function
pub(crate) type DefParams = RustParams<LtIdent, Label>;
/// Representation of the concrete, specific parameters used when locally invoking a function or qualifying a type
pub(crate) type UseParams = RustParams<RustLt, RustType>;

impl<Lt, Ty> RustParams<Lt, Ty> {
    pub fn new() -> Self {
        Self {
            lt_params: Vec::new(),
            ty_params: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.lt_params.is_empty() && self.ty_params.is_empty()
    }

    pub fn from_lt(lt: Lt) -> Self {
        Self {
            lt_params: vec![lt],
            ty_params: Vec::new(),
        }
    }

    /// Creates a new `RustParams` with a single type parameter.
    ///
    /// For convenience, allows the argument to be any type that has an `Into<Ty>` implementation.
    /// For example, if `Ty` is `RustType`, types like [`AtomType`] and [`CompType`] can be used directly,
    /// as they implement `Into<Ty>`.
    pub fn from_ty(ty: impl Into<Ty>) -> Self {
        Self {
            lt_params: Vec::new(),
            ty_params: vec![ty.into()],
        }
    }
}

impl<Lt, Ty> RustParams<Lt, Ty> {
    pub fn push_lifetime(&mut self, lt: impl Into<Lt>) {
        self.lt_params.push(lt.into())
    }

    #[allow(dead_code)]
    pub fn push_type(&mut self, ty: impl Into<Ty>) {
        self.ty_params.push(ty.into())
    }
}

impl<Lt, Ty> ToFragment for RustParams<Lt, Ty>
where
    Lt: ToFragment,
    Ty: ToFragment,
{
    fn to_fragment(&self) -> Fragment {
        let all = Iterator::chain(
            self.lt_params.iter().map(Lt::to_fragment),
            self.ty_params.iter().map(Ty::to_fragment),
        );
        Fragment::seq(all, Some(Fragment::string(", ")))
            .delimit(Fragment::Char('<'), Fragment::Char('>'))
    }
}

/// Representation for the signature, both arguments and return type, for a non-closure function
#[derive(Clone, Debug)]
pub(crate) struct FnSig {
    /// List of arguments with accompanying type annotations
    args: Vec<(Label, RustType)>,
    /// Return type (assumed to be unit if omitted)
    ret: Option<Box<RustType>>,
}

impl FnSig {
    pub fn new(args: Vec<(Label, RustType)>, ret: Option<Box<RustType>>) -> Self {
        Self { args, ret }
    }
}

impl ToFragment for (Label, RustType) {
    fn to_fragment(&self) -> Fragment {
        self.0
            .to_fragment()
            .intervene(Fragment::string(": "), self.1.to_fragment())
    }
}

impl ToFragment for FnSig {
    fn to_fragment(&self) -> Fragment {
        ToFragment::paren_list(self.args.iter()).intervene(
            Fragment::string(" -> "),
            Fragment::opt(self.ret.as_deref(), RustType::to_fragment),
        )
    }
}

/// Representation for standalone functions declared either inline or top-level in Rust
#[derive(Clone, Debug)]
pub(crate) struct RustFn {
    /// Function name
    name: Label,
    /// Optional list of generic lifetimes and types for the function declaration
    params: Option<DefParams>,
    /// Signature, including both input parameters and return type
    sig: FnSig,
    /// List of statements comprising the body of the function
    body: Vec<RustStmt>,
    /// Whether this function is declared `unsafe fn` rather than `fn` (e.g. for implementing a
    /// trait method with an `unsafe` signature, such as `ReadUnchecked::read_unchecked`).
    is_unsafe: bool,
}

impl RustFn {
    pub fn new<L: IntoLabel>(
        name: L,
        params: Option<DefParams>,
        sig: FnSig,
        body: Vec<RustStmt>,
    ) -> Self {
        Self {
            name: name.into(),
            params,
            sig,
            body,
            is_unsafe: false,
        }
    }

    pub(crate) fn new_unsafe<L: IntoLabel>(
        name: L,
        params: Option<DefParams>,
        sig: FnSig,
        body: Vec<RustStmt>,
    ) -> RustFn {
        Self {
            name: name.into(),
            params,
            sig,
            body,
            is_unsafe: true,
        }
    }
}

impl ToFragment for RustFn {
    fn to_fragment(&self) -> Fragment {
        let keyword = if self.is_unsafe {
            Fragment::string("unsafe fn ")
        } else {
            Fragment::string("fn ")
        };
        let f_name = Fragment::string(self.name.clone());
        let f_params = Fragment::opt(self.params.as_ref(), RustParams::to_fragment);
        let f_sig = self.sig.to_fragment();
        let body = RustStmt::block(self.body.iter());
        keyword
            .cat(f_name)
            .cat(f_params)
            .cat(f_sig)
            .cat(Fragment::Char(' '))
            .cat(body)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct RustTypeDecl {
    pub(crate) def: RustTypeDef,
    /// Declared lifetime parameter, if any
    pub(crate) lt: Option<LtIdent>,
}

impl RustTypeDecl {
    pub(crate) fn lt_param(&self) -> Option<&LtIdent> {
        self.lt.as_ref()
    }
}

/// Representation for both `struct` and `enum`-keyword declarations.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum RustTypeDef {
    Enum(Vec<RustVariant>),
    Struct(RustStruct),
}

impl RustTypeDef {
    /// Determines the Rust keyword associated with a particular type-definition, being one of `enum` or `struct`.
    pub const fn keyword_for(&self) -> &'static str {
        match self {
            Self::Enum(..) => "enum",
            Self::Struct(..) => "struct",
        }
    }

    pub fn to_fragment(&self) -> Fragment {
        match self {
            RustTypeDef::Enum(vars) => {
                let iter = vars.iter().map(RustVariant::to_fragment);
                let inner = Fragment::seq(iter, Some(Fragment::string(", ")));
                inner.delimit(Fragment::string("{ "), Fragment::string(" }"))
            }
            RustTypeDef::Struct(str) => str.to_fragment(),
        }
    }

    /// Rough heuristic to determine whether a `RustTypeDef` can derive `Copy` without resulting in a compiler error.
    pub(crate) fn can_be_copy(&self) -> bool {
        match self {
            RustTypeDef::Enum(variants) => variants.iter().all(|v| v.can_be_copy()),
            RustTypeDef::Struct(struct_def) => struct_def.can_be_copy(),
        }
    }
}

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
pub(crate) enum RustStruct {
    Record(Vec<(Label, RustType)>),
}

impl RustStruct {
    /// Rough heuristic to determine whether a `RustStruct` can derive `Copy` without resulting in a compiler error.
    ///
    /// See [`RustType::can_be_copy`] for more information on the limitations of this heuristic.
    pub(crate) fn can_be_copy(&self) -> bool {
        match self {
            RustStruct::Record(flds) => flds.iter().all(|(_, t)| t.can_be_copy()),
        }
    }
}

impl ToFragment for RustStruct {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustStruct::Record(flds) => {
                <(Label, RustType)>::block_sep(flds.iter(), Fragment::Char(','))
            }
        }
    }
}

impl ToFragment for Label {
    /// Special-case for sanitization of labels-as-identifiers rather than a direct identity-function.
    fn to_fragment(&self) -> Fragment {
        Fragment::String(sanitize_label(self, true))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum RustVariant {
    Unit(Label),
    Tuple(Label, Vec<RustType>),
}

impl RustVariant {
    pub(crate) fn get_label(&self) -> &Label {
        match self {
            RustVariant::Unit(lab) | RustVariant::Tuple(lab, _) => lab,
        }
    }

    /// Rough heuristic to determine whether an enum containing the given `RustVariant` can derive `Copy` without resulting in a compiler error.
    ///
    /// As a heuristic, this function is local-only, meaning a result of `true` merely indicates that the provided `RustVariant` itself is Copy-able,
    /// but not that the overall enum is necessarily Copyable given its other variants.
    pub(crate) fn can_be_copy(&self) -> bool {
        match self {
            RustVariant::Unit(_) => true,
            RustVariant::Tuple(_, elts) => elts.iter().all(RustType::can_be_copy),
        }
    }

    /// Returns the first named lifetime occurring in `self`, if any (c.f. [`RustType::lt_param`]).
    pub(crate) fn lt_param(&self) -> Option<&LtIdent> {
        match self {
            RustVariant::Unit(_) => None,
            RustVariant::Tuple(_, elts) => elts.iter().find_map(RustType::lt_param),
        }
    }
}

impl ToFragment for RustVariant {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustVariant::Unit(lab) => lab.to_fragment(),
            RustVariant::Tuple(lab, args) => {
                lab.to_fragment().cat(RustType::paren_list(args.iter()))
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
    fn is_numeric(&self) -> bool {
        matches!(self, PrimType::Unsigned(..) | PrimType::Usize)
    }

    fn compare_width(pt0: PrimType, pt1: PrimType) -> Option<Ordering> {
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

#[derive(Clone, Copy, Default, Eq, PartialEq, Debug, PartialOrd, Ord, Hash)]
pub(crate) enum Mut {
    #[default]
    Immutable,
    Mutable,
}

impl Mut {
    pub fn is_mutable(&self) -> bool {
        matches!(self, Self::Mutable)
    }
}

impl ToFragment for Mut {
    fn to_fragment(&self) -> Fragment {
        match self {
            Mut::Mutable => Fragment::string("mut"),
            Mut::Immutable => Fragment::Empty,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum RustEntity {
    Local(Label),
    Scoped(Vec<Label>, Label),
    /// Name of a function-like macro, without its trailing `!` (which is supplied when printed).
    Macro(Label),
}

impl ToFragment for RustEntity {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustEntity::Local(lbl) => lbl.to_fragment(),
            RustEntity::Scoped(path, lbl) => Fragment::seq(
                path.iter()
                    .chain(std::iter::once(lbl))
                    .map(Label::to_fragment),
                Some(Fragment::string("::")),
            ),
            RustEntity::Macro(name) => name.to_fragment().cat(Fragment::Char('!')),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SubIdent {
    ByPosition(usize),
    ByName(Label),
}

impl ToFragment for SubIdent {
    fn to_fragment(&self) -> Fragment {
        match self {
            SubIdent::ByPosition(ix) => Fragment::DisplayAtom(Rc::new(*ix)),
            SubIdent::ByName(lab) => lab.to_fragment(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum RustPrimLit {
    Boolean(bool),
    Numeric(RustNumLit),
    Char(char),
    String(Label),
}

#[derive(Debug, Clone)]
pub(crate) enum RustNumLit {
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    Usize(usize),
    SomeInt(BigInt),
}

impl TryFrom<RustNumLit> for usize {
    type Error = <BigInt as TryInto<usize>>::Error;

    fn try_from(value: RustNumLit) -> Result<Self, Self::Error> {
        Ok(match value {
            RustNumLit::U8(n) => n as usize,
            RustNumLit::U16(n) => n as usize,
            RustNumLit::U32(n) => n as usize,
            RustNumLit::U64(n) => n as usize,
            RustNumLit::Usize(n) => n,
            RustNumLit::SomeInt(big) => big.try_into()?,
        })
    }
}

impl ToFragment for RustNumLit {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustNumLit::U8(n) => Fragment::string(format!("{n}u8")),
            RustNumLit::U16(n) => Fragment::string(format!("{n}u16")),
            RustNumLit::U32(n) => Fragment::string(format!("{n}u32")),
            RustNumLit::U64(n) => Fragment::string(format!("{n}u64")),
            RustNumLit::Usize(n) => Fragment::string(format!("{n}")),
            RustNumLit::SomeInt(z) => Fragment::string(z.to_string()),
        }
    }
}

impl ToFragment for RustPrimLit {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustPrimLit::Boolean(b) => Fragment::DisplayAtom(Rc::new(*b)),
            RustPrimLit::Numeric(n) => n.to_fragment(),
            RustPrimLit::Char(c) => Fragment::DisplayAtom(Rc::new(*c))
                .delimit(Fragment::Char('\''), Fragment::Char('\'')),
            RustPrimLit::String(s) => {
                let hashes = "#".repeat(raw_str_hashes(s));
                Fragment::String(s.clone()).delimit(
                    Fragment::string(format!("r{hashes}\"")),
                    Fragment::string(format!("\"{hashes}")),
                )
            }
        }
    }
}

/// Number of `#`s a raw string literal around `s` needs: one more than the longest run of `#`s
/// following a `"` in `s` (so `s` cannot end the literal early), and at least one.
fn raw_str_hashes(s: &str) -> usize {
    let longest = s
        .split('"')
        .skip(1)
        .map(|rest| rest.len() - rest.trim_start_matches('#').len())
        .max()
        .unwrap_or(0);
    longest + 1
}

/// Specification of a method to be called on a receiver object.
///
/// When using [`MethodSpecifier::Arbitrary`], [`SubIdent::ByName`] should be used, and [`SubIdent::ByPosition`] is not typically valid.
///
/// If a [`CommonMethod`] is defined for the method in question, or ought be defined, then [`MethodSpecifier::Common`] should be used over
/// [`MethodSpecifier::Arbitrary`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MethodSpecifier {
    /// Any method name
    Arbitrary(SubIdent),
    /// A specific common method hardcoded into the model
    Common(CommonMethod),
}

impl MethodSpecifier {
    pub const LEN: Self = Self::Common(CommonMethod::Len);
    pub const IS_EMPTY: Self = Self::Common(CommonMethod::IsEmpty);
}

impl From<SubIdent> for MethodSpecifier {
    fn from(v: SubIdent) -> Self {
        Self::Arbitrary(v)
    }
}

impl From<CommonMethod> for MethodSpecifier {
    fn from(v: CommonMethod) -> Self {
        Self::Common(v)
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum CommonMethod {
    Len,
    IsEmpty,
}

impl CommonMethod {
    pub(crate) fn try_get_return_primtype(&self) -> Option<PrimType> {
        match self {
            CommonMethod::Len => Some(PrimType::Usize),
            CommonMethod::IsEmpty => Some(PrimType::Bool),
        }
    }
}

impl ToFragment for CommonMethod {
    fn to_fragment(&self) -> Fragment {
        match self {
            CommonMethod::Len => Fragment::string("len"),
            CommonMethod::IsEmpty => Fragment::string("is_empty"),
        }
    }
}

impl ToFragment for MethodSpecifier {
    fn to_fragment(&self) -> Fragment {
        match self {
            MethodSpecifier::Arbitrary(v) => v.to_fragment(),
            MethodSpecifier::Common(v) => v.to_fragment(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum StructExpr {
    Empty,
    Record(Vec<(Label, Option<RustExpr>)>),
    Tuple(Vec<RustExpr>),
}

impl ToFragment for StructExpr {
    fn to_fragment(&self) -> Fragment {
        match self {
            StructExpr::Record(fields) => Fragment::seq(
                fields.iter().map(|(lab, expr)| {
                    Fragment::intervene(
                        lab.to_fragment(),
                        Fragment::string(": "),
                        expr.as_ref().map_or(Fragment::Empty, |x| {
                            x.to_fragment_precedence(Precedence::Top)
                        }),
                    )
                }),
                Some(Fragment::string(", ")),
            )
            .delimit(Fragment::string(" { "), Fragment::string(" }")),
            StructExpr::Tuple(elts) => RustExpr::paren_list_prec(elts, Precedence::Top),
            StructExpr::Empty => Fragment::Empty,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct OwnedRustExpr {
    pub expr: Box<RustExpr>,
    pub kind: OwnedKind,
}

#[derive(Debug, Clone)]
pub(crate) enum OwnedKind {
    Cloned,
    Copied,
    Deref,
    Unresolved(Lens<RustType>),
}

#[derive(Debug, Clone)]
pub(crate) enum Lens<T> {
    /// Type of 'this'-object is directly known
    Ground(T),
    /// Type of 'this' is the element-type of the given lens-type
    ///
    /// (e.g. `ElemOf(Seq(T)) => this :: T`)
    ElemOf(Box<Lens<T>>),
    /// Type of 'this' is the type of the given field in the provided lens-type
    ///
    /// (e.g. `FieldAccess(ByPosition(0), (T, U)) => this :: T`)
    FieldAccess(SubIdent, Box<Lens<T>>),
    /// Type of 'this' is the parameter of the given lens-type which is implicitly a generic builtin type like `Option<T>`
    ///
    /// (e.g. `ParamOf(Option(T)) => this :: T`)
    ParamOf(Box<Lens<T>>),
}

impl Lens<RustType> {
    fn field(&self, field: Label) -> Lens<RustType> {
        Lens::FieldAccess(SubIdent::ByName(field), Box::new(self.clone()))
    }

    fn pos(&self, pos: usize) -> Lens<RustType> {
        Lens::FieldAccess(SubIdent::ByPosition(pos), Box::new(self.clone()))
    }

    fn elem(&self) -> Lens<RustType> {
        Lens::ElemOf(Box::new(self.clone()))
    }

    fn param(&self) -> Lens<RustType> {
        Lens::ParamOf(Box::new(self.clone()))
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum NumType {
    U(MachineUint),
    I(MachineSint),
}

impl NumType {
    pub const fn to_static_str(&self) -> &'static str {
        match self {
            NumType::U(p) => p.to_static_str(),
            NumType::I(p) => p.to_static_str(),
        }
    }
}

impl From<ExtPrimInt> for NumType {
    fn from(value: ExtPrimInt) -> Self {
        match value {
            ExtPrimInt::U8 => NumType::U(MachineUint::U8),
            ExtPrimInt::U16 => NumType::U(MachineUint::U16),
            ExtPrimInt::U32 => NumType::U(MachineUint::U32),
            ExtPrimInt::U64 => NumType::U(MachineUint::U64),
            ExtPrimInt::I8 => NumType::I(MachineSint::I8),
            ExtPrimInt::I16 => NumType::I(MachineSint::I16),
            ExtPrimInt::I32 => NumType::I(MachineSint::I32),
            ExtPrimInt::I64 => NumType::I(MachineSint::I64),
        }
    }
}

impl From<MachineUint> for NumType {
    fn from(v: MachineUint) -> Self {
        Self::U(v)
    }
}

impl From<MachineSint> for NumType {
    fn from(v: MachineSint) -> Self {
        Self::I(v)
    }
}

impl From<BaseNumType> for NumType {
    fn from(value: BaseNumType) -> Self {
        match value {
            BaseNumType::Unsigned(BaseType::U8) => NumType::U(MachineUint::U8),
            BaseNumType::Unsigned(BaseType::U16) => NumType::U(MachineUint::U16),
            BaseNumType::Unsigned(BaseType::U32) => NumType::U(MachineUint::U32),
            BaseNumType::Unsigned(BaseType::U64) => NumType::U(MachineUint::U64),
            BaseNumType::Unsigned(other) => unreachable!(
                "BaseNumType::Unsigned should only ever wrap a numeric BaseType (found {other:?})"
            ),
            BaseNumType::Signed(SignedIntType::I8) => NumType::I(MachineSint::I8),
            BaseNumType::Signed(SignedIntType::I16) => NumType::I(MachineSint::I16),
            BaseNumType::Signed(SignedIntType::I32) => NumType::I(MachineSint::I32),
            BaseNumType::Signed(SignedIntType::I64) => NumType::I(MachineSint::I64),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum RustExpr {
    /// Vacuous expression used in place of hardcoded `()`
    Void,
    Entity(RustEntity),
    ConstNum(crate::numeric::TypedConst, Option<NumType>),
    PrimitiveLit(RustPrimLit),
    ArrayLit(Vec<RustExpr>),
    /// When calling a method on a receiver, MethodCall is preferred over FieldAccess + FunctionCall
    /// `MethodCall(receiver, method, generics, args) -> <receiver>.<method>::<generics>(<args>)`
    ///
    /// `generics` is typically empty, in which case no turbofish (`::<...>`) is printed at all.
    MethodCall(Box<RustExpr>, MethodSpecifier, UseParams, Vec<RustExpr>),
    FieldAccess(Box<RustExpr>, SubIdent),
    /// Used for function-calls and tuple-struct constructor expressions
    FunctionCall(Box<RustExpr>, Vec<RustExpr>),
    Tuple(Vec<RustExpr>),
    Struct(Constructor, StructExpr),
    Owned(OwnedRustExpr),
    Borrow(Box<RustExpr>),
    BorrowMut(Box<RustExpr>),
    Try(Box<RustExpr>),
    Operation(RustOp),
    // REVIEW - Blocks without a final value are implicitly Unit, so maybe optimize for such cases by allowing the expr to be elided entirely (perhaps only if there is at least one statement)
    BlockScope(Vec<RustStmt>, Box<RustExpr>), // scoped block with a final value as an implicit return
    Control(Box<RustControl>),                // for control blocks that return a value
    Closure(RustClosure),                     // only simple lambdas for now
    Index(Box<RustExpr>, Box<RustExpr>),      // object, index
    Slice(Box<RustExpr>, Box<RustExpr>, Box<RustExpr>), // object, start ix, end ix (exclusive)
    RangeExclusive(Box<RustExpr>, Box<RustExpr>),
    ResultOk(Option<Label>, Box<RustExpr>),
    ResultErr(Box<RustExpr>),
    Macro(RustMacro),
    /// Abstract expression representing "owned-value form of `Option<&T>`". Takes [`OwnedKind`] to indicate how ownership should be obtained (e.g. clone/copy/dereference)
    OwnedOption(Box<RustExpr>, OwnedKind),
    // WIP - merge candidate with FunctionCall
    Invoke(FnEntity, Vec<RustExpr>),
}

/// AST type for 'function entities', which are either identifiers to stdlib/prelude functions
/// or synthetic functions (e.g. locally defined closures)
#[derive(Clone, Debug)]
pub enum FnEntity {
    /// Function already visible in the local scope via stdlib or prelude imports
    Specific { fname: RustEntity },
    /// Function that is defined only within the source-map of the RustModule, and does not otherwise exist
    Synthetic {
        fname: RustEntity,
        // FIXME - NumType here is a holdover from analytic-engine, where FnEntity originated
        type_params: Vec<NumType>,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum RustMacro {
    Matches(Box<RustExpr>, Vec<RustPattern>),
    Vec(VecExpr),
    Log(LogFn, LogMessage),
}

#[derive(Debug, Clone)]
pub struct LogMessage {
    pub format_string: Label,
    pub args: Vec<RustExpr>,
}

impl ToFragment for LogMessage {
    fn to_fragment(&self) -> Fragment {
        let args_fragment = Fragment::seq(
            self.args
                .iter()
                .map(|arg| arg.to_fragment_precedence(Precedence::Top)),
            Some(Fragment::string(", ")),
        );
        Fragment::intervene(
            Fragment::string(format!("\"{}\"", self.format_string)),
            Fragment::string(", "),
            args_fragment,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LogFn {
    Error,
    // Warn,
    // Info,
    // Debug,
    // Trace,
}

impl ToFragment for LogFn {
    fn to_fragment(&self) -> Fragment {
        match self {
            LogFn::Error => Fragment::string("log::error!"),
            // LogFn::Warn => Fragment::string("log::warn!"),
            // LogFn::Info => Fragment::string("log::info!"),
            // LogFn::Debug => Fragment::string("log::debug!"),
            // LogFn::Trace => Fragment::string("log::trace!"),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum VecExpr {
    Nil,
    #[expect(dead_code)]
    Single(Box<RustExpr>),
    #[expect(dead_code)]
    Repeat(Box<RustExpr>, Box<RustExpr>),
    List(Vec<RustExpr>),
}

impl RustExpr {
    pub const UNIT: Self = Self::Tuple(Vec::new());

    pub const NONE: Self = Self::Entity(RustEntity::Local(Label::Borrowed("None")));

    pub const TRUE: Self = Self::PrimitiveLit(RustPrimLit::Boolean(true));

    #[expect(dead_code)]
    pub const FALSE: Self = Self::PrimitiveLit(RustPrimLit::Boolean(false));

    pub const VEC_NIL: Self = RustExpr::Macro(RustMacro::Vec(VecExpr::Nil));

    pub const ARR_NIL: Self = RustExpr::ArrayLit(Vec::new());

    /// Returns `Some(varname)` if `self` is a simple entity-reference to identifier `varname`, and
    /// `None` otherwise.
    pub fn as_local(&self) -> Option<&Label> {
        match self {
            RustExpr::Entity(RustEntity::Local(v)) => Some(v),
            _ => None,
        }
    }

    pub fn lift_option(expr: Option<Self>) -> Self {
        match expr {
            Some(expr) => expr.wrap_some(),
            None => Self::NONE,
        }
    }

    #[expect(dead_code)]
    pub fn embed_match(scrutinee: Self, body: RustMatchBody<Vec<RustStmt>>) -> Self {
        match body {
            RustMatchBody::Irrefutable(mut cases) if cases.len() == 1 && cases[0].0.is_simple() => {
                let Some((MatchCaseLHS::Pattern(pat), mut stmts)) = cases.pop() else {
                    panic!("bad guard")
                };
                let let_bind = RustStmt::destructure(pat, scrutinee);
                stmts.insert(0, let_bind);
                match vec_stmts_to_block(stmts) {
                    None => unreachable!("unexpected no-value match expr in RustExpr::embed_match"),
                    Some((stmts, expr)) => Self::BlockScope(stmts, Box::new(expr)),
                }
            }
            _ => {
                let match_item = RustControl::Match(Box::new(scrutinee), body);
                Self::Control(Box::new(match_item))
            }
        }
    }

    pub(crate) fn local_tuple<Name: IntoLabel>(locals: impl IntoIterator<Item = Name>) -> Self {
        Self::Tuple(locals.into_iter().map(Self::local).collect())
    }

    pub fn local(name: impl Into<Label>) -> Self {
        Self::Entity(RustEntity::Local(name.into()))
    }

    /// Refers to a function-like macro by name (without trailing `!`), e.g. `macro_fn("unreachable").call_with([])`
    pub fn macro_fn(name: impl Into<Label>) -> Self {
        Self::Entity(RustEntity::Macro(name.into()))
    }

    pub fn num_lit<N: Into<usize>>(num: N) -> Self {
        Self::PrimitiveLit(RustPrimLit::Numeric(RustNumLit::Usize(num.into())))
    }

    #[inline]
    pub const fn bool_lit(b: bool) -> Self {
        Self::PrimitiveLit(RustPrimLit::Boolean(b))
    }

    #[inline]
    pub const fn u8lit(num: u8) -> Self {
        Self::PrimitiveLit(RustPrimLit::Numeric(RustNumLit::U8(num)))
    }

    #[inline]
    pub const fn u16lit(num: u16) -> Self {
        Self::PrimitiveLit(RustPrimLit::Numeric(RustNumLit::U16(num)))
    }

    #[inline]
    pub const fn u32lit(num: u32) -> Self {
        Self::PrimitiveLit(RustPrimLit::Numeric(RustNumLit::U32(num)))
    }

    #[inline]
    pub const fn u64lit(num: u64) -> RustExpr {
        Self::PrimitiveLit(RustPrimLit::Numeric(RustNumLit::U64(num)))
    }

    pub fn cast_as_usize(self) -> Self {
        Self::Operation(RustOp::AsCast(
            Box::new(self),
            RustType::from(PrimType::Usize),
        ))
    }

    pub fn scoped<Name: Into<Label>>(
        path: impl IntoIterator<Item = Name>,
        name: impl Into<Label>,
    ) -> Self {
        let labels = path.into_iter().map(|x| x.into()).collect::<Vec<Label>>();
        Self::Entity(RustEntity::Scoped(labels, name.into()))
    }

    pub fn borrow_of(self) -> Self {
        match self {
            // REVIEW - we need a more cohesive idea/model for where we want to borrow and what syntax is required for the desired semantics
            Self::Owned(OwnedRustExpr { expr, .. }) => match &*expr {
                Self::FieldAccess(..) => Self::Borrow(expr),
                _ => *expr,
            },
            other => Self::Borrow(Box::new(other)),
        }
    }

    pub fn field<Name>(self, name: Name) -> Self
    where
        Name: Into<Label> + AsRef<str>,
    {
        match self {
            Self::Owned(OwnedRustExpr { expr, kind }) => {
                let (expr, kind) = match kind {
                    OwnedKind::Unresolved(lens) => {
                        let lab = name.into();
                        let lens = lens.field(lab.clone());
                        (Box::new(expr.field(lab)), OwnedKind::Unresolved(lens))
                    }
                    _ => (Box::new(expr.field(name)), kind),
                };
                Self::Owned(OwnedRustExpr { expr, kind })
            }
            other => Self::FieldAccess(Box::new(other), SubIdent::ByName(name.into())),
        }
    }

    pub fn at_pos(self, n: usize) -> Self {
        match self {
            Self::Owned(OwnedRustExpr { expr, kind }) => match kind {
                OwnedKind::Cloned => unreachable!(
                    "tuple-position smart-constructor should not be used on decided-clone expressions"
                ),
                OwnedKind::Copied | OwnedKind::Deref => expr.at_pos(n),
                OwnedKind::Unresolved(lens) => Self::Owned(OwnedRustExpr {
                    expr: Box::new(expr.at_pos(n)),
                    kind: OwnedKind::Unresolved(lens.pos(n)),
                }),
            },
            other => Self::FieldAccess(Box::new(other), SubIdent::ByPosition(n)),
        }
    }

    pub fn index(self, ix: RustExpr) -> RustExpr {
        match self {
            Self::Owned(owned) => match owned {
                OwnedRustExpr {
                    kind: OwnedKind::Copied | OwnedKind::Deref,
                    expr: this,
                } => this.index(ix),
                OwnedRustExpr {
                    kind: OwnedKind::Unresolved(lens),
                    expr,
                } => Self::Owned(OwnedRustExpr {
                    expr: Box::new(expr.index(ix)),
                    kind: OwnedKind::Unresolved(lens.elem()),
                }),
                OwnedRustExpr {
                    kind: OwnedKind::Cloned,
                    ..
                } => {
                    unreachable!(
                        "index smart-constructor should only be used on undecided expressions"
                    );
                }
            },
            other => Self::Index(Box::new(other), Box::new(ix)),
        }
    }

    pub fn call_with(self, args: impl IntoIterator<Item = Self>) -> Self {
        Self::FunctionCall(Box::new(self), args.into_iter().collect())
    }

    pub fn call(self) -> Self {
        self.call_with(None)
    }

    pub fn negate(self) -> Self {
        RustExpr::Operation(RustOp::PrefixOp(PrefixOperator::BoolNot, Box::new(self)))
    }

    #[expect(dead_code)]
    pub fn gte(self, other: Self) -> Self {
        RustExpr::Operation(RustOp::InfixOp(
            InfixOperator::Gte,
            Box::new(self),
            Box::new(other),
        ))
    }

    #[expect(dead_code)]
    pub fn eq_to(self, other: Self) -> Self {
        RustExpr::Operation(RustOp::InfixOp(
            InfixOperator::Eq,
            Box::new(self),
            Box::new(other),
        ))
    }

    /// Helper method that transforms a `Vec<T>` (owned or borrowed) to `&[T]` with an inherited lifetime
    /// unpacking any top-level `RustExpr::Owned` variants to avoid inefficient (and unnecessary)
    /// clone-then-borrow constructs in the generated code.
    ///
    /// # Note
    ///
    /// This method must also produce valid code even when the receiver expression is already a slice.
    pub fn vec_as_slice(self) -> Self {
        let this = match self {
            Self::Owned(OwnedRustExpr { expr, .. }) => *expr,
            other => other.borrow_of(),
        };
        // NOTE - use prelude helper `slice_all` to avoid errant `.as_slice()` method on slice-receiver
        RustExpr::local("slice_all").call_with([this])
    }

    /// Helper method that calls the `len` method on the expression passed in,
    /// unpacking any top-level `RustExpr::CloneOf` variants to avoid inefficient (and unnecessary)
    /// clone-then-borrow constructs in the generated code.
    pub fn vec_len(self) -> Self {
        let this = match self {
            Self::Owned(OwnedRustExpr { expr, .. }) => expr,
            other => Box::new(other),
        };
        RustExpr::MethodCall(this, MethodSpecifier::LEN, UseParams::new(), Vec::new())
    }

    pub fn vec_is_empty(self) -> Self {
        let this = match self {
            Self::Owned(OwnedRustExpr { expr, .. }) => expr,
            other => Box::new(other),
        };
        RustExpr::MethodCall(
            this,
            MethodSpecifier::IS_EMPTY,
            UseParams::new(),
            Vec::new(),
        )
    }

    /// Invokes `<self>.<name>` as a callable method, passing in an empty list of arguments.
    pub fn call_method(self, name: impl Into<Label>) -> Self {
        self.call_method_with(name, None)
    }

    /// Invokes `<self>.<name>` as a callable method, passing in the argument list produced by iterating
    /// over `args`.
    pub fn call_method_with(
        self,
        name: impl Into<Label>,
        args: impl IntoIterator<Item = Self>,
    ) -> Self {
        RustExpr::MethodCall(
            Box::new(self),
            SubIdent::ByName(name.into()).into(),
            UseParams::new(),
            args.into_iter().collect(),
        )
    }

    /// Invokes `<self>.<name>::<ty_args>` as a callable method (i.e. using turbofish syntax to specify
    /// explicit generic type-arguments), passing in the argument list produced by iterating over `args`.
    #[allow(dead_code)]
    pub fn call_method_turbofish(
        self,
        name: impl Into<Label>,
        ty_args: impl IntoIterator<Item = RustType>,
        args: impl IntoIterator<Item = Self>,
    ) -> Self {
        RustExpr::MethodCall(
            Box::new(self),
            SubIdent::ByName(name.into()).into(),
            UseParams {
                lt_params: Vec::new(),
                ty_params: ty_args.into_iter().collect(),
            },
            args.into_iter().collect(),
        )
    }

    /// Produces the infix-operator term with surface syntax `<lhs> <op> <rhs>`.
    pub fn infix(lhs: Self, op: InfixOperator, rhs: Self) -> Self {
        Self::Operation(RustOp::InfixOp(op, Box::new(lhs), Box::new(rhs)))
    }

    /// Produces the most natural expression equivalent to `<self>?`.
    ///
    /// Cancels out `Result::Ok(...)`, and permeates `RustExpr::BlockScope` constructs to avoid overly complex syntactical
    /// productions.
    pub fn wrap_try(self) -> Self {
        match self {
            Self::ResultOk(_, inner) => *inner,
            Self::BlockScope(stmts, ret) => Self::BlockScope(stmts, Box::new(ret.wrap_try())),
            // REVIEW - consider whether there are any other special cases
            _ => Self::Try(Box::new(self)),
        }
    }

    pub fn str_lit(str: impl Into<Label>) -> Self {
        Self::PrimitiveLit(RustPrimLit::String(str.into()))
    }

    /// Attempts to solve for the PrimType of a given `RustExpr`, for soundness and purity checking
    /// (when determining whether an expression can have side-effects and therefore can be elided
    /// if its value is not required).
    ///
    /// Returning `None` if the expression cannot be statically determined to have a primitive type,
    /// or if determining the type is sufficiently complex.
    fn try_get_primtype(&self) -> Option<PrimType> {
        match self {
            RustExpr::Void => Some(PrimType::Unit),
            RustExpr::Entity(_) => None,
            RustExpr::PrimitiveLit(p_lit) => match p_lit {
                RustPrimLit::Boolean(..) => Some(PrimType::Bool),
                RustPrimLit::Numeric(n_lit) => match n_lit {
                    RustNumLit::U8(..) => Some(PrimType::U8),
                    RustNumLit::U16(..) => Some(PrimType::U16),
                    RustNumLit::U32(..) => Some(PrimType::U32),
                    RustNumLit::U64(..) => Some(PrimType::U64),
                    RustNumLit::Usize(..) => Some(PrimType::Usize),
                    RustNumLit::SomeInt(..) => None,
                },
                RustPrimLit::Char(..) => Some(PrimType::Char),
                RustPrimLit::String(..) => None,
            },
            RustExpr::ConstNum(_, hint) => match hint {
                Some(NumType::U(pt)) => Some(PrimType::Unsigned(*pt)),
                // REVIEW[epic=embedded-num] - depending on how we proceed, this may require changing
                Some(NumType::I(_)) => None,
                None => None,
            },
            RustExpr::Macro(RustMacro::Matches(..)) => Some(PrimType::Bool),
            RustExpr::Macro(RustMacro::Vec(..)) => None,
            RustExpr::Macro(RustMacro::Log(..)) => Some(PrimType::Unit),
            RustExpr::ArrayLit(..) => None,
            RustExpr::MethodCall(_recv, _method, _generics, _args) => {
                match _method {
                    MethodSpecifier::Common(cm) => {
                        // REVIEW - the current only CommonMethod, Len, is not well-defined over non-empty argument lists, but we don't check this
                        cm.try_get_return_primtype()
                    }
                    MethodSpecifier::Arbitrary(SubIdent::ByPosition(_)) => {
                        unreachable!("unexpected method call using numeric SubIdent")
                    }
                    MethodSpecifier::Arbitrary(SubIdent::ByName(name)) => {
                        if name.as_ref() == "len" && _args.is_empty() {
                            if cfg!(debug_assertions) {
                                // REVIEW - is this worth warning about or should it be an acceptable invocation?
                                eprintln!(
                                    "WARNING: `.len()` method should be specified as a `MethodSpecifier::Common`, but was called via `Arbitrary(SubIdent::ByName)` instead..."
                                );
                            }
                            // REVIEW - we don't really check anything about `_recv`, and really just assume that a `.len()` method will always return `usize`
                            Some(PrimType::Usize)
                        } else {
                            // REVIEW - we might want to log the number of times we hit this branch, and with what values, to see if there are any obvious cases to handle
                            None
                        }
                    }
                }
            }
            RustExpr::FieldAccess(obj, ident) => {
                match ident {
                    &SubIdent::ByPosition(ix) => match &**obj {
                        RustExpr::Tuple(tuple) | RustExpr::Struct(_, StructExpr::Tuple(tuple)) => {
                            if tuple.len() <= ix {
                                unreachable!(
                                    "bad tuple-index `_.{ix}` on {}-tuple {:?}",
                                    tuple.len(),
                                    tuple
                                );
                            }
                            tuple[ix].try_get_primtype()
                        }
                        _ => {
                            // REVIEW - at least notionally, it is hard to come up with any other cases that aren't invariably dead-ends
                            None
                        }
                    },
                    SubIdent::ByName(name) => match &**obj {
                        RustExpr::Struct(_con, StructExpr::Record(fields)) => {
                            for (field, val) in fields {
                                if field == name {
                                    if let Some(val) = val {
                                        return val.try_get_primtype();
                                    } else {
                                        // NOTE - solving a named-field pun requires non-local reasoning equivalent to solving `RustExpr::Entity`
                                        return None;
                                    }
                                }
                            }
                            unreachable!(
                                "missing struct-field `_.{name}` on struct expression: {obj:?}"
                            );
                        }
                        RustExpr::Struct(..) => unreachable!(
                            "bad indexing {ident:?} on non-record struct expression: {obj:?}"
                        ),
                        _ => {
                            // REVIEW - at least notionally, it is hard to come up with any other cases that aren't invariably dead-ends
                            None
                        }
                    },
                }
            }
            RustExpr::Struct(..) => None,
            RustExpr::Tuple(tuple) => match &tuple[..] {
                [] => Some(PrimType::Unit),
                [x] => x.try_get_primtype(),
                [_, ..] => None,
            },
            RustExpr::Index(seq, index) => {
                match &**seq {
                    RustExpr::ArrayLit(lits) => {
                        if index.try_get_primtype() == Some(PrimType::Usize) {
                            lits[0].try_get_primtype()
                        } else {
                            None
                        }
                    }
                    _ => {
                        // REVIEW - It is unclear whether adding logic to support anything more complex than an array literal would be worth it
                        // TODO - we might want to log the number of times we hit this branch, and with what values, to see if there are any obvious cases to handle
                        None
                    }
                }
            }
            RustExpr::FunctionCall(_fn, _args) => {
                // FIXME - there may be some functions we can predict the return values of, but for now we can leave this alone
                log::info!(
                    "try_get_primtype: encountered `FunctionCall` expression; fn = {_fn:?}, args = {{RustExpr}}[{}]",
                    _args.len()
                );
                None
            }
            RustExpr::Invoke(fn_ent, ..) => {
                match fn_ent {
                    // FIXME - as with FunctionCall above, there may be some functions we can predict the return values of, but for now we are just trying to get things working
                    FnEntity::Specific { .. } => None,
                    FnEntity::Synthetic { .. } => None,
                }
            }
            RustExpr::ResultOk(..) | RustExpr::ResultErr(..) => None,
            RustExpr::Owned(OwnedRustExpr { expr, .. }) => match &**expr {
                RustExpr::Borrow(y) | RustExpr::BorrowMut(y) => y.try_get_primtype(),
                other => other.try_get_primtype(),
            },
            RustExpr::Borrow(_) | RustExpr::BorrowMut(_) => None,
            RustExpr::Try(inner) => match inner.as_ref() {
                RustExpr::ResultOk(.., x) => x.try_get_primtype(),
                _ => None,
            },
            RustExpr::Operation(op) => match op {
                RustOp::InfixOp(op, lhs, rhs) => {
                    let lhs_type = lhs.try_get_primtype()?;
                    let rhs_type = rhs.try_get_primtype()?;
                    op.out_type(lhs_type, rhs_type)
                }
                RustOp::PrefixOp(op, expr) => {
                    let expr_type = expr.try_get_primtype()?;
                    op.out_type(expr_type)
                }
                RustOp::AsCast(expr, typ) => {
                    let out_typ = typ.try_as_prim()?;
                    if expr
                        .try_get_primtype()
                        .as_ref()
                        .is_some_and(PrimType::is_numeric)
                        && out_typ.is_numeric()
                    {
                        Some(out_typ)
                    } else {
                        None
                    }
                }
            },
            RustExpr::BlockScope(_stmts, ret) => {
                // REVIEW - consider whether it is worthwhile to bother scanning `_stmts` for local definitions that `ret` might then refer to...
                ret.try_get_primtype()
            }
            RustExpr::Control(..)
            | RustExpr::Closure(..)
            | RustExpr::Slice(..)
            | RustExpr::OwnedOption(..)
            | RustExpr::RangeExclusive(..) => None,
        }
    }

    /// Basic heuristic to determine whether a `RustExpr` is free of any side-effects, and therefore can be fully elided
    /// if its direct evaluation would be immediately discarded (as with [`RustStmt::Expr`],  or [`RustStmt::Let`] with the `_` identifier).
    pub fn is_pure(&self) -> bool {
        match self {
            RustExpr::Void => true,
            RustExpr::ConstNum(_, _) => true,
            RustExpr::Entity(..) => true,
            RustExpr::Macro(RustMacro::Matches(expr, ..)) => expr.is_pure(),
            RustExpr::Macro(RustMacro::Vec(vec_expr)) => match vec_expr {
                VecExpr::Nil => true,
                VecExpr::Single(x) => x.is_pure(),
                VecExpr::Repeat(x, n) => x.is_pure() && n.is_pure(),
                VecExpr::List(xs) => xs.iter().all(Self::is_pure),
            },
            RustExpr::Macro(RustMacro::Log(..)) => false,
            RustExpr::PrimitiveLit(..) => true,
            RustExpr::ArrayLit(arr) => arr.iter().all(Self::is_pure),
            // REVIEW - over types we have no control over, clone itself can be impure, but it should never be so for the code we ourselves are generating
            RustExpr::OwnedOption(expr, ..) | RustExpr::Owned(OwnedRustExpr { expr, .. }) => {
                expr.is_pure()
            }
            RustExpr::MethodCall(x, MethodSpecifier::LEN, _, args) => {
                if args.is_empty() {
                    x.is_pure()
                } else {
                    unreachable!("unexpected method call on `len` with args: {:?}", args);
                }
            }
            // NOTE - there is no guaranteed-accurate static heuristic to distinguish pure fn's from those with possible side-effects
            RustExpr::FunctionCall(..) | RustExpr::MethodCall(..) => false,
            RustExpr::Invoke(_fn_ent, _args) => {
                // FIXME - we currently only use invoke for functions in the numeric sub-model, but those are sometimes impure
                false
            }
            RustExpr::FieldAccess(expr, ..) => expr.is_pure(),
            RustExpr::Tuple(tuple) => tuple.iter().all(Self::is_pure),
            RustExpr::Struct(_, assigns) => match assigns {
                StructExpr::Record(assigns) => assigns
                    .iter()
                    .all(|(_, val)| val.as_ref().is_none_or(Self::is_pure)),
                StructExpr::Tuple(values) => values.iter().all(|val| val.is_pure()),
                StructExpr::Empty => true,
            },
            RustExpr::Borrow(expr) | RustExpr::BorrowMut(expr) => expr.is_pure(),
            // NOTE - while we can construct pure Try-expressions manually, the intent of `?` is to have potential side-effects and so we judge them de-facto impure
            RustExpr::Try(..) => false,
            RustExpr::Operation(op) => match op {
                RustOp::InfixOp(.., lhs, rhs) => lhs.is_pure() && rhs.is_pure() && op.is_sound(),
                RustOp::PrefixOp(.., inner) => inner.is_pure() && op.is_sound(),
                // NOTE - illegal casts like `x as u8` where x >= 256 are language-level errors that are neither pure nor impure
                RustOp::AsCast(expr, ..) => expr.is_pure() && op.is_sound(),
            },
            RustExpr::ResultOk(.., inner) | RustExpr::ResultErr(inner) => inner.is_pure(),
            // NOTE - we can have block-scopes with non-empty statements that are pure, but that is a bit too much work for our purposes right now.
            RustExpr::BlockScope(stmts, tail) => stmts.is_empty() && tail.is_pure(),
            // NOTE - there may be some pure control expressions but those will be relatively rare as natural occurrences
            RustExpr::Control(..) => false,
            // NOTE - closures are presupposed to never appear in a context where elision is a possibility to consider so this result doesn't actually need to be refined further
            RustExpr::Closure(..) => false,
            // NOTE - slice/index exprs can always be out-of-bounds so they cannot be elided without changing program behavior
            RustExpr::Slice(..) | RustExpr::Index(..) => false,
            // NOTE - ranges can only ever be language-level errors if the endpoint types are not the same
            RustExpr::RangeExclusive(start, end) => {
                start.is_pure()
                    && end.is_pure()
                    && match (start.try_get_primtype(), end.try_get_primtype()) {
                        (Some(pt0), Some(pt1)) => pt0 == pt1,
                        // NOTE - there are legal cases for ranges involving unknown types (i.e. those with untyped variables) but we cannot rule one way or another on those
                        _ => false,
                    }
            }
        }
    }

    /// Determines whether a given [`RustExpr`] is "complex" in the sense of
    /// preferentially requiring a temporary assignment rather than being directly
    /// used as an `if` or `match` expression scrutinee.
    ///
    /// This corresponds primarily to [`RustExpr::BlockScope`] and any ancestor-nodes
    /// thereof.
    pub(crate) fn is_complex(&self) -> bool {
        match self {
            // base cases
            RustExpr::Void => {
                // NOTE - we don't expect to encounter void expressions except recursively over expansions
                false
            }
            RustExpr::Entity(..) => false,
            RustExpr::PrimitiveLit(..) => false,
            RustExpr::ConstNum(..) => false,
            RustExpr::BlockScope(stmts, _) => !stmts.is_empty(),
            RustExpr::Control(..) => true,
            RustExpr::Struct(_, StructExpr::Empty) => false,

            // Special case - `matches!` macro is an idiomatic conditional expression
            RustExpr::Macro(RustMacro::Matches(..)) => false,
            // Special case - `vec!` will typically be constructed only over simple sub-expressions
            RustExpr::Macro(RustMacro::Vec(..)) => false,

            // Special case - `log::*` macros will never be value-producing in practice
            RustExpr::Macro(RustMacro::Log(..)) => true,

            // REVIEW - is there a better heuristic?
            RustExpr::Closure(..) => true,

            // '.any(..)' cases
            RustExpr::Struct(_, StructExpr::Tuple(exprs))
            | RustExpr::ArrayLit(exprs)
            | RustExpr::Tuple(exprs) => exprs.iter().any(RustExpr::is_complex),

            // special cases
            RustExpr::Struct(.., StructExpr::Record(flds)) => flds
                .iter()
                .any(|(_, val)| val.as_ref().is_some_and(RustExpr::is_complex)),

            // single descent cases
            RustExpr::Owned(OwnedRustExpr { expr, .. })
            | RustExpr::OwnedOption(expr, ..)
            | RustExpr::Try(expr)
            | RustExpr::ResultOk(.., expr)
            | RustExpr::ResultErr(expr)
            | RustExpr::FieldAccess(expr, _)
            | RustExpr::Operation(RustOp::PrefixOp(.., expr) | RustOp::AsCast(expr, ..))
            | RustExpr::BorrowMut(expr)
            | RustExpr::Borrow(expr) => expr.is_complex(),

            // 1 + N cases
            RustExpr::MethodCall(head, _meth, _generics, args) => {
                head.is_complex() || args.iter().any(RustExpr::is_complex)
            }
            RustExpr::FunctionCall(fun, args) => {
                fun.is_complex() || args.iter().any(RustExpr::is_complex)
            }
            RustExpr::Invoke(_fn_ent, args) => {
                // NOTE - we aren't testing on _fn_ent because it is always going to be a function-identifier and not any complex expression
                args.iter().any(RustExpr::is_complex)
            }

            // 1 + 1 cases
            RustExpr::Index(lhs, rhs)
            | RustExpr::RangeExclusive(lhs, rhs)
            | RustExpr::Operation(RustOp::InfixOp(.., lhs, rhs)) => {
                lhs.is_complex() || rhs.is_complex()
            }

            // 1 + 1 + 1 cases
            RustExpr::Slice(head, start, stop) => {
                head.is_complex() || start.is_complex() || stop.is_complex()
            }
        }
    }

    pub(crate) fn wrap_ok<Name: IntoLabel>(self, qualifier: Option<Name>) -> RustExpr {
        match self {
            RustExpr::Try(x) => *x,
            RustExpr::Void => RustExpr::UNIT.wrap_ok(qualifier),
            other => RustExpr::ResultOk(qualifier.map(Name::into), Box::new(other)),
        }
    }

    #[expect(dead_code)]
    pub fn normalize(&self) -> Cow<'_, Self> {
        match self {
            RustExpr::Void => Cow::Owned(RustExpr::UNIT),
            other => Cow::Borrowed(other),
        }
    }

    pub fn into_normal(self) -> Self {
        match self {
            RustExpr::Void => RustExpr::UNIT,
            other => other,
        }
    }

    pub fn err(self) -> RustExpr {
        RustExpr::ResultErr(Box::new(self))
    }

    pub(crate) fn wrap_some(self) -> RustExpr {
        match self.into_normal() {
            RustExpr::BlockScope(stmts, tail) => {
                RustExpr::BlockScope(stmts, Box::new(tail.wrap_some()))
            }
            // REVIEW - should we have a standalone primitive for Some?
            this => RustExpr::local("Some").call_with([this]),
        }
    }

    /// Wraps `self` in `Box::new(..)` - used at a construction site whose target position is a
    /// `CompType::RecBox`-wrapped type (a self/mutually-recursive reference closing a cycle - see
    /// `CodeGen::lift_uvar`'s own `RecBox`-insertion on the type side, which this mirrors on the
    /// value-construction side).
    pub(crate) fn wrap_box(self) -> RustExpr {
        match self.into_normal() {
            RustExpr::BlockScope(stmts, tail) => {
                RustExpr::BlockScope(stmts, Box::new(tail.wrap_box()))
            }
            this => RustExpr::scoped(["Box"], "new").call_with([this]),
        }
    }

    /// Maps `Box::new` over an `Option`-typed `self` (as `self.map(Box::new)`) - the `Option`
    /// counterpart of [`wrap_box`](Self::wrap_box), used at a construction site whose target
    /// position is `Option<RecBox<..>>`.
    pub(crate) fn map_box(self) -> RustExpr {
        self.call_method_with("map", [RustExpr::scoped(["Box"], "new")])
    }

    pub(crate) fn option_none() -> Self {
        RustExpr::local("None")
    }

    /// Returns `true` if the expression has a guaranteed-constant
    /// value.
    pub(crate) fn is_pure_numeric_const(&self) -> bool {
        match self {
            RustExpr::PrimitiveLit(RustPrimLit::Numeric(..)) => true,
            // REVIEW - there are edge cases but they are largely 'obfuscations'
            _ => false,
        }
    }

    pub(crate) fn get_const(&self) -> Option<usize> {
        match self {
            RustExpr::PrimitiveLit(RustPrimLit::Numeric(rnl)) => usize::try_from(rnl.clone()).ok(),
            _ => None,
        }
    }

    pub(crate) fn add(self, other: Self) -> RustExpr {
        if self.is_pure_numeric_const() && matches!(self.get_const(), Some(0)) {
            other
        } else if other.is_pure_numeric_const() && matches!(other.get_const(), Some(0)) {
            self
        } else {
            RustExpr::infix(self, InfixOperator::Add, other)
        }
    }

    pub(crate) fn prepend_stmt(self, value: RustStmt) -> Self {
        match self {
            RustExpr::BlockScope(mut stmts, tail) => {
                let mut stmts0 = Vec::with_capacity(stmts.len() + 1);
                stmts0.push(value);
                stmts0.append(&mut stmts);
                RustExpr::BlockScope(stmts0, tail)
            }
            other => RustExpr::BlockScope(vec![value], Box::new(other)),
        }
    }

    /// Applies a type-sensitive ownership model to an expression, given its exact type.
    ///
    /// For known-`Copy` types, this amounts to a no-op.
    /// For references to known-`Copy` types, this amounts to a simple deref.
    /// For owned or referenced `Clone`-but-not-`Copy` types, this amounts to a clone operation.
    pub(crate) fn owned(self, expr_type: RustType) -> RustExpr {
        let owned = if expr_type.can_be_copy() {
            OwnedRustExpr {
                expr: Box::new(self),
                kind: OwnedKind::Copied,
            }
        } else {
            OwnedRustExpr {
                expr: Box::new(self),
                kind: OwnedKind::Unresolved(Lens::Ground(expr_type)),
            }
        };
        RustExpr::Owned(owned)
    }

    /// Takes a AST-expression with virtual type `Option<&U>` and a type
    /// representing `Option<U>`, and returns an expression of type `Option<U>`,
    /// avoiding explicit cloning when unnecessary.
    pub(crate) fn owned_opt_ref(self, opt_type: RustType) -> RustExpr {
        fn borrow_param(rt: RustType) -> RustType {
            match rt {
                RustType::Atom(AtomType::Comp(CompType::Option(inner))) => CompType::Option(
                    Box::new(CompType::Borrow(None, Mut::Immutable, inner).into()),
                )
                .into(),
                other => other,
            }
        }

        let kind = if opt_type.can_be_copy() {
            OwnedKind::Deref
        } else {
            OwnedKind::Unresolved(Lens::Ground(borrow_param(opt_type)).param())
        };

        RustExpr::OwnedOption(Box::new(self), kind)
    }
}

impl ToFragment for VecExpr {
    fn to_fragment(&self) -> Fragment {
        let contents = match self {
            VecExpr::Nil => Fragment::Empty,
            VecExpr::Single(x) => x.to_fragment_precedence(Precedence::Top),
            VecExpr::Repeat(x, n) => x.to_fragment_precedence(Precedence::Top).intervene(
                Fragment::string("; "),
                n.to_fragment_precedence(Precedence::Top),
            ),
            VecExpr::List(elts) => Fragment::seq(
                elts.iter()
                    .map(|x| x.to_fragment_precedence(Precedence::Top)),
                Some(Fragment::string(", ")),
            ),
        };
        contents.delimit(Fragment::Char('['), Fragment::Char(']'))
    }
}

impl ToFragment for FnEntity {
    fn to_fragment(&self) -> Fragment {
        match self {
            FnEntity::Specific { fname } => fname.to_fragment(),
            FnEntity::Synthetic { fname, type_params } => fname.to_fragment().cat(
                Fragment::seq(
                    type_params
                        .iter()
                        .map(|t: &NumType| Fragment::string(t.to_static_str())),
                    Some(Fragment::String(Cow::Borrowed(", "))),
                )
                .delimit(Fragment::string("::<"), Fragment::Char('>')),
            ),
        }
    }
}

impl ToFragment for RustMacro {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustMacro::Matches(head, pats) => Fragment::string("matches!")
                .cat(
                    head.to_fragment_precedence(Precedence::Top)
                        .cat(Fragment::string(", "))
                        .cat(Fragment::seq(
                            pats.iter().map(|p| p.to_fragment()),
                            Some(Fragment::string(" | ")),
                        ))
                        .delimit(Fragment::Char('('), Fragment::Char(')')),
                )
                .group(),
            RustMacro::Vec(vec_expr) => Fragment::string("vec!").cat(vec_expr.to_fragment()),
            RustMacro::Log(log_fn, log_msg) => log_fn.to_fragment().cat(
                log_msg
                    .to_fragment()
                    .delimit(Fragment::Char('('), Fragment::Char(')')),
            ),
        }
    }
}

impl ToFragmentExt for RustExpr {
    fn to_fragment_precedence(&self, prec: Precedence) -> Fragment {
        match self {
            RustExpr::Void => Fragment::Empty,
            RustExpr::Entity(e) => e.to_fragment(),
            RustExpr::ConstNum(val, hint) => {
                let num_frag = Fragment::string(val.as_raw_value().to_string());
                let hint_frag =
                    Fragment::opt(*hint, |ty: NumType| Fragment::string(ty.to_static_str()));
                num_frag.cat(hint_frag)
            }
            RustExpr::PrimitiveLit(pl) => pl.to_fragment(),
            RustExpr::ArrayLit(elts) => Fragment::seq(
                elts.iter()
                    .map(|x| RustExpr::to_fragment_precedence(x, Precedence::Top)),
                Some(Fragment::string(", ")),
            )
            .delimit(Fragment::Char('['), Fragment::Char(']')),
            RustExpr::MethodCall(x, name, generics, args) => cond_paren(
                x.to_fragment_precedence(Precedence::Projection)
                    .intervene(Fragment::Char('.'), name.to_fragment())
                    .cat(if generics.is_empty() {
                        Fragment::Empty
                    } else {
                        Fragment::string("::").cat(generics.to_fragment())
                    })
                    .cat(ToFragmentExt::paren_list_prec(args, Precedence::Top)),
                prec,
                Precedence::Projection,
            ),
            RustExpr::ResultErr(inner) => cond_paren(
                Fragment::group(
                    Fragment::string("Err").cat(
                        inner
                            .to_fragment_precedence(Precedence::TOP)
                            .delimit(Fragment::Char('('), Fragment::Char(')')),
                    ),
                ),
                prec,
                Precedence::INVOKE,
            ),
            RustExpr::ResultOk(opt_qual, inner) => cond_paren(
                Fragment::group(
                    Fragment::opt(opt_qual.as_ref(), |qual| {
                        Fragment::String(qual.clone()).cat(Fragment::string("::"))
                    })
                    .cat(Fragment::string("Ok")),
                )
                .cat(
                    inner
                        .to_fragment_precedence(Precedence::Top)
                        .delimit(Fragment::Char('('), Fragment::Char(')')),
                ),
                prec,
                Precedence::INVOKE,
            ),
            RustExpr::Owned(OwnedRustExpr {
                expr,
                kind: OwnedKind::Cloned,
            }) => cond_paren(
                expr.to_fragment_precedence(Precedence::Projection)
                    .intervene(Fragment::Char('.'), Fragment::string("clone()")),
                prec,
                Precedence::Projection,
            ),
            RustExpr::OwnedOption(expr, OwnedKind::Cloned) => cond_paren(
                expr.to_fragment_precedence(Precedence::Projection)
                    .intervene(Fragment::Char('.'), Fragment::string("cloned()")),
                prec,
                Precedence::Projection,
            ),
            RustExpr::Owned(OwnedRustExpr {
                kind: OwnedKind::Deref,
                expr,
            }) => Fragment::Char('*').cat(expr.to_fragment_precedence(Precedence::PTR_PREFIX)),
            RustExpr::OwnedOption(expr, OwnedKind::Deref) => expr
                .to_fragment_precedence(Precedence::Projection)
                .intervene(Fragment::Char('.'), Fragment::string("copied()")),
            RustExpr::OwnedOption(expr, OwnedKind::Copied)
            | RustExpr::Owned(OwnedRustExpr {
                kind: OwnedKind::Copied,
                expr,
            }) => expr.to_fragment_precedence(prec),
            RustExpr::OwnedOption(expr, OwnedKind::Unresolved(lens))
            | RustExpr::Owned(OwnedRustExpr {
                kind: OwnedKind::Unresolved(lens),
                expr,
            }) => unreachable!("unresolved ownership: ({expr:?}: {lens:?})"),
            RustExpr::FieldAccess(x, name) => x
                .to_fragment_precedence(Precedence::Projection)
                .intervene(Fragment::Char('.'), name.to_fragment()),
            RustExpr::FunctionCall(f, args) => cond_paren(
                f.to_fragment_precedence(Precedence::INVOKE)
                    .cat(ToFragmentExt::paren_list_prec(args, Precedence::Top)),
                prec,
                Precedence::INVOKE,
            ),
            // TODO - merge into FunctionCall
            RustExpr::Invoke(f_ent, args) => cond_paren(
                f_ent
                    .to_fragment()
                    .cat(ToFragmentExt::paren_list_prec(args, Precedence::Top)),
                prec,
                Precedence::INVOKE,
            ),
            RustExpr::Macro(m) => m.to_fragment(),
            RustExpr::Tuple(elts) => match elts.as_slice() {
                [elt] => elt
                    .to_fragment_precedence(Precedence::Top)
                    .delimit(Fragment::Char('('), Fragment::string(",)")),
                _ => Self::paren_list_prec(elts, Precedence::Top),
            },
            RustExpr::Struct(con, contents) => RustEntity::from(con.clone())
                .to_fragment()
                .cat(contents.to_fragment()),
            RustExpr::Borrow(expr) => {
                Fragment::Char('&').cat(expr.to_fragment_precedence(Precedence::PTR_PREFIX))
            }
            RustExpr::BorrowMut(expr) => {
                Fragment::string("&mut ").cat(expr.to_fragment_precedence(Precedence::PTR_PREFIX))
            }
            RustExpr::Try(expr) => expr
                .to_fragment_precedence(Precedence::Projection)
                .cat(Fragment::Char('?')),
            RustExpr::Operation(op) => op.to_fragment_precedence(prec),
            // REVIEW - special rule for reducing blocks to inline expressions when there are no statements; should this be a simplification rule or a printing rule?
            RustExpr::BlockScope(stmts, val) if stmts.is_empty() => {
                val.to_fragment_precedence(prec)
            }
            RustExpr::BlockScope(stmts, val) => {
                RustStmt::block(stmts.iter().chain(std::iter::once(&RustStmt::Return(
                    ReturnKind::Implicit,
                    val.as_ref().clone(),
                ))))
            }
            RustExpr::Control(ctrl) => ctrl.to_fragment(),
            RustExpr::Closure(cl) => cl.to_fragment_precedence(prec),
            RustExpr::Index(expr, ix) => expr.to_fragment_precedence(Precedence::Projection).cat(
                ix.to_fragment_precedence(Precedence::Top)
                    .delimit(Fragment::Char('['), Fragment::Char(']')),
            ),
            RustExpr::Slice(expr, start, stop) => expr
                .to_fragment_precedence(Precedence::Projection)
                .cat(Fragment::seq(
                    [
                        Fragment::Char('['),
                        start.to_fragment(),
                        Fragment::string(".."),
                        stop.to_fragment(),
                        Fragment::Char(']'),
                    ],
                    None,
                )),
            RustExpr::RangeExclusive(start, stop) => cond_paren(
                start.to_fragment_precedence(Precedence::Top).intervene(
                    Fragment::string(".."),
                    stop.to_fragment_precedence(Precedence::Top),
                ),
                prec,
                Precedence::Top,
            ),
        }
    }
}

impl ToFragment for RustExpr {
    fn to_fragment(&self) -> Fragment {
        self.to_fragment_precedence(Precedence::Atomic)
    }
}

/// Given a block of `RustStmt` that do not have any explicit `return` keywords anywhere within,
/// extract the value of the statement-block as a `RustExpr` (or Unit, if this is the implicit evaluation),
/// and return it.
///
/// Returns `None` if the query is ill-founded, i.e. the block can short-circuit (without `try`).
pub(crate) fn stmts_to_block(
    stmts: Cow<'_, [RustStmt]>,
) -> Option<(Cow<'_, [RustStmt]>, Cow<'_, RustExpr>)> {
    match stmts {
        Cow::Owned(stmts) => {
            let (init, last) = vec_stmts_to_block(stmts)?;
            Some((Cow::Owned(init), Cow::Owned(last)))
        }
        Cow::Borrowed(stmts) => {
            let (init, last) = slice_stmts_to_block(stmts)?;
            Some((Cow::Borrowed(init), last))
        }
    }
}

pub(crate) fn slice_stmts_to_block(stmts: &[RustStmt]) -> Option<(&[RustStmt], Cow<'_, RustExpr>)> {
    if let Some((last, init)) = stmts.split_last() {
        match last {
            RustStmt::Return(ReturnKind::Implicit, expr) | RustStmt::Expr(expr) => {
                Some((init, Cow::Borrowed(expr)))
            }
            RustStmt::Return(ReturnKind::Keyword, ..) => None,
            RustStmt::LetPattern(..) | RustStmt::Let(..) | RustStmt::Reassign(..) => {
                Some((stmts, Cow::Owned(RustExpr::Void)))
            } // REVIEW - is unguarded inheritance of a Control block always correct?
              // RustStmt::Control(ctrl) => {
              //     Some((init, Cow::Owned(RustExpr::Control(Box::new(ctrl.clone())))))
              // }
        }
    } else {
        Some((stmts, Cow::Owned(RustExpr::Void)))
    }
}

/// Given a block of `RustStmt` that do not have any explicit `return` keywords anywhere within,
/// extract the value of the statement-block as a `RustExpr` (or Void/Unit, if this is the implicit evaluation),
/// and return it.
///
/// Returns `None` if the query is ill-founded, i.e. the block can short-circuit (without `try`).
pub(crate) fn vec_stmts_to_block(stmts: Vec<RustStmt>) -> Option<(Vec<RustStmt>, RustExpr)> {
    let mut init = stmts;
    let last = match init.pop() {
        // if stmts is empty, return Void
        None => RustExpr::Void,
        Some(stmt) => match stmt {
            RustStmt::Return(ReturnKind::Keyword, ..) => return None,
            RustStmt::Return(_, expr) | RustStmt::Expr(expr) => expr,
            RustStmt::LetPattern(..) | RustStmt::Let(..) | RustStmt::Reassign(..) => RustExpr::Void,
            // REVIEW - is unguarded inheritance of a Control block always correct?
            // RustStmt::Control(ctrl) => RustExpr::Control(Box::new(ctrl.clone())),
        },
    };
    Some((init, last))
}

#[derive(Clone, Debug)]
pub(crate) enum ClosureBody {
    Expression(Box<RustExpr>),
    Statements(Vec<RustStmt>),
}

impl ToFragmentExt for ClosureBody {
    fn to_fragment_precedence(&self, prec: Precedence) -> Fragment {
        match self {
            ClosureBody::Expression(expr) => expr.to_fragment_precedence(prec),
            ClosureBody::Statements(..) => self.to_fragment(),
        }
    }
}

impl ToFragment for ClosureBody {
    fn to_fragment(&self) -> Fragment {
        match self {
            ClosureBody::Expression(expr) => expr.to_fragment_precedence(Precedence::TOP),
            ClosureBody::Statements(stmts) => <RustStmt as ToFragment>::block(stmts),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum RustClosureHead {
    Thunk,
    SimpleVar(Label, Option<RustType>),
    VarList(Vec<(Label, Option<RustType>)>),
}

impl ToFragment for RustClosureHead {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustClosureHead::Thunk => Fragment::string("||"),
            RustClosureHead::SimpleVar(lbl, sig) => lbl
                .to_fragment()
                .intervene(
                    Fragment::string(": "),
                    Fragment::opt(sig.as_ref(), RustType::to_fragment),
                )
                .delimit(Fragment::Char('|'), Fragment::Char('|')),
            RustClosureHead::VarList(args) => Fragment::seq(
                args.iter().map(|(lbl, opt_sig)| {
                    lbl.to_fragment().intervene(
                        Fragment::string(": "),
                        Fragment::opt(opt_sig.as_ref(), RustType::to_fragment),
                    )
                }),
                Some(Fragment::string(", ")),
            )
            .delimit(Fragment::Char('|'), Fragment::Char('|')),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RustClosure(RustClosureHead, ClosureBody);

impl RustClosure {
    /// Constructs a `RustClosure` from its component parts.
    pub fn from_parts(head: RustClosureHead, body: ClosureBody) -> Self {
        Self(head, body)
    }
    /// Takes a standalone expression and returns a zero-argument closure (i.e. a thunk)
    /// that returns it.
    pub fn thunk_expr(expr: RustExpr) -> RustClosure {
        RustClosure(
            RustClosureHead::Thunk,
            ClosureBody::Expression(Box::new(expr)),
        )
    }

    /// Takes an iterable container (e.g. array, Vec) of [`RustStmt`]s and returns a
    /// thunk whose body contains the statements in order.
    pub fn thunk_body(stmts: impl IntoIterator<Item = RustStmt>) -> RustClosure {
        RustClosure(
            RustClosureHead::Thunk,
            ClosureBody::Statements(Vec::from_iter(stmts)),
        )
    }

    /// Constructs a new closure with 'predicate' (borrowed-argument) semantics.
    ///
    /// The identifier used for the head-variable binding is given via the argument `head`, which will be bound
    /// for expansions in `body`. If `deref_t` is provided, it fills in the `: _` part of the closure head-capture
    /// signature, which will be a reference to the type represented by `deref_t` (i.e. if `deref_t` models type `T`,
    /// the signature will be `: &T`).
    ///
    /// If `deref_t` is `None`, no explicit signature is produced for the closure head, and the type of the argument
    /// will be left to the Rust compiler to infer via type-inference of the generated code.
    ///
    /// # Notes
    ///
    /// Also applies to extract-key semantics (`impl Fn(&T) -> K where K: Copy`)
    pub fn new_predicate(
        head: impl IntoLabel,
        deref_t: Option<RustType>,
        body: RustExpr,
    ) -> RustClosure {
        let sig = deref_t.map(RustType::borrow_immutable_elided);
        let capture = RustClosureHead::SimpleVar(head.into(), sig);
        let expansion = ClosureBody::Expression(Box::new(body));
        RustClosure(capture, expansion)
    }

    /// Constructs a new closure with 'transform' (value) semantics
    pub fn new_transform(
        head: impl IntoLabel,
        value_t: Option<RustType>,
        body: RustExpr,
    ) -> RustClosure {
        RustClosure(
            RustClosureHead::SimpleVar(head.into(), value_t),
            ClosureBody::Expression(Box::new(body)),
        )
    }
}

impl ToFragment for RustClosure {
    fn to_fragment(&self) -> Fragment {
        self.to_fragment_precedence(Precedence::ARROW)
    }
}

impl ToFragmentExt for RustClosure {
    fn to_fragment_precedence(&self, prec: Precedence) -> Fragment {
        match self {
            RustClosure(head, body) => cond_paren(
                head.to_fragment().intervene(
                    Fragment::Char(' '),
                    body.to_fragment_precedence(Precedence::ARROW),
                ),
                prec,
                Precedence::ARROW,
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InfixOperator {
    Eq,
    Neq,
    Lt,
    Lte,
    Gt,
    Gte,
    Div,
    Rem,
    Add,
    Sub,
    Mul,
    Shl,
    Shr,
    BitOr,
    BitAnd,
    BoolOr,
    BoolAnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrefixOperator {
    BoolNot,
}
impl PrefixOperator {
    fn precedence(&self) -> Precedence {
        match self {
            PrefixOperator::BoolNot => Precedence::LOGICAL_NEGATE,
        }
    }

    pub(crate) fn out_type(&self, inner_type: PrimType) -> Option<PrimType> {
        match self {
            PrefixOperator::BoolNot => match inner_type {
                PrimType::Bool => Some(PrimType::Bool),
                _ => None,
            },
        }
    }
}

impl InfixOperator {
    pub(crate) fn precedence(&self) -> Precedence {
        match self {
            InfixOperator::Eq | InfixOperator::Neq => Precedence::EQUALITY,
            InfixOperator::Lt | InfixOperator::Lte | InfixOperator::Gt | InfixOperator::Gte => {
                Precedence::COMPARE
            }
            InfixOperator::Div | InfixOperator::Rem => Precedence::DIV_REM,
            InfixOperator::Add | InfixOperator::Sub => Precedence::ADD_SUB,
            InfixOperator::Mul => Precedence::MUL,
            InfixOperator::Shl | InfixOperator::Shr => Precedence::BIT_SHIFT,
            InfixOperator::BitOr => Precedence::BITOR,
            InfixOperator::BitAnd => Precedence::BITAND,
            InfixOperator::BoolAnd => Precedence::LOGICAL_AND,
            InfixOperator::BoolOr => Precedence::LOGICAL_OR,
        }
    }

    pub(crate) fn out_type(&self, lhs_type: PrimType, rhs_type: PrimType) -> Option<PrimType> {
        match self {
            InfixOperator::Eq | InfixOperator::Neq => {
                if lhs_type == rhs_type {
                    Some(PrimType::Bool)
                } else {
                    None
                }
            }
            InfixOperator::BoolAnd | InfixOperator::BoolOr => match (lhs_type, rhs_type) {
                (PrimType::Bool, PrimType::Bool) => Some(PrimType::Bool),
                _ => None,
            },
            InfixOperator::Lt | InfixOperator::Lte | InfixOperator::Gt | InfixOperator::Gte => {
                if lhs_type == rhs_type && lhs_type.is_numeric() {
                    Some(PrimType::Bool)
                } else {
                    None
                }
            }
            InfixOperator::BitOr
            | InfixOperator::BitAnd
            | InfixOperator::Div
            | InfixOperator::Rem
            | InfixOperator::Add
            | InfixOperator::Sub
            | InfixOperator::Mul => {
                if lhs_type == rhs_type && lhs_type.is_numeric() {
                    Some(lhs_type)
                } else {
                    None
                }
            }
            // NOTE - the types of a SHR or SHL do not have to be the same, but both must be numeric at the very least
            InfixOperator::Shl | InfixOperator::Shr => {
                if lhs_type.is_numeric() && rhs_type.is_numeric() {
                    Some(lhs_type)
                } else {
                    None
                }
            }
        }
    }
}

impl InfixOperator {
    pub(crate) fn token(&self) -> &'static str {
        match self {
            InfixOperator::Eq => " == ",
            InfixOperator::Neq => " != ",
            InfixOperator::Lt => " < ",
            InfixOperator::Lte => " <= ",
            InfixOperator::Gt => " > ",
            InfixOperator::Gte => " >= ",
            InfixOperator::Div => " / ",
            InfixOperator::Rem => " % ",
            InfixOperator::Add => " + ",
            InfixOperator::Sub => " - ",
            InfixOperator::Mul => " * ",
            InfixOperator::Shl => " << ",
            InfixOperator::Shr => " >> ",
            InfixOperator::BitOr => " | ",
            InfixOperator::BitAnd => " & ",
            InfixOperator::BoolOr => " || ",
            InfixOperator::BoolAnd => " && ",
        }
    }
}

impl PrefixOperator {
    pub(crate) fn token(&self) -> &'static str {
        match self {
            PrefixOperator::BoolNot => "!",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum RustOp {
    InfixOp(InfixOperator, Box<RustExpr>, Box<RustExpr>),
    PrefixOp(PrefixOperator, Box<RustExpr>),
    AsCast(Box<RustExpr>, RustType),
}

impl RustOp {
    pub(crate) fn precedence(&self) -> Precedence {
        match self {
            Self::InfixOp(op, _, _) => op.precedence(),
            Self::PrefixOp(op, _) => op.precedence(),
            Self::AsCast(_, _) => Precedence::CAST_INFIX,
        }
    }

    /// Basic heuristic to determine whether a given operation is 'sound' at the type-level, i.e.
    /// that the operation in question is defined on the type of the operands and that the operands conform
    /// to the expectations of the operation, and are homogenous if that is required.
    ///
    /// If the operation could possibly be unsound, this method may conservatively return false even if it happens to be sound
    /// for the given operation, in practice.
    pub fn is_sound(&self) -> bool {
        match self {
            RustOp::InfixOp(op, lhs, rhs) => {
                match (op, lhs.try_get_primtype(), rhs.try_get_primtype()) {
                    (InfixOperator::Eq | InfixOperator::Neq, Some(lhs_type), Some(rhs_type)) => {
                        lhs_type == rhs_type
                    }
                    // NOTE - we need to filter out BoolAnd and BoolOr from the next catchall branch, so we can't merely match on the literal PrimType::Bool in the case-pattern
                    (
                        InfixOperator::BoolAnd | InfixOperator::BoolOr,
                        Some(lhs_type),
                        Some(rhs_type),
                    ) => {
                        matches!((lhs_type, rhs_type), (PrimType::Bool, PrimType::Bool))
                    }
                    (_, Some(lhs_type), Some(rhs_type)) => {
                        lhs_type == rhs_type && lhs_type.is_numeric()
                    }
                    (_, None, _) | (_, _, None) => false,
                }
            }
            RustOp::PrefixOp(op, inner) => match (op, inner.try_get_primtype()) {
                (PrefixOperator::BoolNot, Some(PrimType::Bool)) => true,
                (PrefixOperator::BoolNot, _) => false,
            },
            RustOp::AsCast(expr, typ) => match (expr.try_get_primtype(), typ.try_as_prim()) {
                (Some(pt0), Some(pt1)) => !matches!(
                    PrimType::compare_width(pt0, pt1),
                    None | Some(Ordering::Greater)
                ),
                _ => false,
            },
        }
    }
}

impl RustOp {
    pub fn op_eq(lhs: RustExpr, rhs: RustExpr) -> Self {
        Self::InfixOp(InfixOperator::Eq, Box::new(lhs), Box::new(rhs))
    }

    pub fn op_neq(lhs: RustExpr, rhs: RustExpr) -> Self {
        Self::InfixOp(InfixOperator::Neq, Box::new(lhs), Box::new(rhs))
    }
}

impl ToFragmentExt for RustOp {
    fn to_fragment_precedence(&self, prec: Precedence) -> Fragment {
        let inherent = self.precedence();
        match self {
            RustOp::InfixOp(op, lhs, rhs) => cond_paren(
                lhs.to_fragment_precedence(inherent)
                    .cat(Fragment::string(op.token()))
                    .cat(rhs.to_fragment_precedence(inherent)),
                prec,
                inherent,
            ),
            RustOp::PrefixOp(op, inner) => cond_paren(
                Fragment::string(op.token()).cat(inner.to_fragment_precedence(inherent)),
                prec,
                inherent,
            ),
            RustOp::AsCast(expr, typ) => cond_paren(
                expr.to_fragment()
                    .intervene(Fragment::string(" as "), typ.to_fragment()),
                prec,
                inherent,
            ),
        }
    }
}

impl ToFragment for RustOp {
    fn to_fragment(&self) -> Fragment {
        self.to_fragment_precedence(Precedence::ATOM)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Eq, Ord, Hash, Default)]
pub(crate) enum ReturnKind {
    #[default]
    Implicit,
    Keyword,
}
impl ReturnKind {
    pub(crate) const fn is_keyword(&self) -> bool {
        matches!(self, Self::Keyword)
    }
}

impl From<bool> for ReturnKind {
    fn from(value: bool) -> Self {
        if value { Self::Keyword } else { Self::Implicit }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum RustStmt {
    Let(Mut, Label, Option<RustType>, RustExpr),
    // REVIEW - we might be able to modify `Let` itself to accept a Pattern (obviating LetPattern), but this solution is less invasive and has clearer semantics
    /// `let <pattern> = <expr>;`, or `let <pattern> = <expr> else { <stmt> };` when the third field is `Some(stmt)`
    LetPattern(RustPattern, RustExpr, Option<Box<RustStmt>>),
    Reassign(Label, RustExpr),
    Expr(RustExpr),
    Return(ReturnKind, RustExpr),
    // Control(RustControl),
}

impl RustStmt {
    // pub const BREAK: Self = Self::Control(RustControl::Break);

    pub fn assign(name: impl Into<Label>, rhs: RustExpr) -> Self {
        Self::Let(Mut::Immutable, name.into(), None, rhs)
    }

    pub fn assign_mut(name: impl Into<Label>, rhs: RustExpr) -> Self {
        Self::Let(Mut::Mutable, name.into(), None, rhs)
    }

    pub fn destructure(pat: RustPattern, rhs: RustExpr) -> Self {
        Self::LetPattern(pat, rhs, None)
    }

    /// Classifies the provided Expr using [`RustExpr::is_pure`], and returns a [`RustStmt`]
    /// that performs a vacuous let-assignment if it is effect-ful. Otherwise,
    /// returns None.
    pub fn assign_and_forget(rhs: RustExpr) -> Option<Self> {
        if rhs.is_pure() {
            None
        } else {
            Some(Self::Let(Mut::Immutable, Label::from("_"), None, rhs))
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum RustCatchAll {
    PanicUnreachable { message: Label },
    ReturnErrorValue { value: Box<RustExpr> },
}

impl RustCatchAll {
    pub fn to_match_case(&self) -> RustMatchCase {
        match self {
            RustCatchAll::PanicUnreachable { message } => (
                MatchCaseLHS::Pattern(RustPattern::CatchAll(Some(Label::Borrowed("_other")))),
                [RustStmt::Expr(RustExpr::macro_fn("unreachable").call_with(
                    [RustExpr::str_lit(format!(
                        "{message}match refuted with unexpected value {{_other:?}}"
                    ))],
                ))]
                .to_vec(),
            ),
            RustCatchAll::ReturnErrorValue { value } => (
                MatchCaseLHS::Pattern(RustPattern::CatchAll(None)),
                [RustStmt::Return(ReturnKind::Keyword, (**value).clone())].to_vec(),
            ),
        }
    }
}

pub(crate) type RustMatchCase<BlockType = Vec<RustStmt>> = (MatchCaseLHS, BlockType);

impl<T> From<Vec<RustMatchCase<T>>> for RustMatchBody<T> {
    fn from(value: Vec<RustMatchCase<T>>) -> Self {
        RustMatchBody::Refutable(
            value,
            RustCatchAll::ReturnErrorValue {
                value: Box::new(RustExpr::scoped(["ParseError"], "ExcludedBranch")),
            },
        )
    }
}

#[derive(Clone, Debug)]
pub(crate) enum RustMatchBody<BlockType = Vec<RustStmt>> {
    Irrefutable(Vec<RustMatchCase<BlockType>>),
    Refutable(Vec<RustMatchCase<BlockType>>, RustCatchAll),
}

impl RustMatchBody {
    #[expect(dead_code)]
    pub fn tuple_capture<const N: usize>(
        labels: [&'static str; N],
        semantics: [CaptureSemantics; N],
    ) -> Self {
        let case_valid = {
            let lhs = {
                let pat = RustPattern::tuple_capture(labels, semantics);
                MatchCaseLHS::Pattern(pat)
            };
            let rhs = {
                let stmt = {
                    let expr = RustExpr::Tuple(labels.into_iter().map(RustExpr::local).collect());
                    RustStmt::Expr(expr)
                };
                vec![stmt]
            };
            (lhs, rhs)
        };
        Self::Irrefutable(vec![case_valid])
    }
}

impl ToFragment for RustMatchBody {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustMatchBody::Irrefutable(cases) => {
                <RustMatchCase>::block_sep(cases, Fragment::string(",\n"))
            }
            RustMatchBody::Refutable(cases, catchall) => <RustMatchCase>::block_sep(
                cases
                    .iter()
                    .chain(std::iter::once(&catchall.to_match_case())),
                Fragment::string(",\n"),
            ),
        }
    }
}

impl<T> RustMatchBody<T> {
    fn translate<U: From<T>>(self) -> RustMatchBody<U> {
        fn from_branches<T, U: From<T>>(branches: Vec<RustMatchCase<T>>) -> Vec<RustMatchCase<U>> {
            branches
                .into_iter()
                .map(|(pat, rhs)| (pat, rhs.into()))
                .collect()
        }
        match self {
            RustMatchBody::Irrefutable(block) => RustMatchBody::Irrefutable(from_branches(block)),
            RustMatchBody::Refutable(block, catchall) => {
                RustMatchBody::Refutable(from_branches(block), catchall)
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum RustControl<BlockType = Vec<RustStmt>> {
    Loop(BlockType),
    While(Box<RustExpr>, BlockType),
    ForIter(Label, Box<RustExpr>, BlockType), // element variable name, iterator expression (verbatim), loop contents
    ForRange0(Label, Box<RustExpr>, BlockType), // index variable name, upper bound (exclusive), loop contents (0..N)
    If(Box<RustExpr>, BlockType, Option<BlockType>),
    Match(Box<RustExpr>, RustMatchBody<BlockType>),
    Break, // no support for break values or loop labels, yet
}

impl<T> RustControl<T> {
    pub(crate) fn translate<U: From<T>>(self) -> RustControl<U> {
        match self {
            RustControl::Loop(block) => RustControl::Loop(U::from(block)),
            RustControl::While(cond, block) => RustControl::While(cond, U::from(block)),
            RustControl::ForIter(iter_var, iter, block) => {
                RustControl::ForIter(iter_var, iter, U::from(block))
            }
            RustControl::ForRange0(iter_var, range_max, block) => {
                RustControl::ForRange0(iter_var, range_max, U::from(block))
            }
            RustControl::If(cond, then, opt_else) => {
                RustControl::If(cond, U::from(then), opt_else.map(U::from))
            }
            RustControl::Match(scrutinee, body) => RustControl::Match(scrutinee, body.translate()),
            RustControl::Break => RustControl::Break,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum CaptureSemantics {
    #[default]
    Owned,
    Ref,
}

impl CaptureSemantics {
    pub fn is_ref(self) -> bool {
        matches!(self, Self::Ref)
    }
}

impl RustPattern {
    /// Manually replaces a direct capture of a variable with a `ref` binding under the same name, or preserves
    /// the original value if some other pattern.
    pub(crate) fn ref_hack(self) -> Self {
        match self {
            RustPattern::CatchAll(Some(label)) => RustPattern::BindRef(label),
            _ => self,
        }
    }

    /// Captures an `N`-tuple with the provided per-position labels, along with a boolean flag
    /// to signal to bind by `ref` (if true) or by direct identifier capture (if false).
    pub(crate) fn tuple_capture<Name: IntoLabel, const N: usize>(
        bindings: [Name; N],
        semantics: [CaptureSemantics; N],
    ) -> Self {
        let mut binds = Vec::with_capacity(N);
        for (name, sem) in Iterator::zip(bindings.into_iter(), semantics.into_iter()) {
            let pat = if sem.is_ref() {
                RustPattern::BindRef(name.into())
            } else {
                RustPattern::CatchAll(Some(name.into()))
            };
            binds.push(pat)
        }
        RustPattern::TupleLiteral(binds)
    }
}

#[derive(Clone, Debug)]
pub(crate) enum MatchCaseLHS {
    Pattern(RustPattern),
    WithGuard(RustPattern, RustExpr),
}

impl MatchCaseLHS {
    pub(crate) fn is_simple(&self) -> bool {
        matches!(self, MatchCaseLHS::Pattern(..))
    }
}

impl ToFragment for MatchCaseLHS {
    fn to_fragment(&self) -> Fragment {
        match self {
            MatchCaseLHS::Pattern(pat) => pat.to_fragment(),
            MatchCaseLHS::WithGuard(pat, guard) => pat
                .to_fragment()
                .intervene(Fragment::string(" if "), guard.to_fragment()),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum RustPattern {
    PrimLiteral(RustPrimLit),
    PrimRange(RustPrimLit, Option<RustPrimLit>),
    TupleLiteral(Vec<RustPattern>),
    ArrayLiteral(Vec<RustPattern>),
    Option(Option<Box<RustPattern>>),
    Fill,                                   // `..`
    CatchAll(Option<Label>),                // Wildcard when None, otherwise a variable-binding
    BindRef(Label),                         // "x" => `ref x`
    Variant(Constructor, Box<RustPattern>), // FIXME - need to attach enum scope
}

#[derive(Debug, Clone)]
pub(crate) enum Constructor {
    // Simple struct constructor (mostly used for in-scope-by-default variants like `Ok` and `None`)
    Simple(Label),
    // Compound: Variant with intervening `::` between labels
    Compound(Label, Label),
}

impl From<Constructor> for RustEntity {
    fn from(value: Constructor) -> Self {
        match value {
            Constructor::Simple(lab) => RustEntity::Local(lab),
            Constructor::Compound(path, lab) => RustEntity::Scoped(vec![path], lab),
        }
    }
}

impl From<Constructor> for Label {
    fn from(value: Constructor) -> Self {
        match value {
            Constructor::Simple(lab) => lab,
            Constructor::Compound(path, var) => format!("{path}::{var}").into(),
        }
    }
}

impl ToFragment for RustPattern {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustPattern::PrimLiteral(pl) => pl.to_fragment(),
            RustPattern::PrimRange(pl0, Some(pl1)) => pl0
                .to_fragment()
                .intervene(Fragment::string("..="), pl1.to_fragment()),
            RustPattern::PrimRange(pl0, None) => pl0.to_fragment().cat(Fragment::string("..")),
            RustPattern::TupleLiteral(tup) => RustPattern::paren_list(tup),
            RustPattern::ArrayLiteral(tup) => RustPattern::brace_list(tup),
            RustPattern::Variant(constr, inner) => {
                RustExpr::Entity(RustEntity::from(constr.clone()))
                    .to_fragment()
                    .cat(
                        inner
                            .to_fragment()
                            .delimit(Fragment::Char('('), Fragment::Char(')')),
                    )
            }
            RustPattern::Fill => Fragment::String("..".into()),
            RustPattern::CatchAll(None) => Fragment::Char('_'),
            RustPattern::CatchAll(Some(lab)) => lab.to_fragment(),
            RustPattern::BindRef(lab) => Fragment::string("ref ").cat(lab.to_fragment()),
            RustPattern::Option(None) => Fragment::string("None"),
            RustPattern::Option(Some(pat)) => Fragment::string("Some").cat(
                pat.to_fragment()
                    .delimit(Fragment::Char('('), Fragment::Char(')')),
            ),
        }
    }
}

impl ToFragment for RustControl {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustControl::Loop(body) => Fragment::string("loop")
                .intervene(Fragment::Char(' '), RustStmt::block(body.iter())),
            RustControl::While(cond, body) => Fragment::string("while")
                .intervene(
                    Fragment::Char(' '),
                    cond.to_fragment_precedence(Precedence::TOP),
                )
                .intervene(Fragment::Char(' '), RustStmt::block(body.iter())),
            RustControl::If(cond, b_then, b_else) => Fragment::string("if")
                .intervene(
                    Fragment::Char(' '),
                    cond.to_fragment_precedence(Precedence::TOP),
                )
                .intervene(Fragment::Char(' '), RustStmt::block(b_then.iter()))
                .intervene(
                    Fragment::string(" else "),
                    Fragment::opt(b_else.as_ref(), |branch| RustStmt::block(branch.iter())),
                ),
            RustControl::Match(expr, body) => Fragment::string("match")
                .intervene(
                    Fragment::Char(' '),
                    expr.to_fragment_precedence(Precedence::TOP),
                )
                .intervene(Fragment::Char(' '), body.to_fragment()),
            RustControl::ForRange0(ctr_name, ubound, body) => Fragment::string("for")
                .intervene(Fragment::Char(' '), Fragment::String(ctr_name.clone()))
                .intervene(
                    Fragment::string(" in "),
                    Fragment::cat(
                        Fragment::string("0.."),
                        ubound.to_fragment_precedence(Precedence::TOP),
                    ),
                )
                .intervene(Fragment::Char(' '), RustStmt::block(body.iter())),
            RustControl::ForIter(elt_name, iterable, body) => Fragment::string("for")
                .intervene(Fragment::Char(' '), Fragment::String(elt_name.clone()))
                .intervene(
                    Fragment::string(" in "),
                    iterable.to_fragment_precedence(Precedence::TOP),
                )
                .intervene(Fragment::Char(' '), RustStmt::block(body.iter())),
            RustControl::Break => Fragment::string("break"),
        }
    }
}

impl ToFragment for (MatchCaseLHS, Vec<RustStmt>) {
    fn to_fragment(&self) -> Fragment {
        self.0
            .to_fragment()
            .intervene(Fragment::string(" => "), RustStmt::block(self.1.iter()))
    }
}

impl ToFragment for RustStmt {
    fn to_fragment(&self) -> Fragment {
        match self {
            RustStmt::Let(_mut, binding, sig, value) => (match _mut {
                Mut::Mutable => Fragment::string("let mut "),
                Mut::Immutable => Fragment::string("let "),
            })
            .cat(binding.to_fragment())
            .intervene(
                Fragment::string(": "),
                Fragment::opt(sig.as_ref(), RustType::to_fragment),
            )
            .cat(Fragment::string(" = "))
            .cat(value.to_fragment_precedence(Precedence::TOP))
            .cat(Fragment::Char(';')),
            RustStmt::LetPattern(pat, value, None) => Fragment::string("let ")
                .cat(pat.to_fragment())
                .cat(Fragment::string(" = "))
                .cat(value.to_fragment_precedence(Precedence::TOP))
                .cat(Fragment::Char(';')),
            RustStmt::LetPattern(pat, value, Some(else_stmt)) => {
                // NOTE - the scrutinee of a `let`-`else` may neither end in `}` nor be a lazy
                // boolean operation, so such expressions are parenthesized
                let value_frag = match value {
                    RustExpr::Control(..) | RustExpr::BlockScope(..) => value
                        .to_fragment_precedence(Precedence::TOP)
                        .delimit(Fragment::Char('('), Fragment::Char(')')),
                    _ => value.to_fragment_precedence(Precedence::EQUALITY),
                };
                Fragment::string("let ")
                    .cat(pat.to_fragment())
                    .cat(Fragment::string(" = "))
                    .cat(value_frag)
                    .cat(Fragment::string(" else { "))
                    .cat(else_stmt.to_fragment())
                    .cat(Fragment::string(" };"))
            }
            RustStmt::Reassign(binding, value) => binding
                .to_fragment()
                .cat(Fragment::string(" = "))
                .cat(value.to_fragment_precedence(Precedence::TOP))
                .cat(Fragment::Char(';')),
            RustStmt::Expr(expr) => expr
                .to_fragment_precedence(Precedence::TOP)
                .cat(Fragment::Char(';')),
            RustStmt::Return(kind, expr) => {
                let (before, after) = if kind.is_keyword() {
                    (Fragment::String("return ".into()), Fragment::Char(';'))
                } else {
                    (Fragment::Empty, Fragment::Empty)
                };
                expr.to_fragment_precedence(Precedence::TOP)
                    .delimit(before, after)
            } // RustStmt::Control(ctrl) => ctrl.to_fragment(),
        }
    }
}

pub trait ToFragment {
    fn to_fragment(&self) -> Fragment;

    fn delim_list<'a>(
        items: impl IntoIterator<Item = &'a Self>,
        before: Fragment,
        after: Fragment,
    ) -> Fragment
    where
        Self: 'a,
    {
        Fragment::seq(
            items.into_iter().map(Self::to_fragment),
            Some(Fragment::string(", ")),
        )
        .delimit(before, after)
    }

    fn paren_list<'a>(items: impl IntoIterator<Item = &'a Self>) -> Fragment
    where
        Self: 'a,
    {
        Self::delim_list(items, Fragment::Char('('), Fragment::Char(')'))
    }

    fn brace_list<'a>(items: impl IntoIterator<Item = &'a Self>) -> Fragment
    where
        Self: 'a,
    {
        Self::delim_list(items, Fragment::Char('['), Fragment::Char(']'))
    }

    fn block<'a>(items: impl IntoIterator<Item = &'a Self>) -> Fragment
    where
        Self: 'a,
    {
        Self::block_sep(items, Fragment::Empty)
    }

    fn block_sep<'a>(items: impl IntoIterator<Item = &'a Self>, sep: Fragment) -> Fragment
    where
        Self: 'a,
    {
        let lines = items.into_iter().map(Self::to_fragment);
        Fragment::seq(lines, Some(Fragment::cat(sep, Fragment::Char('\n'))))
            .delimit(Fragment::string("{\n"), Fragment::string("\n}"))
    }
}

pub(crate) trait ToFragmentExt: ToFragment {
    fn to_fragment_precedence(&self, prec: Precedence) -> Fragment;

    fn delim_list_prec<'a>(
        items: impl IntoIterator<Item = &'a Self>,
        prec: Precedence,
        before: Fragment,
        after: Fragment,
    ) -> Fragment
    where
        Self: 'a,
    {
        Fragment::seq(
            items.into_iter().map(|x| x.to_fragment_precedence(prec)),
            Some(Fragment::string(", ")),
        )
        .delimit(before, after)
    }

    fn paren_list_prec<'a>(items: impl IntoIterator<Item = &'a Self>, prec: Precedence) -> Fragment
    where
        Self: 'a,
    {
        Self::delim_list_prec(items, prec, Fragment::Char('('), Fragment::Char(')'))
    }
}

impl<T> ToFragment for Box<T>
where
    T: ToFragment,
{
    fn to_fragment(&self) -> Fragment {
        self.as_ref().to_fragment()
    }
}

impl<T> ToFragmentExt for Box<T>
where
    T: ToFragmentExt,
{
    fn to_fragment_precedence(&self, prec: Precedence) -> Fragment {
        self.as_ref().to_fragment_precedence(prec)
    }
}

#[cfg(test)]
mod test {
    use super::*;

    /// A string literal is printed raw with enough `#`s that its text cannot end it early (such
    /// as a `FailWith` message containing `"#`), and with one `#` otherwise.
    #[test]
    fn str_lit_hashes_outnumber_quote_hash_runs() {
        let print = |s: &str| RustExpr::str_lit(s.to_owned()).to_fragment().to_string();
        assert_eq!(print("plain {x}"), r##"r#"plain {x}"#"##);
        assert_eq!(
            print("# not after a quote"),
            r##"r#"# not after a quote"#"##
        );
        assert_eq!(
            print(r##"expected "#" marker"##),
            r###"r##"expected "#" marker"##"###
        );
        assert_eq!(
            print(r###"a "## b "# c ""###),
            r####"r###"a "## b "# c ""###"####
        );
    }

    /// Built-in lifetimes must not shadow a named lifetime occurring later in the same type,
    /// as only the latter needs to be declared by an enclosing type or function.
    #[test]
    fn lt_param_skips_builtin_lifetimes() {
        let view = RustType::ViewObject(lt("input"));
        let expect_input = |ty: RustType| {
            assert_eq!(
                ty.lt_param().map(|id| id.name().as_ref()),
                Some("input"),
                "{ty:?}"
            )
        };

        // `&'static View<'input>`
        expect_input(RustType::borrow_of(
            Some(RustLt::Static),
            Mut::Immutable,
            view.clone(),
        ));
        // `&'_ View<'input>`
        expect_input(RustType::borrow_of(
            Some(RustLt::Wild),
            Mut::Immutable,
            view.clone(),
        ));
        // `(View<'static>, View<'input>)`
        expect_input(RustType::AnonTuple(vec![
            RustType::ViewObject(RustLt::Static),
            view.clone(),
        ]));

        // `&'static View<'_>` has no declarable lifetime
        let none = RustType::borrow_of(
            Some(RustLt::Static),
            Mut::Immutable,
            RustType::ViewObject(RustLt::Wild),
        );
        assert!(none.lt_param().is_none());
    }

    fn expect_fragment(value: &impl ToFragment, expected: &str) {
        assert_eq!(&format!("{}", value.to_fragment()), expected)
    }

    fn expect_fragment_top(value: &impl ToFragmentExt, expected: &str) {
        assert_eq!(
            &format!("{}", value.to_fragment_precedence(Precedence::TOP)),
            expected
        )
    }

    fn pair_pattern() -> RustPattern {
        RustPattern::TupleLiteral(vec![
            RustPattern::CatchAll(Some(Label::from("a"))),
            RustPattern::CatchAll(Some(Label::from("b"))),
        ])
    }

    fn unreachable_stmt() -> Option<Box<RustStmt>> {
        Some(Box::new(RustStmt::Expr(
            RustExpr::macro_fn("unreachable").call_with([]),
        )))
    }

    #[test]
    fn let_pattern_without_else() {
        let stmt = RustStmt::LetPattern(pair_pattern(), RustExpr::local("v"), None);
        expect_fragment(&stmt, "let (a, b) = v;");
    }

    #[test]
    fn let_pattern_with_else() {
        let stmt = RustStmt::LetPattern(pair_pattern(), RustExpr::local("v"), unreachable_stmt());
        expect_fragment(&stmt, "let (a, b) = v else { unreachable!(); };");
    }

    #[test]
    fn let_pattern_with_else_parenthesizes_block_value() {
        let value = RustExpr::BlockScope(
            vec![RustStmt::assign("t", RustExpr::local("v"))],
            Box::new(RustExpr::local("t")),
        );
        let stmt = RustStmt::LetPattern(pair_pattern(), value, unreachable_stmt());
        let rendered = format!("{}", stmt.to_fragment());
        assert!(
            rendered.starts_with("let (a, b) = ({")
                && rendered.ends_with("}) else { unreachable!(); };"),
            "block-valued let-else scrutinee not parenthesized: {rendered}"
        );
    }

    #[test]
    fn sample_type() {
        let rt = RustType::vec_of(RustType::anon_tuple([
            RustType::imported("Label"),
            RustType::imported("TypeRef"),
        ]));
        expect_fragment(&rt, "Vec<(Label, TypeRef)>");
    }

    #[test]
    fn sample_expr() {
        let re = RustExpr::local("this").call_method_with(
            "append",
            [RustExpr::BorrowMut(Box::new(RustExpr::local("other")))],
        );
        expect_fragment_top(&re, "this.append(&mut other)")
    }
}

pub mod short_circuit {
    use super::{
        OwnedRustExpr, ReturnKind, RustCatchAll, RustControl, RustExpr, RustMacro, RustMatchBody,
        RustMatchCase, RustOp, RustStmt, StructExpr, VecExpr,
    };

    /// Short-circuit rank for individual AST items.
    ///
    /// This is used to determine whether sub-sections of a function or closure body
    /// would unintentionally violate operational boundaries (e.g. a return keyword in an inner block)
    /// and therefore need to be wrapped in a closure to prevent short-circuiting from happening across
    /// a scope boundary.
    #[derive(Clone, Copy, PartialEq, PartialOrd, Eq, Ord, Debug, Hash)]
    pub enum ShortCircuitRank {
        /// Rank 0, i.e. straight-line: Regardless of the context in which the item appears, the evaluation does not cause control-flow to short-circuit.
        ///
        /// If every sub-item of a block-scope is StraightLine, it will never require closure indirection.
        StraightLine = 0,
        /// Rank 1, i.e. contains one or more Try operations (but no `return` keywords)
        ///
        /// Any expression, statement, or block that contains a mix of Rank-0 and (at least one) Rank-1 sub-nodes will be Rank-1.
        ///
        /// Boundary-breaking may be exhibited by Rank-1 items, except for Rank-1 expressions that are terminal (i.e. the implicit return-value)
        /// within their bounding function-context (whether a standalone function or inline closure).
        Try = 1,
        /// Rank 2, i.e. Explicit `return` keyword
        ///
        /// Any expression that contains a `return _` statement is Rank-2, and such
        /// nodes can cause boundary-breaking short-circuits regardless of wider context.
        Return = 2,
    }

    impl std::ops::BitOr for ShortCircuitRank {
        type Output = Self;

        fn bitor(self, rhs: Self) -> Self::Output {
            match self {
                ShortCircuitRank::StraightLine => rhs,
                ShortCircuitRank::Try => match rhs {
                    ShortCircuitRank::Return => ShortCircuitRank::Return,
                    _ => self,
                },
                ShortCircuitRank::Return => ShortCircuitRank::Return,
            }
        }
    }

    impl std::ops::BitOrAssign for ShortCircuitRank {
        fn bitor_assign(&mut self, rhs: Self) {
            if matches!(
                (&self, rhs),
                (ShortCircuitRank::StraightLine, _) | (_, ShortCircuitRank::Return)
            ) {
                *self = rhs;
            }
        }
    }

    pub trait ShortCircuit {
        /// Returns `true` if `self` might have a (non-panic) short-circuit, as `return` or a Try (`?`) expression.
        fn is_short_circuiting(&self) -> bool;
    }

    pub trait ShortCircuitExt: ShortCircuit {
        /// Returns the short-circuit rank of the given Rust-AST node.
        fn short_circuit_rank(&self) -> ShortCircuitRank;

        /// Returns `true` if there is a 'true' short-circuit before the final value returned by the evaluation of `self`
        /// as in `BlockScope` with a short-circuiting statement.
        ///
        /// Used to determine whether a closure can be beta-reduced.
        fn has_short_circuit(&self, is_last: bool) -> bool {
            match self.short_circuit_rank() {
                ShortCircuitRank::StraightLine => false,
                ShortCircuitRank::Try => !is_last,
                ShortCircuitRank::Return => true,
            }
        }
    }

    pub trait ValueCheckpoint {
        /// Returns `true` if, as a value-producing AST node, `self` would need to be wrapped in `Ok(..)` in order to
        /// properly account for internal short-circuiting (via `?` somewhere in its subtree).
        fn needs_ok(&self) -> bool;
    }

    impl ValueCheckpoint for RustExpr {
        fn needs_ok(&self) -> bool {
            match self {
                RustExpr::ResultOk(..) => false,
                RustExpr::BlockScope(.., ret) => ret.needs_ok(),
                RustExpr::Control(ctrl) => ctrl.needs_ok(),
                // REVIEW - is this correct?
                RustExpr::Void => false,
                _ => true,
            }
        }
    }

    impl ValueCheckpoint for RustControl {
        fn needs_ok(&self) -> bool {
            match self {
                RustControl::Match(.., body) => match body {
                    RustMatchBody::Refutable(.., RustCatchAll::ReturnErrorValue { .. }) => true,
                    RustMatchBody::Refutable(cases, ..) | RustMatchBody::Irrefutable(cases) => {
                        cases
                            .iter()
                            .map(|(_, body)| body)
                            .any(<Vec<RustStmt>>::needs_ok)
                    }
                },
                // REVIEW - check these  always-true conditions
                RustControl::Loop(..) => true,
                RustControl::While(..) => true,
                RustControl::ForRange0(..) => true,
                RustControl::ForIter(..) => true,
                RustControl::If(.., None) => true,
                RustControl::Break => {
                    unreachable!("bad descent: ValueCheckpoint::needs_ok hit RustControl::Break")
                }
                RustControl::If(.., t, Some(f)) => t.needs_ok() || f.needs_ok(),
            }
        }
    }

    impl ValueCheckpoint for Vec<RustStmt> {
        fn needs_ok(&self) -> bool {
            match self.last() {
                None => true,
                Some(stmt) => match stmt {
                    RustStmt::Let(..) | RustStmt::LetPattern(..) | RustStmt::Reassign(..) => true,
                    RustStmt::Expr(expr) | RustStmt::Return(_, expr) => expr.needs_ok(),
                    // RustStmt::Control(ctrl) => ctrl.needs_ok(),
                },
            }
        }
    }

    impl ShortCircuit for RustStmt {
        fn is_short_circuiting(&self) -> bool {
            match self {
                RustStmt::Expr(expr)
                | RustStmt::Reassign(.., expr)
                | RustStmt::Let(.., expr)
                | RustStmt::LetPattern(_, expr, _)
                | RustStmt::Return(ReturnKind::Implicit, expr) => expr.is_short_circuiting(),
                RustStmt::Return(ReturnKind::Keyword, ..) => true,
                // RustStmt::Control(ctrl) => ctrl.is_short_circuiting(),
            }
        }
    }

    impl ShortCircuitExt for RustStmt {
        fn short_circuit_rank(&self) -> ShortCircuitRank {
            match self {
                RustStmt::Expr(expr)
                | RustStmt::Reassign(.., expr)
                | RustStmt::Let(.., expr)
                | RustStmt::LetPattern(_, expr, _)
                | RustStmt::Return(ReturnKind::Implicit, expr) => expr.short_circuit_rank(),
                RustStmt::Return(ReturnKind::Keyword, ..) => ShortCircuitRank::Try,
                // RustStmt::Control(ctrl) => ctrl.short_circuit_rank(),
            }
        }
    }

    impl<T> ShortCircuit for Vec<T>
    where
        T: ShortCircuit,
    {
        fn is_short_circuiting(&self) -> bool {
            self.iter().any(T::is_short_circuiting)
        }
    }

    impl<BlockType: ShortCircuit> ShortCircuit for RustControl<BlockType> {
        fn is_short_circuiting(&self) -> bool {
            match self {
                RustControl::Loop(stmts) => stmts.is_short_circuiting(),
                RustControl::ForIter(_, expr, stmts)
                | RustControl::While(expr, stmts)
                | RustControl::ForRange0(_, expr, stmts) => {
                    expr.is_short_circuiting() || stmts.is_short_circuiting()
                }
                RustControl::If(cond, then, opt_else) => {
                    cond.is_short_circuiting()
                        || then.is_short_circuiting()
                        || opt_else
                            .as_ref()
                            .is_some_and(<BlockType as ShortCircuit>::is_short_circuiting)
                }
                RustControl::Match(scrutinee, body) => {
                    scrutinee.is_short_circuiting() || body.is_short_circuiting()
                }
                RustControl::Break => false,
            }
        }
    }

    impl<BlockType> ShortCircuitExt for RustControl<BlockType>
    where
        BlockType: ShortCircuitExt,
    {
        fn short_circuit_rank(&self) -> ShortCircuitRank {
            match self {
                RustControl::Loop(stmts) => stmts.short_circuit_rank(),
                RustControl::ForIter(_, expr, stmts)
                | RustControl::While(expr, stmts)
                | RustControl::ForRange0(_, expr, stmts) => {
                    expr.short_circuit_rank() | stmts.short_circuit_rank()
                }
                RustControl::If(cond, then, opt_else) => {
                    cond.short_circuit_rank()
                        | then.short_circuit_rank()
                        | opt_else.as_ref().map_or(
                            ShortCircuitRank::StraightLine,
                            BlockType::short_circuit_rank,
                        )
                }
                RustControl::Match(scrutinee, body) => {
                    scrutinee.short_circuit_rank() | body.short_circuit_rank()
                }
                RustControl::Break => ShortCircuitRank::StraightLine,
            }
        }
    }

    impl<BlockType: ShortCircuit> ShortCircuit for RustMatchCase<BlockType> {
        fn is_short_circuiting(&self) -> bool {
            self.1.is_short_circuiting()
        }
    }

    impl<BlockType: ShortCircuitExt> ShortCircuitExt for RustMatchCase<BlockType> {
        fn short_circuit_rank(&self) -> ShortCircuitRank {
            self.1.short_circuit_rank()
        }
    }

    impl<BlockType: ShortCircuit> ShortCircuit for RustMatchBody<BlockType> {
        fn is_short_circuiting(&self) -> bool {
            match self {
                RustMatchBody::Irrefutable(branches) => branches.is_short_circuiting(),
                RustMatchBody::Refutable(branches, rust_catch_all) => match rust_catch_all {
                    RustCatchAll::ReturnErrorValue { .. } => true,
                    RustCatchAll::PanicUnreachable { .. } => branches.is_short_circuiting(),
                },
            }
        }
    }

    impl<BlockType: ShortCircuitExt> ShortCircuitExt for RustMatchBody<BlockType> {
        fn short_circuit_rank(&self) -> ShortCircuitRank {
            match self {
                RustMatchBody::Irrefutable(branches) => branches.short_circuit_rank(),
                RustMatchBody::Refutable(branches, rust_catch_all) => match rust_catch_all {
                    RustCatchAll::ReturnErrorValue { .. } => ShortCircuitRank::Try,
                    RustCatchAll::PanicUnreachable { .. } => branches.short_circuit_rank(),
                },
            }
        }
    }

    impl<BlockType: ShortCircuitExt> ShortCircuitExt for Vec<RustMatchCase<BlockType>> {
        fn short_circuit_rank(&self) -> ShortCircuitRank {
            self.iter()
                .map(<RustMatchCase<BlockType>>::short_circuit_rank)
                .max()
                .unwrap_or(ShortCircuitRank::StraightLine)
        }
    }

    impl ShortCircuit for RustExpr {
        fn is_short_circuiting(&self) -> bool {
            match self {
                RustExpr::Void => false,
                RustExpr::ArrayLit(exprs) => exprs.is_short_circuiting(),
                RustExpr::Entity(..) => false,
                RustExpr::PrimitiveLit(..) => false,
                RustExpr::ConstNum(..) => false,
                RustExpr::MethodCall(recv, _, _, args) => {
                    recv.is_short_circuiting() || args.is_short_circuiting()
                }
                RustExpr::FieldAccess(expr, ..) => expr.is_short_circuiting(),
                RustExpr::FunctionCall(.., args) | RustExpr::Invoke(.., args) => {
                    args.is_short_circuiting()
                }
                RustExpr::Tuple(elts) => elts.is_short_circuiting(),
                RustExpr::Struct(.., struct_expr) => struct_expr.is_short_circuiting(),
                RustExpr::Owned(OwnedRustExpr { expr: inner, .. })
                | RustExpr::OwnedOption(inner, ..)
                | RustExpr::Borrow(inner)
                | RustExpr::ResultOk(.., inner)
                | RustExpr::ResultErr(inner)
                | RustExpr::BorrowMut(inner) => inner.is_short_circuiting(),
                RustExpr::Try(inner) => match inner.as_ref() {
                    RustExpr::ResultOk(.., expr) => expr.is_short_circuiting(),
                    _ => true,
                },
                RustExpr::Operation(op) => op.is_short_circuiting(),
                RustExpr::BlockScope(stmts, expr) => {
                    stmts.is_short_circuiting() || expr.is_short_circuiting()
                }
                RustExpr::Macro(RustMacro::Matches(expr, ..)) => expr.is_short_circuiting(),
                RustExpr::Macro(RustMacro::Vec(vec_expr)) => vec_expr.is_short_circuiting(),
                RustExpr::Macro(RustMacro::Log(..)) => false,
                RustExpr::Control(ctrl) => ctrl.is_short_circuiting(),
                RustExpr::Closure(..) => false,
                RustExpr::Index(head, index) => {
                    head.is_short_circuiting() || index.is_short_circuiting()
                }
                RustExpr::Slice(seq, start, stop) => {
                    seq.is_short_circuiting()
                        || start.is_short_circuiting()
                        || stop.is_short_circuiting()
                }
                RustExpr::RangeExclusive(start, stop) => {
                    start.is_short_circuiting() || stop.is_short_circuiting()
                }
            }
        }
    }

    macro_rules! short_circuit_ext_vec {
        ( $( $t:ty ),+ $(,)? ) => {
            $(
                impl ShortCircuitExt for Vec<$t> {
                    fn short_circuit_rank(&self) -> ShortCircuitRank {
                        let mut acc = ShortCircuitRank::StraightLine;
                        for expr in self.iter() {
                            if acc == ShortCircuitRank::Return { break; }
                            acc |= expr.short_circuit_rank();
                        }
                        acc
                    }
                }
            )+
        };
    }

    impl ShortCircuitExt for Vec<RustStmt> {
        fn short_circuit_rank(&self) -> ShortCircuitRank {
            let mut acc = ShortCircuitRank::StraightLine;
            for expr in self.iter() {
                if matches!(acc, ShortCircuitRank::Try | ShortCircuitRank::Return) {
                    return ShortCircuitRank::Return;
                }
                acc |= expr.short_circuit_rank();
            }
            acc
        }
    }

    short_circuit_ext_vec!(RustExpr, (crate::Label, Option<RustExpr>));

    impl ShortCircuitExt for RustExpr {
        fn short_circuit_rank(&self) -> ShortCircuitRank {
            match self {
                RustExpr::Void => ShortCircuitRank::StraightLine,
                RustExpr::ArrayLit(exprs) => exprs.short_circuit_rank(),
                RustExpr::Entity(..) | RustExpr::PrimitiveLit(..) => ShortCircuitRank::StraightLine,
                RustExpr::ConstNum(..) => ShortCircuitRank::StraightLine,
                RustExpr::Closure(..) => ShortCircuitRank::StraightLine,
                RustExpr::MethodCall(recv, _, _, args) => {
                    recv.short_circuit_rank() | args.short_circuit_rank()
                }
                RustExpr::FieldAccess(expr, ..) => expr.short_circuit_rank(),
                RustExpr::FunctionCall(.., args) | RustExpr::Invoke(.., args) => {
                    args.short_circuit_rank()
                }
                RustExpr::Tuple(elts) => elts.short_circuit_rank(),
                RustExpr::Struct(.., struct_expr) => struct_expr.short_circuit_rank(),
                RustExpr::Owned(OwnedRustExpr { expr: inner, .. })
                | RustExpr::OwnedOption(inner, ..)
                | RustExpr::Borrow(inner)
                | RustExpr::ResultOk(.., inner)
                | RustExpr::ResultErr(inner)
                | RustExpr::BorrowMut(inner) => inner.short_circuit_rank(),
                RustExpr::Try(inner) => match inner.as_ref() {
                    RustExpr::ResultOk(.., expr) => expr.short_circuit_rank(),
                    _ => ShortCircuitRank::Try,
                },
                RustExpr::Operation(op) => op.short_circuit_rank(),
                RustExpr::BlockScope(stmts, expr) => {
                    stmts.short_circuit_rank() | expr.short_circuit_rank()
                }
                RustExpr::Macro(RustMacro::Matches(expr, ..)) => expr.short_circuit_rank(),
                RustExpr::Macro(RustMacro::Vec(vec_expr)) => vec_expr.short_circuit_rank(),
                // REVIEW - has side effects but does not short circuit
                RustExpr::Macro(RustMacro::Log(..)) => ShortCircuitRank::StraightLine,
                RustExpr::Control(ctrl) => ctrl.short_circuit_rank(),
                RustExpr::Index(head, index) => {
                    head.short_circuit_rank() | index.short_circuit_rank()
                }
                RustExpr::Slice(seq, start, stop) => {
                    seq.short_circuit_rank()
                        | start.short_circuit_rank()
                        | stop.short_circuit_rank()
                }
                RustExpr::RangeExclusive(start, stop) => {
                    start.short_circuit_rank() | stop.short_circuit_rank()
                }
            }
        }
    }

    impl ShortCircuit for VecExpr {
        fn is_short_circuiting(&self) -> bool {
            match self {
                VecExpr::Nil => false,
                VecExpr::Single(x) => x.is_short_circuiting(),
                VecExpr::Repeat(x, n) => x.is_short_circuiting() || n.is_short_circuiting(),
                VecExpr::List(xs) => xs.is_short_circuiting(),
            }
        }
    }

    impl ShortCircuitExt for VecExpr {
        fn short_circuit_rank(&self) -> ShortCircuitRank {
            match self {
                VecExpr::Nil => ShortCircuitRank::StraightLine,
                VecExpr::Single(x) => x.short_circuit_rank(),
                VecExpr::Repeat(x, n) => x.short_circuit_rank() | n.short_circuit_rank(),
                VecExpr::List(xs) => xs.short_circuit_rank(),
            }
        }
    }

    impl ShortCircuit for RustOp {
        fn is_short_circuiting(&self) -> bool {
            match self {
                RustOp::InfixOp(_, lhs, rhs) => {
                    lhs.is_short_circuiting() || rhs.is_short_circuiting()
                }
                RustOp::PrefixOp(_, expr) => expr.is_short_circuiting(),
                RustOp::AsCast(expr, _) => expr.is_short_circuiting(),
            }
        }
    }

    impl ShortCircuitExt for RustOp {
        fn short_circuit_rank(&self) -> ShortCircuitRank {
            match self {
                RustOp::InfixOp(_, lhs, rhs) => lhs.short_circuit_rank() | rhs.short_circuit_rank(),
                RustOp::PrefixOp(_, expr) | RustOp::AsCast(expr, _) => expr.short_circuit_rank(),
            }
        }
    }

    impl ShortCircuit for (crate::Label, Option<RustExpr>) {
        fn is_short_circuiting(&self) -> bool {
            self.1.as_ref().is_some_and(RustExpr::is_short_circuiting)
        }
    }

    impl ShortCircuitExt for (crate::Label, Option<RustExpr>) {
        fn short_circuit_rank(&self) -> ShortCircuitRank {
            if let Some(expr) = self.1.as_ref() {
                expr.short_circuit_rank()
            } else {
                ShortCircuitRank::StraightLine
            }
        }
    }

    impl ShortCircuit for StructExpr {
        fn is_short_circuiting(&self) -> bool {
            match self {
                StructExpr::Empty => false,
                StructExpr::Tuple(elts) => elts.is_short_circuiting(),
                StructExpr::Record(flds) => flds.is_short_circuiting(),
            }
        }
    }

    impl ShortCircuitExt for StructExpr {
        fn short_circuit_rank(&self) -> ShortCircuitRank {
            match self {
                StructExpr::Empty => ShortCircuitRank::StraightLine,
                StructExpr::Tuple(elts) => elts.short_circuit_rank(),
                StructExpr::Record(flds) => flds.short_circuit_rank(),
            }
        }
    }
}
use num_bigint::BigInt;
pub use short_circuit::{ShortCircuit, ShortCircuitExt, ValueCheckpoint};

pub mod var_container {
    use crate::codegen::rust_ast::LogMessage;

    use super::{
        ClosureBody, FnEntity, MatchCaseLHS, OwnedRustExpr, RustCatchAll, RustClosure,
        RustClosureHead, RustControl, RustEntity, RustExpr, RustMacro, RustMatchBody,
        RustMatchCase, RustOp, RustPattern, RustStmt, StructExpr, VecExpr,
    };

    /// A trait for AST nodes that can contain novel bindings to variable identifiers
    pub trait VarBinder {
        /// Returns `true` if the current node introduces a new binding for the variable `var`, which
        /// would shadow any existing bindings of the same variable from outer scopes.
        fn binds_var<Name: AsRef<str> + ?Sized>(&self, var: &Name) -> bool;
    }

    /// A trait for AST nodes that can contain references to arbitrarily named variables.
    pub trait VarContainer {
        /// Returns `true` if `self` contains at least one unbound (i.e. implicitly external) reference to a variable
        /// with the specified identifier `var`.
        fn contains_var_ref<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized;
    }

    impl VarContainer for [RustStmt] {
        fn contains_var_ref<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            for stmt in self.iter() {
                if stmt.binds_var(var) {
                    break;
                }
                if stmt.contains_var_ref(var) {
                    return true;
                }
            }
            false
        }
    }

    impl VarBinder for [RustStmt] {
        fn binds_var<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            for stmt in self.iter() {
                if stmt.binds_var(var) {
                    return true;
                }
            }
            false
        }
    }

    impl VarContainer for RustStmt {
        fn contains_var_ref<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            match self {
                RustStmt::Let(.., value) => value.contains_var_ref(var),
                RustStmt::LetPattern(_, value, else_stmt) => {
                    value.contains_var_ref(var)
                        || else_stmt
                            .as_ref()
                            .is_some_and(|stmt| stmt.contains_var_ref(var))
                }
                RustStmt::Reassign(binding, value) => {
                    binding == var.as_ref() || value.contains_var_ref(var)
                }
                RustStmt::Expr(expr) => expr.contains_var_ref(var),
                RustStmt::Return(_, expr) => expr.contains_var_ref(var),
                // RustStmt::Control(ctrl) => ctrl.contains_var_ref(var),
            }
        }
    }

    impl VarBinder for RustStmt {
        fn binds_var<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            match self {
                RustStmt::Let(_, name, ..) => name.as_ref() == var.as_ref(),
                RustStmt::LetPattern(pat, ..) => pat.binds_var(var),
                _ => false,
            }
        }
    }

    impl VarBinder for RustPattern {
        fn binds_var<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            match self {
                // Non-binding patterns
                RustPattern::PrimLiteral(..) | RustPattern::PrimRange(..) => false,
                RustPattern::Fill => false,
                RustPattern::Option(None) => false,
                RustPattern::CatchAll(None) => false,

                // nested patterns
                RustPattern::TupleLiteral(pats) | RustPattern::ArrayLiteral(pats) => {
                    pats.iter().any(|pat| pat.binds_var(var))
                }
                RustPattern::Option(Some(pat)) | RustPattern::Variant(.., pat) => {
                    pat.binds_var(var)
                }

                // binding patterns
                RustPattern::BindRef(lab) | RustPattern::CatchAll(Some(lab)) => {
                    lab.as_ref() == var.as_ref()
                }
            }
        }
    }

    impl VarContainer for [RustExpr] {
        fn contains_var_ref<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            for expr in self.iter() {
                if expr.contains_var_ref(var) {
                    return true;
                }
            }
            false
        }
    }

    impl VarBinder for [RustExpr] {
        fn binds_var<Name>(&self, _: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            false
        }
    }

    impl VarContainer for StructExpr {
        fn contains_var_ref<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            match self {
                StructExpr::Empty => false,
                StructExpr::Tuple(elts) => elts.contains_var_ref(var),
                StructExpr::Record(flds) => {
                    for (lab, expr) in flds.iter() {
                        match expr {
                            Some(expr) => {
                                if expr.contains_var_ref(var) {
                                    return true;
                                }
                            }
                            None => {
                                if lab.as_ref() == var.as_ref() {
                                    return true;
                                }
                            }
                        }
                    }
                    false
                }
            }
        }
    }

    impl VarBinder for StructExpr {
        fn binds_var<Name>(&self, _: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            false
        }
    }

    impl VarContainer for FnEntity {
        fn contains_var_ref<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            match self {
                FnEntity::Specific { fname } | FnEntity::Synthetic { fname, .. } => {
                    fname.contains_var_ref(var)
                }
            }
        }
    }

    impl VarContainer for RustExpr {
        fn contains_var_ref<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            match self {
                RustExpr::Void => false,
                RustExpr::Entity(ent) => ent.contains_var_ref(var),
                RustExpr::FieldAccess(expr, ..) => expr.contains_var_ref(var),
                RustExpr::MethodCall(recv, .., args) => {
                    recv.contains_var_ref(var) || args.iter().any(|arg| arg.contains_var_ref(var))
                }
                RustExpr::Invoke(fn_ent, args) => {
                    fn_ent.contains_var_ref(var) || args.iter().any(|arg| arg.contains_var_ref(var))
                }
                RustExpr::FunctionCall(fun, args) => {
                    fun.contains_var_ref(var) || args.iter().any(|arg| arg.contains_var_ref(var))
                }
                RustExpr::Tuple(elts) => elts.contains_var_ref(var),
                RustExpr::Struct(.., struct_expr) => struct_expr.contains_var_ref(var),

                RustExpr::Owned(OwnedRustExpr { expr: inner, .. })
                | RustExpr::OwnedOption(inner, ..)
                | RustExpr::ResultOk(.., inner)
                | RustExpr::ResultErr(inner)
                | RustExpr::Borrow(inner)
                | RustExpr::BorrowMut(inner) => inner.contains_var_ref(var),

                RustExpr::Try(inner) => inner.contains_var_ref(var),
                RustExpr::Operation(op) => op.contains_var_ref(var),
                RustExpr::BlockScope(stmts, expr) => {
                    stmts.contains_var_ref(var)
                        || (!stmts.binds_var(var) && expr.contains_var_ref(var))
                }
                RustExpr::Macro(RustMacro::Matches(expr, ..)) => expr.contains_var_ref(var),
                RustExpr::Macro(RustMacro::Vec(vec_expr)) => vec_expr.contains_var_ref(var),
                RustExpr::Macro(RustMacro::Log(_, LogMessage { args, .. })) => {
                    args.contains_var_ref(var)
                }
                RustExpr::Control(ctrl) => ctrl.contains_var_ref(var),
                RustExpr::PrimitiveLit(..) => false,
                RustExpr::ConstNum(..) => false,
                RustExpr::ArrayLit(rust_exprs) => {
                    rust_exprs.iter().any(|elt| elt.contains_var_ref(var))
                }
                RustExpr::Closure(lambda) => lambda.contains_var_ref(var),

                RustExpr::Index(expr, ix) => expr.contains_var_ref(var) || ix.contains_var_ref(var),
                RustExpr::Slice(expr, ix0, ix1) => {
                    expr.contains_var_ref(var)
                        || ix0.contains_var_ref(var)
                        || ix1.contains_var_ref(var)
                }
                RustExpr::RangeExclusive(lo, hi) => {
                    lo.contains_var_ref(var) || hi.contains_var_ref(var)
                }
            }
        }
    }

    impl VarContainer for VecExpr {
        fn contains_var_ref<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            match self {
                VecExpr::Nil => false,
                VecExpr::Single(x) => x.contains_var_ref(var),
                VecExpr::Repeat(x, n) => x.contains_var_ref(var) || n.contains_var_ref(var),
                VecExpr::List(xs) => xs.contains_var_ref(var),
            }
        }
    }

    impl VarContainer for RustClosure {
        fn contains_var_ref<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            if self.binds_var(var) {
                return false;
            }

            match &self.1 {
                ClosureBody::Expression(rust_expr) => rust_expr.contains_var_ref(var),
                ClosureBody::Statements(rust_stmts) => rust_stmts.contains_var_ref(var),
            }
        }
    }

    impl VarBinder for RustClosure {
        fn binds_var<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            match &self.0 {
                RustClosureHead::Thunk => false,
                RustClosureHead::SimpleVar(head_var, ..) => head_var.as_ref() == var.as_ref(),
                RustClosureHead::VarList(head_vars, ..) => head_vars
                    .iter()
                    .any(|(lbl0, _)| lbl0.as_ref() == lbl0.as_ref()),
            }
        }
    }

    impl VarContainer for RustOp {
        fn contains_var_ref<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            match self {
                RustOp::InfixOp(_, lhs, rhs) => {
                    lhs.contains_var_ref(var) || rhs.contains_var_ref(var)
                }
                RustOp::PrefixOp(_, expr) => expr.contains_var_ref(var),
                RustOp::AsCast(expr, _) => expr.contains_var_ref(var),
            }
        }
    }

    impl VarContainer for RustEntity {
        fn contains_var_ref<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            match self {
                RustEntity::Local(lab) => lab.as_ref() == var.as_ref(),
                RustEntity::Scoped(..) | RustEntity::Macro(..) => false,
            }
        }
    }

    impl VarContainer for RustControl {
        fn contains_var_ref<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            match self {
                RustControl::Break => false,
                RustControl::ForIter(_, expr, body) => {
                    expr.contains_var_ref(var)
                        || (!self.binds_var(var) && body.contains_var_ref(var))
                }
                RustControl::ForRange0(_, lim, body) => {
                    lim.contains_var_ref(var)
                        || (!self.binds_var(var) && body.contains_var_ref(var))
                }
                RustControl::If(cond, then, o_else) => {
                    cond.contains_var_ref(var)
                        || then.contains_var_ref(var)
                        || o_else
                            .as_ref()
                            .is_some_and(|branch| branch.contains_var_ref(var))
                }
                RustControl::While(cond, body) => {
                    cond.contains_var_ref(var) || body.contains_var_ref(var)
                }
                RustControl::Loop(body) => body.contains_var_ref(var),
                RustControl::Match(expr, match_body) => {
                    expr.contains_var_ref(var) || match_body.contains_var_ref(var)
                }
            }
        }
    }

    impl VarBinder for RustControl<Vec<RustStmt>> {
        fn binds_var<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            match self {
                RustControl::ForIter(lab, ..) | RustControl::ForRange0(lab, ..) => {
                    lab.as_ref() == var.as_ref()
                }
                RustControl::Break
                | RustControl::If(..)
                | RustControl::While(..)
                | RustControl::Loop(..)
                | RustControl::Match(..) => false,
            }
        }
    }

    impl VarContainer for RustMatchBody {
        fn contains_var_ref<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            match self {
                RustMatchBody::Irrefutable(items) => {
                    items.iter().any(|branch| branch.contains_var_ref(var))
                }
                RustMatchBody::Refutable(items, catch_all) => {
                    items.iter().any(|branch| branch.contains_var_ref(var))
                        || (if let RustCatchAll::ReturnErrorValue { value } = catch_all {
                            value.contains_var_ref(var)
                        } else {
                            false
                        })
                }
            }
        }
    }

    impl VarContainer for RustMatchCase {
        fn contains_var_ref<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            self.0.contains_var_ref(var) || (!self.0.binds_var(var) && self.1.contains_var_ref(var))
        }
    }

    impl VarContainer for MatchCaseLHS {
        fn contains_var_ref<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            match self {
                MatchCaseLHS::Pattern(..) => false,
                MatchCaseLHS::WithGuard(pat, expr) => {
                    !pat.binds_var(var) && expr.contains_var_ref(var)
                }
            }
        }
    }

    impl VarBinder for MatchCaseLHS {
        fn binds_var<Name>(&self, var: &Name) -> bool
        where
            Name: AsRef<str> + ?Sized,
        {
            match self {
                MatchCaseLHS::Pattern(pat) | MatchCaseLHS::WithGuard(pat, ..) => pat.binds_var(var),
            }
        }
    }
}
pub(crate) use var_container::VarContainer;
