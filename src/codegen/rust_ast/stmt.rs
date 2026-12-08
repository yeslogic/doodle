use super::*;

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
