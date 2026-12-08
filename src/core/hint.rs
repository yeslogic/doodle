use serde::Serialize;

use crate::{BaseKind, Endian};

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
