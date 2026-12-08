pub mod helper;
pub mod prelude;

mod compiler;
pub use compiler::*;
mod format_ext;
pub use format_ext::*;
mod format_module_ext;
pub use format_module_ext::*;
mod value_type_ext;
pub use value_type_ext::*;

use crate::format::FailMsg;
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
    num::NonZeroUsize,
    rc::Rc,
};

use anyhow::{Result as AResult, anyhow};
use log::info;
use serde::Serialize;

use crate::{
    BaseType, ByteSet, DynFormat, Expr, FixedReadKind, Format, FormatModule, FormatRef, IntoLabel,
    IxHeap, Label, Pattern, RepeatRange, StyleHint, TypeScope, ValueKind, ValueType, ViewExpr,
    typecheck::error::UnificationError,
    validation::Condition,
    valuetype::{BaseNumType, Container, SignedIntType},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd, Eq, Ord, Hash)]
pub enum ModelKind {
    #[default]
    BaseModel = 0,
    AltModel = 1,
}

#[cfg(test)]
mod tests;
