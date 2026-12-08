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
    Arith, BaseKind, BaseType, CommonOp, DynFormat, Endian, Expr, FixedReadKind, Format,
    FormatModule, FormatRef, IntRel, IntoLabel, KeySearch, Label, Pattern, ProjKind, RepeatRange,
    StyleHint, TypeHint, UnaryOp, ValueType, ViewExpr, ViewFormat, format, marker,
};
pub(crate) use self::core::{
    bool_or_any, mk_value_expr, pattern, seq_elem_or_any, unsigned_or_any, validation, valuetype,
};

pub mod decoder;

pub mod dep_ref;
pub(crate) mod fixed;
pub use dep_ref::DepFormat;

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

mod type_scope;
pub use type_scope::{TypeScope, ValueKind};

pub(crate) mod record_fmt;
pub(crate) use record_fmt::{OwnedRecordFormat, RecordBuilder};

#[cfg(test)]
mod test;
