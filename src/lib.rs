#![allow(clippy::new_without_default)]
#![deny(rust_2018_idioms)]

use crate::bounds::Bounds;
use crate::byte_set::ByteSet;

pub mod alt;

mod analysis;
#[cfg(test)]
pub(crate) use analysis::MATCH_TREE_MAX_DEPTH;
pub use analysis::{MatchTree, MaybeTyped};
pub(crate) use analysis::{Next, NextDependence, fixed, recursion};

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

pub mod helper;
pub mod numeric;
pub mod output;
pub mod parser;
mod precedence;
pub mod prelude;

mod runtime;
pub use runtime::{decoder, error, loc_decoder, read, scope};

mod typecheck;
pub use typecheck::{TCResult, base_set, error::TCError, typecheck};
mod util;
pub(crate) use util::IxHeap;

#[cfg(test)]
mod test;
