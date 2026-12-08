use super::*;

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
    pub(super) items: Vec<RustItem>,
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
    pub(super) decl: RustDecl,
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
    pub(super) args: Vec<(Label, RustType)>,
    /// Return type (assumed to be unit if omitted)
    pub(super) ret: Option<Box<RustType>>,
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
    pub(super) name: Label,
    /// Optional list of generic lifetimes and types for the function declaration
    params: Option<DefParams>,
    /// Signature, including both input parameters and return type
    pub(super) sig: FnSig,
    /// List of statements comprising the body of the function
    pub(super) body: Vec<RustStmt>,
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
