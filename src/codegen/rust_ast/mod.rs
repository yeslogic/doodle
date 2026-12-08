use std::borrow::Cow;
use std::cmp::Ordering;
use std::rc::Rc;

pub(crate) mod analysis;
pub(crate) mod ident;
pub(crate) mod rebind;
pub(crate) mod resolve;

mod expr;
pub(crate) use expr::*;
mod item;
pub(crate) use item::*;
mod ops;
pub(crate) use ops::*;
mod stmt;
pub(crate) use stmt::*;
mod ty;
pub(crate) use ty::*;

use crate::numeric::elaborator::IntType as ExtIntType;
use crate::numeric::elaborator::PrimInt as ExtPrimInt;
pub(crate) use ident::LtIdent;
use ident::sanitize_label;

use crate::codegen::model::{DEFAULT_LT, READ_ARRAY_IS_COPY, VIEW_OBJECT_IS_COPY};
use crate::output::{Fragment, FragmentBuilder};

use crate::precedence::{Precedence, cond_paren};
use crate::valuetype::{BaseNumType, SignedIntType};
use crate::{BaseKind, BaseType, Endian, IntoLabel, Label, ValueType};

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
mod test;

pub mod short_circuit;
use num_bigint::BigInt;
pub use short_circuit::{ShortCircuit, ShortCircuitExt, ValueCheckpoint};

pub mod var_container;
pub(crate) use var_container::VarContainer;
