#![allow(clippy::new_without_default)]
#![deny(rust_2018_idioms)]

use crate::bounds::Bounds;
use crate::byte_set::ByteSet;

pub mod alt;
pub mod bounds;
pub mod byte_set;
pub mod codegen;

mod core;
pub use self::core::{
    Arith, BaseKind, BaseType, CommonOp, DepFormat, DynFormat, Endian, Expr, FixedReadKind, Format,
    FormatModule, FormatRef, IntRel, IntoLabel, KeySearch, Label, Pattern, ProjKind, RepeatRange,
    StyleHint, TypeHint, TypeScope, UnaryOp, ValueKind, ValueType, ViewExpr, ViewFormat, dep_ref,
    format, marker,
};
pub(crate) use self::core::{
    OwnedRecordFormat, RecordBuilder, bool_or_any, mk_value_expr, pattern, record_fmt,
    seq_elem_or_any, unsigned_or_any, validation, valuetype,
};

pub mod decoder;

pub(crate) mod fixed;

pub mod error;
pub mod helper;
pub mod loc_decoder;
pub mod numeric;
pub mod output;
pub mod parser;
mod precedence;
pub mod prelude;
pub mod read;
pub(crate) mod recursion;

pub mod scope;

mod typecheck;
pub use typecheck::{TCResult, base_set, error::TCError, typecheck};
mod util;
pub(crate) use util::IxHeap;

mod match_tree;
#[cfg(test)]
pub(crate) use match_tree::MATCH_TREE_MAX_DEPTH;
pub use match_tree::{MatchTree, MaybeTyped};
pub(crate) use match_tree::{Next, NextDependence};

#[cfg(test)]
mod test;
