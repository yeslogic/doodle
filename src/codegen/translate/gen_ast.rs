use crate::codegen::*;

type RustBlock = (Vec<RustStmt>, Option<RustExpr>);

#[derive(Debug, Clone)]
pub(crate) enum GenExpr {
    /// One-to-one lifted `RustExpr` without exposure for further modifications
    Embed(RustExpr),
    /// Construction of a value for an anon-tuple or a locally-defined type
    // TODO - split out RustExpr::Struct from this instead of using RustExpr as a proxy
    TyValCon(RustExpr),
    /// Analogue of `RustExpr::BlockScope`
    BlockScope(Box<GenBlock>),
    /// Value-producing Control expression (e.g. `if`, `match`)
    Control(Box<RustControl<GenBlock>>),
    /// Wrapping a `GenExpr` in an `Ok` value
    ResultOk(Option<Label>, Box<GenExpr>),
    /// Wrapping a `GenExpr` in an `Err` value
    #[expect(dead_code)]
    ResultErr(Box<GenExpr>),
    /// Wrapping a `GenExpr` in a `Some` value
    WrapSome(Box<GenExpr>),
    /// Wrapping a `GenExpr` in `Box::new(..)` - see `RustExpr::wrap_box`.
    WrapBox(Box<GenExpr>),
    /// Applies the `?` operator to a given `GenExpr`
    Try(Box<GenExpr>),
    /// Calls a value-producing thunk directly
    CallThunk(Box<GenThunk>),
}

impl GenExpr {
    fn wrap_ok<Name>(self, qual: Option<Name>) -> GenExpr
    where
        Name: IntoLabel + Clone,
    {
        match self {
            GenExpr::ResultErr(..) => self,
            GenExpr::Try(x) => *x,
            GenExpr::Control(ctrl) => match *ctrl {
                RustControl::Match(head, body) => {
                    let new_body = {
                        match body {
                            RustMatchBody::Irrefutable(cases) => {
                                let mut new_cases = Vec::with_capacity(cases.len());
                                for (lhs, GenBlock { stmts, ret }) in cases {
                                    let new_case = if let Some(expr) = ret {
                                        (
                                            lhs,
                                            GenBlock {
                                                stmts,
                                                ret: Some(expr.wrap_ok(qual.clone())),
                                            },
                                        )
                                    } else {
                                        (lhs, GenBlock { stmts, ret })
                                    };
                                    new_cases.push(new_case)
                                }
                                RustMatchBody::Irrefutable(new_cases)
                            }
                            RustMatchBody::Refutable(cases, catchall) => {
                                let mut new_cases = Vec::with_capacity(cases.len());
                                for (lhs, GenBlock { stmts, ret }) in cases {
                                    let new_case = if let Some(expr) = ret {
                                        (
                                            lhs,
                                            GenBlock {
                                                stmts,
                                                ret: Some(expr.wrap_ok(qual.clone())),
                                            },
                                        )
                                    } else {
                                        (lhs, GenBlock { stmts, ret })
                                    };
                                    new_cases.push(new_case)
                                }
                                RustMatchBody::Refutable(new_cases, catchall)
                            }
                        }
                    };
                    Self::Control(Box::new(RustControl::Match(head, new_body)))
                }
                other => Self::ResultOk(
                    qual.map(Name::into),
                    Box::new(Self::Control(Box::new(other))),
                ),
            },
            other => Self::ResultOk(qual.map(Name::into), Box::new(other)),
        }
    }

    /// Transforms a `GenExpr` that produces a value of type `T` into a `GenExpr` that returns `Option<T>` by enclosing the expression in `Some`.
    ///
    /// For the case of a block-scope expression, this function is applied only to the final value-producing expression, rather than wrapping
    /// the entire block in `Some`.
    ///
    /// Due to the limitations of local analysis, this function is not responsible for ensuring that the return-value in a function/closure body
    /// is always `Option<T>`, as in the case of a block-scope expression containing early-return statements.
    pub(super) fn wrap_some(mut self) -> GenExpr {
        match self {
            Self::ResultOk(t, inner) => Self::ResultOk(t, Box::new(inner.wrap_some())),
            Self::BlockScope(ref mut block) => {
                // NOTE - we cannot determine whether early-return branches should or should not be `Some`-wrapped, so we do not do anything but wrap the final value.
                block.wrap_some_final_value();
                self
            }
            // TODO - consider whether to distribute `Some` over the branches of a `GenExpr::Control(..)`, for the cases of `RustControl::IfThenElse` and `RustControl::Match`
            this => Self::WrapSome(Box::new(this)),
        }
    }

