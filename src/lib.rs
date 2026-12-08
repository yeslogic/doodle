#![allow(clippy::new_without_default)]
#![deny(rust_2018_idioms)]

use serde::Serialize;

use crate::bounds::Bounds;
use crate::byte_set::ByteSet;

pub mod alt;
pub mod bounds;
pub mod byte_set;
pub mod codegen;
pub mod decoder;

pub mod dep_ref;
pub(crate) mod fixed;
pub use dep_ref::DepFormat;

pub mod error;
pub mod helper;
pub mod loc_decoder;
pub mod marker;
pub use marker::{BaseKind, Endian, FixedReadKind};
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

pub(crate) mod validation;

mod expr;
pub use expr::{Arith, Expr, IntRel, KeySearch, ProjKind, UnaryOp, ViewExpr};
pub(crate) use expr::{bool_or_any, mk_value_expr, seq_elem_or_any, unsigned_or_any};

mod format_module;
pub use format_module::{FormatModule, FormatRef};

mod match_tree;
#[cfg(test)]
pub(crate) use match_tree::MATCH_TREE_MAX_DEPTH;
pub use match_tree::{MatchTree, MaybeTyped};
pub(crate) use match_tree::{Next, NextDependence};

mod type_scope;
pub use type_scope::{TypeScope, ValueKind};

pub type Label = std::borrow::Cow<'static, str>;

pub trait IntoLabel: Into<Label> {}

impl<T> IntoLabel for T where T: Into<Label> {}

pub(crate) mod pattern;
pub use pattern::Pattern;

pub(crate) mod valuetype;
pub use valuetype::{BaseType, TypeHint, ValueType};

#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
pub enum DynFormat {
    /// Huffman(lengths, values)
    Huffman(Box<Expr>, Option<Box<Expr>>),
}

#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
pub enum ViewFormat {
    /// CaptureBytes(N): captures a slice of N bytes from the start of the View
    CaptureBytes(Box<Expr>),
    /// ReadArray(M, Kind): captures an array of M elements of the indicated Kind
    ReadArray(Box<Expr>, FixedReadKind),
    /// ReifyView: produces a value-element that encapsulates the View-object
    ReifyView,
}

/// Operations we want to treat as semi-first-class in downstream processing,
/// without forcing us to add new primitives into the Format layer.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "tag", content = "args")]
pub enum CommonOp {
    // FIXME[epic=signed-parse] - add in expressivity for signed-integer parsing as commonop
    EndianParse(BaseKind<Endian>),
}

/// The input is a UTF-8 encoded string, and the output is a UTF-8 encoded string
// NOTE - as currently defined, StyleHint could easily be Copy, but it would be a breaking change if we later had to remove that trait
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "tag", content = "args")]
pub enum StyleHint {
    /// Old-style: all field-parses are named and persisted in the original order
    /// New-style: not all fields are persisted, and names can be changed as needed
    Record {
        old_style: bool,
    },
    AsciiStr,
    AsciiChar,
    // REVIEW - consider implementing Utf8Char
    UTF8Str,
    Common(CommonOp),
}

pub(crate) mod record_fmt;
pub(crate) use record_fmt::{OwnedRecordFormat, RecordBuilder};

pub mod format;
pub use format::{Format, RepeatRange};

#[cfg(test)]
mod test;
