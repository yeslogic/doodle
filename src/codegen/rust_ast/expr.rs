use super::*;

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
    pub(super) fn try_get_primtype(&self) -> Option<PrimType> {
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
pub(crate) struct RustClosure(pub(super) RustClosureHead, pub(super) ClosureBody);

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