    /// Mirrors `wrap_some` exactly, but for `Box::new(..)` instead of `Some(..)` - used at a
    /// construction site whose target position is `CompType::RecBox`-wrapped.
    pub(super) fn wrap_box(self) -> GenExpr {
        match self {
            Self::ResultOk(t, inner) => Self::ResultOk(t, Box::new(inner.wrap_box())),
            Self::BlockScope(mut block) => {
                block.wrap_box_final_value();
                Self::BlockScope(block)
            }
            this => Self::WrapBox(Box::new(this)),
        }
    }

    /// Applies the most natural form of `Try` construction to self.
    ///
    /// If self happens to `ResultOk(.., inner)`, returns `inner`.
    ///
    /// If self is a block-scope expression, this method is recursively applied to the final expression.
    ///
    /// Otherwise, self is directly wrapped in a `Try` expression.
    fn wrap_try(self) -> GenExpr {
        match self {
            Self::ResultOk(_, inner) => *inner,
            Self::BlockScope(block) => {
                let block0 = GenBlock {
                    stmts: block.stmts,
                    ret: block.ret.map(GenExpr::wrap_try),
                };
                Self::BlockScope(Box::new(block0))
            }
            _ => Self::Try(Box::new(self)),
        }
    }

    /// Constructs the most appropriate `GenExpr` for a given nominal match-expression,
    /// namely a block-scope let-pattern destructuring for single-case infallible matches,
    /// or a natural embed of `RustControl::Match` for fallible or branching matches.
    pub(super) fn embed_match(expr: RustExpr, body: RustMatchBody<GenBlock>) -> Self {
        match body {
            RustMatchBody::Irrefutable(mut cases) if cases.len() == 1 && cases[0].0.is_simple() => {
                // unwrap is safe because we checked cases above
                let Some((MatchCaseLHS::Pattern(pat), mut block)) = cases.pop() else {
                    panic!("bad guard")
                };
                let let_bind = GenStmt::Embed(RustStmt::destructure(pat, expr));
                block.prepend_stmt(let_bind);
                GenExpr::BlockScope(Box::new(block))
            }
            _ => {
                let match_item = RustControl::Match(Box::new(expr), body);
                GenExpr::Control(Box::new(match_item))
            }
        }
    }

    /// Returns `true` if `self` is sufficiently simple to be directly used within the predicate of a control-flow expression like `if <expr> { .. }`.
    ///
    /// Returns `false` if `self` is sufficiently complex that it should be extracted into a local variable assingment instead.
    pub fn is_simple(&self) -> bool {
        match self {
            GenExpr::Embed(r_expr) | GenExpr::TyValCon(r_expr) => !r_expr.is_complex(),

            GenExpr::BlockScope(block) => block.is_simple(),

            GenExpr::WrapSome(g_expr)
            | GenExpr::WrapBox(g_expr)
            | GenExpr::Try(g_expr)
            | GenExpr::ResultOk(_, g_expr)
            | GenExpr::ResultErr(g_expr) => g_expr.is_simple(),

            GenExpr::Control(_) => false,
            GenExpr::CallThunk(_) => false,
        }
    }
}

/// Abstraction layer between `TypedExpr` (internal AST) and `RustStmt` (external AST)
///
/// `GenStmt` is intended to be a bridge between `TypedExpr` and `RustStmt` that
/// preserves enough type-adjacent information about each expression and binding
/// to perform last-minute mutations of the content that would be much less easy
/// to accomplish on a pure `RustStmt` tree without annotations or introspection
/// rules that are very fragile and difficult to reason about.
#[derive(Clone, Debug)]
pub(crate) enum GenStmt {
    /// Evaluate a `GenExpr` without binding its value locally
    Expr(GenExpr),
    /// One-to-one lifted `RustStmt` without exposure for further modifications
    Embed(RustStmt),
    /// One-time immutable binding of an expression, modeled as `GenBlock`.
    BindOnce(Label, GenBlock),
}

