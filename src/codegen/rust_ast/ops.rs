use super::*;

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
