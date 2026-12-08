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
                RustMatchBody::Refutable(cases, ..) | RustMatchBody::Irrefutable(cases) => cases
                    .iter()
                    .map(|(_, body)| body)
                    .any(<Vec<RustStmt>>::needs_ok),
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
            RustExpr::Index(head, index) => head.short_circuit_rank() | index.short_circuit_rank(),
            RustExpr::Slice(seq, start, stop) => {
                seq.short_circuit_rank() | start.short_circuit_rank() | stop.short_circuit_rank()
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
            RustOp::InfixOp(_, lhs, rhs) => lhs.is_short_circuiting() || rhs.is_short_circuiting(),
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