impl GenStmt {
    /// Returns a mutable reference to the `GenBlock` assigned to a sigbind if the name of the binding matches `query`.
    ///
    /// Returns None if the binding-name is anon-match, or if `self` is not a significant binding.
    #[expect(unused)]
    pub fn get_bind_as_mut(&mut self, query: impl AsRef<str>) -> Option<&mut GenBlock> {
        match self {
            GenStmt::BindOnce(lab, rhs) if lab.as_ref() == query.as_ref() => Some(rhs),
            GenStmt::BindOnce(..) | GenStmt::Embed(..) | GenStmt::Expr(..) => None,
        }
    }

    /// Returns the name for a distinguished binding (e.g. [`GenStmt::BindOnce`]), if there is one,
    /// or None if there is not.
    #[expect(unused)]
    pub const fn bind_name(&self) -> Option<&Label> {
        match self {
            GenStmt::BindOnce(lab, ..) => Some(lab),
            GenStmt::Embed(..) => None,
            GenStmt::Expr(..) => None,
        }
    }

    pub fn assign<Name: IntoLabel>(binding: Name, rhs: GenBlock) -> Self {
        GenStmt::BindOnce(binding.into(), rhs)
    }
}

/// Abstraction for thunk constructed directly from a body (`GenBlock`)
#[derive(Debug, Clone)]
pub(crate) struct GenThunk {
    thunk_body: GenBlock,
}

impl GenThunk {
    pub const fn new(thunk_body: GenBlock) -> Self {
        GenThunk { thunk_body }
    }

    pub fn call(self) -> GenExpr {
        GenExpr::CallThunk(Box::new(self))
    }
}

pub(super) type GenControl = RustControl<GenBlock>;

#[derive(Debug, Clone, Default)]
pub(crate) struct GenBlock {
    pub(super) stmts: Vec<GenStmt>,
    pub(super) ret: Option<GenExpr>,
}

impl GenBlock {
    /// Constructs a new, empty `GenBlock`.
    #[expect(dead_code)]
    pub const fn new() -> Self {
        GenBlock {
            stmts: Vec::new(),
            ret: None,
        }
    }

    /// Returns true if the `GenBlock` is empty - i.e. contains no statements and no return value.
    pub const fn is_empty(&self) -> bool {
        self.stmts.is_empty() && self.ret.is_none()
    }

    /// Constructs a `GenBlock` from a possibly-empty list of statements `Vec<GenStmt>` and a possibly-none (implicit) return value `Option<GenExpr>`.
    pub const fn from_parts(stmts: Vec<GenStmt>, ret: Option<GenExpr>) -> Self {
        GenBlock { stmts, ret }
    }

    /// Inserts the single statement `before` at the start of the statements contained in `self`.
    pub(super) fn prepend_stmt(&mut self, before: GenStmt) {
        // REVIEW - indexing scheme must be resilient to prepend and append...
        let mut stmts = Vec::with_capacity(self.stmts.len() + 1);
        stmts.push(before);
        stmts.append(&mut self.stmts);
        self.stmts = stmts;
    }

    /// Inserts the statements contained in the iterable `preamble`, in order, directly before
    /// the statements contained in `self`.
    pub(super) fn prepend_stmts(&mut self, preamble: impl IntoIterator<Item = GenStmt>) {
        let stmts =
            Iterator::chain(preamble.into_iter(), self.stmts.drain(..)).collect::<Vec<GenStmt>>();
        self.stmts = stmts;
    }

    /// Performs an in-place transformation of the return value of `self`, wrapping it in `Some`. If there is no explicit return-value,
    /// wraps the implicit return-value of `()` in `Some`.
    pub fn wrap_some_final_value(&mut self) {
        let fallback = || -> Result<_, std::convert::Infallible> {
            Ok(Some(GenExpr::from(RustExpr::UNIT.wrap_some())))
        };
        self.transform_return_value(GenExpr::wrap_some, fallback)
            .unwrap()
    }

    /// Mirrors `wrap_some_final_value` exactly, but for `Box::new(..)` instead of `Some(..)`.
    fn wrap_box_final_value(&mut self) {
        let fallback = || -> Result<_, std::convert::Infallible> {
            Ok(Some(GenExpr::from(RustExpr::UNIT.wrap_box())))
        };
        self.transform_return_value(GenExpr::wrap_box, fallback)
            .unwrap()
    }

    /// Performs an in-place transformation of the return value of `self` using the given function `f`.
    ///
    /// If `self.ret` is `Some(val)`, changes it to `Some(f(val))`.
    ///
    /// If `self.ret` is `None`, calls `fallback`, either storing the `Ok` result in `self.ret` or returning the `Err` it produces.
    fn transform_return_value<E, F, G>(&mut self, f: F, fallback: G) -> Result<(), E>
    where
        F: Fn(GenExpr) -> GenExpr,
        G: FnOnce() -> Result<Option<GenExpr>, E>,
    {
        if let Some(val) = self.ret.take() {
            self.ret.replace(f(val));
        } else {
            self.ret = fallback()?;
        }
        Ok(())
    }

    /// Given a bare `RustStmt`, constructs a `GenBlock` containing that single statement and nothing else.
    pub fn mono_statement(stmt: RustStmt) -> Self {
        GenBlock {
            stmts: vec![GenStmt::Embed(stmt)],
            ret: None,
        }
    }

    /// Constructs a traditional `RustBlock` value from a `GenBlock`, consuming the original in the process.
    pub fn synthesize(self) -> RustBlock {
        let ret = self.ret.map(RustExpr::from);
        if self.stmts.is_empty() {
            (Vec::new(), ret)
        } else {
            let stmts = self.stmts.into_iter().map(RustStmt::from).collect();
            (stmts, ret)
        }
    }

    /// Constructs a `GenBlock` consisting of a single expression, without any preliminary bindings, extra logic, or control statements.
    pub const fn simple_expr(expr: RustExpr) -> Self {
        GenBlock {
            stmts: Vec::new(),
            ret: Some(GenExpr::Embed(expr)),
        }
    }

    /// Constructs a `GenBlock` consisting of a single expression, without any preliminary bindings, extra logic, or control statements.
    pub const fn single_expr(expr: GenExpr) -> Self {
        GenBlock {
            stmts: Vec::new(),
            ret: Some(expr),
        }
    }

    /// Constructs a `GenBlock` of the form `return <expr>`, as a standalone `RustStmt`.
    pub fn explicit_return(expr: RustExpr) -> Self {
        GenBlock {
            stmts: vec![GenStmt::Embed(RustStmt::Return(ReturnKind::Keyword, expr))],
            ret: None,
        }
    }

    pub fn implicit_return(expr: RustExpr) -> Self {
        GenBlock {
            stmts: vec![GenStmt::Embed(RustStmt::Return(ReturnKind::Implicit, expr))],
            ret: None,
        }
    }

    /// Constructs a `GenBlock` without any promotion-eligible bindings, from a sequence of `RustStmt` and a `RustExpr`.
    pub fn lift_block(logic: impl IntoIterator<Item = RustStmt>, ret: RustExpr) -> Self {
        GenBlock {
            stmts: logic.into_iter().map(GenStmt::Embed).collect(),
            ret: Some(GenExpr::Embed(ret)),
        }
    }

    /// Converts a `GenBlock` into a `Vec<RustStmt>` (e.g. for use in `RustControl` constructs)
    /// by mapping the (optional) trailing `RustExpr` into an implicit-return `RustStmt` after
    /// fully manifesting any distinguished bindings.
    ///
    /// Should only be used in contexts where it is known (or strongly assumed) that there are no
    /// modifications that need to be made to the `GenBlock` before manifestation.
    pub fn flatten(self) -> Vec<RustStmt> {
        let (mut stmts, ret) = self.synthesize();
        if stmts.is_empty() {
            match ret {
                None => Vec::new(),
                Some(expr) => vec![RustStmt::Return(ReturnKind::Implicit, expr)],
            }
        } else {
            if let Some(expr) = ret {
                stmts.push(RustStmt::Return(ReturnKind::Implicit, expr));
            }
            stmts
        }
    }

    pub fn is_simple(&self) -> bool {
        self.stmts.is_empty()
            && match &self.ret {
                None => true,
                Some(g_expr) => g_expr.is_simple(),
            }
    }
}

impl GenBlock {
    /// Refactor a GenBlock so that any short-circuiting statements before the implicit-return-value
    /// are caught at the implicit-return site rather than escaping the current function (or closure)
    /// altogether.
    ///
    /// E.g.
    /// ```ignore
    /// fn incorrect() -> Result<bool, E> {
    ///     let x = {
    ///         let y = fallible_operation()?;
    ///         Ok(y)
    ///     };
    ///     match x {
    ///         Ok(_x) => return Ok(true),
    ///         Err(_e) => return Ok(false),
    ///     }
    /// }
    ///
    /// fn correct() -> Result<bool, E> {
    ///     let x = (||
    ///         let y = fallible_operation()?;
    ///         Ok(y)
    ///     )();
    ///     match x {
    ///         Ok(_x) => return Ok(true),
    ///         Err(_e) => return Ok(false),
    ///     }
    /// }
    /// ```
    pub fn local_try(self) -> GenBlock {
        if self.stmts.iter().any(GenStmt::is_short_circuiting) {
            let GenBlock { stmts, ret } = self;
            let thunk_body = GenBlock {
                stmts,
                ret: ret.map(|expr| expr.wrap_ok(Some("PResult"))),
            };
            let ret = GenThunk::new(thunk_body).call().wrap_try();
            GenBlock {
                stmts: Vec::new(),
                ret: Some(ret),
            }
        } else {
            self
        }
    }

    /// Applies a lambda-abstraction to a `GenBlock` so that engine logic isn't affected
    /// by short-circuiting behavior of `?` and `return Err(...)` within the block in question
    ///
    /// Used when the value of `Err` must be inspected (as in `PeekNot` or `Alts`),
    /// rather than externally short-circuited on via `?` (in which case, [`local_try`](Self::local_try) should be used).
    pub(super) fn abstracted_try(self) -> GenBlock {
        if self.stmts.iter().any(GenStmt::is_short_circuiting) {
            let GenBlock { stmts, ret } = self;
            let thunk_body = GenBlock {
                stmts,
                ret: ret.map(|expr| expr.wrap_ok(Some("PResult"))),
            };
            let ret = GenThunk::new(thunk_body).call();
            GenBlock {
                stmts: Vec::new(),
                ret: Some(ret),
            }
        } else {
            let Some(ret) = self.ret else {
                unreachable!("unexpected: abstracted_try_block called with no return-value to wrap")
            };
            if ret.is_short_circuiting() {
                let thunk_ret = ret.wrap_ok(Some("PResult"));
                let ret = GenThunk::new(GenBlock {
                    stmts: Vec::new(),
                    ret: Some(thunk_ret),
                })
                .call();
                GenBlock {
                    stmts: self.stmts,
                    ret: Some(ret),
                }
            } else {
                // Callers always inspect the result as a `PResult`, even when the block cannot fail
                Self {
                    ret: Some(ret.wrap_ok(Some("PResult"))),
                    ..self
                }
            }
        }
    }
}

mod __impls {
    use super::*;

    // SECTION - upcasts and conversions to Gen{Stmt,Expr,Block}
    impl From<RustExpr> for GenBlock {
        fn from(value: RustExpr) -> Self {
            GenBlock {
                stmts: Vec::new(),
                ret: Some(GenExpr::Embed(value)),
            }
        }
    }

    impl From<GenExpr> for GenBlock {
        fn from(value: GenExpr) -> Self {
            GenBlock {
                stmts: Vec::new(),
                ret: Some(value),
            }
        }
    }

    impl From<GenControl> for GenBlock {
        fn from(value: GenControl) -> Self {
            GenBlock {
                stmts: Vec::new(),
                ret: Some(GenExpr::Control(Box::new(value))),
            }
        }
    }

    impl From<GenControl> for GenExpr {
        fn from(value: GenControl) -> Self {
            GenExpr::Control(Box::new(value))
        }
    }

    impl From<Vec<GenStmt>> for GenBlock {
        fn from(stmts: Vec<GenStmt>) -> Self {
            GenBlock { stmts, ret: None }
        }
    }

    impl From<RustStmt> for GenStmt {
        fn from(value: RustStmt) -> Self {
            GenStmt::Embed(value)
        }
    }

    impl From<RustExpr> for GenStmt {
        fn from(value: RustExpr) -> Self {
            GenStmt::Expr(GenExpr::Embed(value))
        }
    }

    impl From<GenExpr> for GenStmt {
        fn from(value: GenExpr) -> Self {
            GenStmt::Expr(value)
        }
    }

    impl From<RustControl<GenBlock>> for GenStmt {
        fn from(value: RustControl<GenBlock>) -> Self {
            GenStmt::Expr(GenExpr::Control(Box::new(value)))
        }
    }

    impl From<RustExpr> for GenExpr {
        fn from(value: RustExpr) -> Self {
            GenExpr::Embed(value)
        }
    }
    // !SECTION

    // SECTION - downcasts and conversions to Rust{Stmt,Expr}
    impl From<GenBlock> for RustExpr {
        fn from(value: GenBlock) -> Self {
            let (stmts, ret) = value.synthesize();

            // REVIEW - do we always want an explicit Unit here?
            let val = ret.unwrap_or(RustExpr::Void);

            if stmts.is_empty() {
                val
            } else {
                RustExpr::BlockScope(stmts, Box::new(val))
            }
        }
    }

    impl From<GenBlock> for Vec<RustStmt> {
        fn from(value: GenBlock) -> Vec<RustStmt> {
            value.flatten()
        }
    }

    impl From<GenStmt> for RustStmt {
        fn from(value: GenStmt) -> Self {
            match value {
                GenStmt::Expr(gen_expr) => RustStmt::Expr(RustExpr::from(gen_expr)),
                GenStmt::Embed(stmt) => stmt,
                GenStmt::BindOnce(bind_name, block) => RustStmt::assign(bind_name, block.into()),
            }
        }
    }

    impl From<GenExpr> for RustExpr {
        fn from(value: GenExpr) -> Self {
            match value {
                GenExpr::BlockScope(block) => RustExpr::from(*block),
                GenExpr::Embed(expr) | GenExpr::TyValCon(.., expr) => expr,
                GenExpr::Control(ctrl) => {
                    RustExpr::Control(Box::new(RustControl::translate(*ctrl)))
                }
                GenExpr::WrapSome(expr) => RustExpr::from(*expr).wrap_some(),
                GenExpr::WrapBox(expr) => RustExpr::from(*expr).wrap_box(),
                GenExpr::ResultOk(qual, expr) => RustExpr::from(*expr).wrap_ok(qual),
                GenExpr::ResultErr(expr) => RustExpr::from(*expr).err(),
                GenExpr::Try(expr) => RustExpr::from(*expr).wrap_try(),
                GenExpr::CallThunk(thunk) => {
                    let closure = if thunk.thunk_body.ret.is_none() {
                        RustClosure::thunk_body(thunk.thunk_body.flatten())
                    } else {
                        RustClosure::thunk_expr(RustExpr::from(thunk.thunk_body))
                    };
                    RustExpr::Closure(closure).call()
                }
            }
        }
    }
    // !SECTION

    impl ShortCircuit for GenBlock {
        fn is_short_circuiting(&self) -> bool {
            self.stmts.is_short_circuiting()
                || self.ret.as_ref().is_some_and(GenExpr::is_short_circuiting)
        }
    }

    impl ShortCircuit for GenStmt {
        fn is_short_circuiting(&self) -> bool {
            match self {
                GenStmt::Expr(gen_expr) => gen_expr.is_short_circuiting(),
                GenStmt::Embed(stmt) => stmt.is_short_circuiting(),
                GenStmt::BindOnce(_, block) => block.is_short_circuiting(),
            }
        }
    }

    impl ShortCircuit for GenExpr {
        fn is_short_circuiting(&self) -> bool {
            match self {
                GenExpr::Embed(expr) => expr.is_short_circuiting(),
                GenExpr::TyValCon(expr) => expr.is_short_circuiting(),
                GenExpr::Control(ctrl) => ctrl.is_short_circuiting(),
                GenExpr::ResultOk(.., expr)
                | GenExpr::ResultErr(expr)
                | GenExpr::WrapSome(expr)
                | GenExpr::WrapBox(expr) => expr.is_short_circuiting(),
                GenExpr::BlockScope(block) => block.is_short_circuiting(),
                GenExpr::Try(..) => true,
                GenExpr::CallThunk(..) => false,
            }
        }
    }
}

#[cfg(test)]
mod genexpr_tests {
    use super::rust_ast::ToFragmentExt;
    use super::*;
    use crate::{output::Fragment, precedence::Precedence};

    fn expr_to_fragment(expr: GenExpr) -> Fragment {
        let block = GenBlock::single_expr(expr);
        let (stmts, ret) = block.synthesize();
        assert!(stmts.is_empty());
        let Some(ret) = ret else { unreachable!() };
        ret.to_fragment_precedence(Precedence::TOP)
    }

    #[test]
    /// Behavior regression for [`GenExpr::wrap_some`] that documents the current behavior, specifically the fact that `GenExpr::Control` are non-distrubively wrapped
    /// (i.e. `Some(if <expr> { .. } else { .. })` rather than `(if <expr> { Some(..) } else { Some(..) })`).
    // REVEIW - consider how often this case occurs in practice, and if it is preferable to adjust the logic to make Some-wrapping distributive over certain control-flow expressions
    fn regression_wrap_some_non_distributive_over_control() {
        let if_ctrl: RustControl<GenBlock> = {
            let scrutinee = Box::new(RustExpr::local("x"));
            let then_branch = GenBlock::simple_expr(RustExpr::local("y"));
            let else_branch = GenBlock::simple_expr(RustExpr::local("z"));
            RustControl::If(scrutinee, then_branch, Some(else_branch))
        };

        let match_ctrl: RustControl<GenBlock> = {
            let scrutinee = Box::new(RustExpr::local("x"));
            let true_case = {
                let lhs =
                    MatchCaseLHS::Pattern(RustPattern::PrimLiteral(RustPrimLit::Boolean(true)));
                let rhs = GenBlock::simple_expr(RustExpr::local("y"));
                (lhs, rhs)
            };
            let false_case = {
                let lhs =
                    MatchCaseLHS::Pattern(RustPattern::PrimLiteral(RustPrimLit::Boolean(false)));
                let rhs = GenBlock::simple_expr(RustExpr::local("z"));
                (lhs, rhs)
            };
            RustControl::Match(
                scrutinee,
                RustMatchBody::Irrefutable(vec![true_case, false_case]),
            )
        };
        let if_expr = GenExpr::Control(Box::new(if_ctrl));
        let match_expr = GenExpr::Control(Box::new(match_ctrl));

        let wrapped_if = GenExpr::wrap_some(if_expr.clone());
        let wrapped_match = GenExpr::wrap_some(match_expr.clone());

        let if_oput_manual_wrap = format!("Some({})", expr_to_fragment(if_expr));
        let wrapped_if_oput = format!("{}", expr_to_fragment(wrapped_if));

        assert_eq!(wrapped_if_oput, if_oput_manual_wrap);

        let match_oput_manual_wrap = format!("Some({})", expr_to_fragment(match_expr));
        let wrapped_match_oput = format!("{}", expr_to_fragment(wrapped_match));

        assert_eq!(wrapped_match_oput, match_oput_manual_wrap);
    }
}
