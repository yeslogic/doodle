use core::panic;
use std::{fmt, io, rc::Rc};

use crate::FixedReadKind;
use crate::KeySearch;
use crate::precedence::{Precedence, cond_paren};
use crate::validation::{Condition, Severity};
use crate::{
    Arith, CommonOp, DynFormat, Expr, Format, FormatModule, IntRel, Label, Pattern, StyleHint,
    UnaryOp, ViewExpr, ViewFormat, byte_set::ByteSet, record_fmt::FieldLabel,
    record_fmt::RecordFormat,
};
use crate::{
    decoder::{SeqKind, Value},
    loc_decoder::{ParseLoc, Parsed, ParsedValue},
};

use super::{Fragment, FragmentBuilder, Symbol};

fn atomic_value_to_string(value: &Value) -> String {
    match value {
        Value::U8(n) => n.to_string(),
        _ => panic!("expected atomic value"),
    }
}

pub fn print_decoded_value(module: &FormatModule, value: &Value, format: &Format) {
    use std::io::Write;
    let frag = TreePrinter::new(module).compile_decoded_value(value, format);
    let mut lock = io::stdout().lock();
    if let Err(e) = write!(&mut lock, "{frag}") {
        eprintln!("error: {e}");
    }
}

pub fn print_parsed_decoded_value(module: &FormatModule, p_value: &ParsedValue, format: &Format) {
    use std::io::Write;
    let frag = TreePrinter::new(module).compile_decoded_parsedvalue(p_value, format);
    let mut lock = io::stdout().lock();
    if let Err(e) = write!(&mut lock, "{frag}") {
        eprintln!("error: {e}");
    }
}

enum Column {
    Branch,
    Space,
}

pub struct Flags {
    collapse_mapped_values: bool,
    omit_implied_values: bool,
    tables_for_record_sequences: bool,
    pretty_ascii_strings: bool,
    pretty_utf8_strings: bool,
    hide_double_underscore_fields: bool,
    show_redundant_formats: bool,
    summarize_boolean_record_set_fields: bool,
}

pub struct TreePrinter<'module> {
    gutter: Vec<Column>,
    preview_len: Option<usize>,
    flags: Flags,
    module: &'module FormatModule,
}

type Field<T> = (Label, T);
type FieldPValue = Field<ParsedValue>;
type FieldValue = Field<Value>;

// Centralized logic for what Fragment to display for `{Parsed,}Value::Permit(Err(None))`
fn fragment_permit_err_none() -> Fragment {
    Fragment::string("NO_VALUE")
}

impl<'module> TreePrinter<'module> {
    fn is_implied_value_format_old_style_record(&self, format: &Format) -> bool {
        match format {
            Format::LetFormat(bind, _, inner) => {
                self.is_implied_value_format(bind)
                    && self.is_implied_value_format_old_style_record(inner)
            }
            Format::Compute(..) => true,
            other => unreachable!("unexpected format {other:?}"),
        }
    }

    fn is_implied_value_format_new_style_record(&self, format: &Format) -> bool {
        let record_format = format.to_record_format();
        for (field_label, format) in record_format.iter() {
            if let FieldLabel::Permanent { .. } = field_label {
                if !self.is_implied_value_format(format) {
                    return false;
                }
            }
        }
        true
    }

    fn is_implied_value_format(&self, format: &Format) -> bool {
        match format {
            Format::ItemVar(level, _args, _views) => {
                self.is_implied_value_format(self.module.get_format(*level))
            }
            Format::RecVar(_) => unreachable!(
                "Format::RecVar is rewritten to ItemVar at batch registration; never appears in a stored Format"
            ),
            Format::EndOfInput => true,
            Format::Phantom(_) => true,
            Format::Byte(bs) => bs.len() == 1,
            Format::Tuple(fields) => fields.iter().all(|f| self.is_implied_value_format(f)),
            #[cfg(feature = "format_enforce")]
            Format::Enforce(f) => self.is_implied_value_format(f),
            Format::Permit(f, _e) => self.is_implied_value_format(f),
            Format::Hint(StyleHint::Common(_), inner) => self.is_implied_value_format(inner),
            Format::Hint(StyleHint::AsciiChar, inner) => self.is_implied_value_format(inner),
            Format::Hint(StyleHint::AsciiStr, inner) => self.is_implied_value_format(inner),
            Format::Hint(StyleHint::UTF8Str, inner) => self.is_implied_value_format(inner),
            Format::Hint(StyleHint::Record { old_style }, inner) => {
                if *old_style {
                    self.is_implied_value_format_old_style_record(inner)
                } else {
                    self.is_implied_value_format_new_style_record(inner)
                }
            }
            Format::Repeat(format)
            | Format::Repeat1(format)
            | Format::RepeatCount(_, format)
            | Format::RepeatUntilSeq(_, format)
            | Format::RepeatBetween(_, format)
            | Format::RepeatUntilLast(_, format) => self.is_implied_value_format(format),
            Format::Slice(_, format) => self.is_implied_value_format(format),
            // REVIEW - vvv these cases were previously covered by catch-all false vvv
            Format::FailWith(_) => true,
            Format::Align(_) => true,
            Format::Variant(_, inner) => self.is_implied_value_format(inner),
            Format::Union(formats) | Format::UnionNondet(formats) => {
                formats.len() == 1 && self.is_implied_value_format(&formats[0])
            }
            Format::Sequence(formats) => formats.iter().all(|f| self.is_implied_value_format(f)),
            Format::AccumUntil(..) => false,
            Format::ForEach(..) => false,
            Format::Maybe(..) => false,
            Format::Peek(format) => self.is_implied_value_format(format),
            // the skipped-byte count is not implied by the format
            Format::SkipTo(_) => false,
            Format::PeekNot(_) => true,
            Format::Bits(format) => self.is_implied_value_format(format),
            Format::WithRelativeOffset(.., format) => self.is_implied_value_format(format),
            Format::Map(format, ..) => self.is_implied_value_format(format),
            Format::Where(format, ..) => self.is_implied_value_format(format),
            // NOTE - without knowing whether _expr is a const-expr, we can't know whether the value is implied by the format
            Format::Compute(_expr) => false,
            Format::Let(.., format) => self.is_implied_value_format(format),
            Format::Match(..) => false,
            Format::Dynamic(.., format) => self.is_implied_value_format(format),
            Format::Apply(_) => false,
            Format::Pos => false,
            Format::SkipRemainder => true,
            Format::DecodeBytes(_, format) => self.is_implied_value_format(format),
            Format::LetFormat(.., format) | Format::MonadSeq(_, format) => {
                self.is_implied_value_format(format)
            }
            Format::LiftedOption(opt_format) => opt_format
                .as_ref()
                .is_none_or(|f| self.is_implied_value_format(f)),
            Format::WithView(..) => false,
            Format::LetView(_, format) | Format::ParseFromView(_, format) => {
                self.is_implied_value_format(format)
            }
        }
    }

    fn is_atomic_format(&self, format: &Format) -> bool {
        match format {
            Format::ItemVar(level, _args, _views) => {
                self.is_atomic_format(self.module.get_format(*level))
            }
            Format::Byte(_) => true,
            Format::Hint(StyleHint::Common(..), inner) => self.is_atomic_format(inner),
            Format::Hint(StyleHint::AsciiChar, inner) => self.is_atomic_format(inner),
            _ => false,
        }
    }

    fn try_as_record_with_atomic_fields<'a>(
        &'a self,
        format: &'a Format,
    ) -> Option<Vec<(&'a Label, &'a Format)>> {
        let mut fields = Vec::new();
        match format {
            Format::ItemVar(level, _args, _views) => {
                self.try_as_record_with_atomic_fields(self.module.get_format(*level))
            }
            Format::Hint(StyleHint::Record { .. }, ..) => {
                let record_fmt = format.to_record_format();
                for (field_label, field_format) in record_fmt.iter() {
                    match field_label {
                        FieldLabel::Permanent { in_value, .. }
                            if !(in_value.starts_with("__")
                                && self.flags.hide_double_underscore_fields) =>
                        {
                            if self.is_atomic_format(field_format) {
                                fields.push((*in_value, *field_format));
                            } else {
                                return None;
                            }
                        }
                        _ => continue,
                    }
                }
                Some(fields)
            }
            _ => None,
        }
    }

    /// Returns `true` for values that are 'atomic', i.e. cannot be decomposed into sub-values.
    ///
    /// Atomic values include:
    ///
    /// - `Char`, `Bool`, `U8`, `U16`, `U32`, `U64`, `Usize`, `Numeric`, and `View`
    /// - empty tuples, records, sequences, and integer-ranges
    /// - mono-variant wrappings of atomic values
    ///
    /// Non-trivial tuples, records, sequences, and integer-ranges, as well as any shallow embedding thereof,
    /// are considered non-atomic.
    fn is_atomic_value(&self, value: &Value, format: Option<&Format>) -> bool {
        if let Some(format) = format {
            if self.flags.pretty_ascii_strings && format.is_ascii_string_format(self.module) {
                return true;
            }
            if self.flags.pretty_utf8_strings && format.is_utf8_string_format(self.module) {
                return true;
            }
        }
        match value {
            Value::Char(_) => true,
            Value::Bool(_) => true,
            Value::U8(_) | Value::U16(_) | Value::U32(_) | Value::U64(_) => true,
            Value::Numeric(_) => true,
            Value::View { .. } => true,
            Value::Tuple(values) => values.is_empty(),
            Value::Record(fields) => fields.is_empty(),
            Value::Seq(values) => values.is_empty(),
            Value::EnumFromTo(range, _) => range.is_empty(), // since this nominally represents a Seq, apply Seq-style logic
            // FIXME - we may need to check that the `format` being passed in will be appropriately expanded if it could be indirect via FormatRef
            Value::Variant(label, value) => match format {
                Some(Format::Variant(label2, format)) => {
                    assert_eq!(label, label2);
                    self.is_atomic_value(value.as_ref(), Some(format))
                }
                _ => self.is_atomic_value(value.as_ref(), None),
            },
            Value::Mapped(orig, value) => {
                if self.flags.collapse_mapped_values {
                    self.is_atomic_value(value.as_ref(), None)
                } else {
                    match format {
                        Some(Format::Map(format, _expr)) => {
                            self.is_atomic_value(orig.as_ref(), Some(format))
                        }
                        _ => self.is_atomic_value(orig.as_ref(), None),
                    }
                }
            }
            Value::Branch(n, value) => match format.map(|f| self.unwrap_itemvars(f)) {
                Some(Format::Union(branches)) | Some(Format::UnionNondet(branches)) => {
                    let format = &branches[*n];
                    self.is_atomic_value(value.as_ref(), Some(format))
                }
                Some(Format::Match(_head, branches)) => {
                    let (_pattern, format) = &branches[*n];
                    self.is_atomic_value(value.as_ref(), Some(format))
                }
                // expose wrapped format contents
                // REVIEW[epic=correctness] - have we covered all appropriate cases?
                Some(Format::Let(.., inner))
                | Some(Format::Hint(.., inner))
                | Some(Format::WithRelativeOffset(.., inner))
                | Some(Format::ParseFromView(.., inner))
                | Some(Format::DecodeBytes(.., inner))
                | Some(Format::MonadSeq(.., inner))
                | Some(Format::LetFormat(.., inner)) => {
                    self.is_atomic_value(value.as_ref(), Some(inner))
                }
                None => self.is_atomic_value(value.as_ref(), None),
                f => panic!("expected format suitable for branch: {f:?}"),
            },
            Value::Option(None) => true,
            // FIXME[epic=workaround-hack] - we cannot easily reconstruct the format corresponding to the inner value, so we discard the format-hint
            Value::Option(Some(value)) => self.is_atomic_value(value, None),
            Value::PhantomData => true,
            Value::Permit(Ok(value) | Err(Some(value))) => self.is_atomic_value(value, None),
            Value::Permit(Err(None)) => true,
        }
    }

    fn is_atomic_parsed_value(&self, value: &ParsedValue, format: Option<&Format>) -> bool {
        if let Some(format) = format {
            if self.flags.pretty_ascii_strings && format.is_ascii_string_format(self.module) {
                return true;
            }
            if self.flags.pretty_utf8_strings && format.is_utf8_string_format(self.module) {
                return true;
            }
        }
        self.is_atomic_value(value.into_cow_value().as_ref(), format)
    }

    /// Unwraps `Format::ItemVar` levels, returning the first unwrapped non-`Format::ItemVar` format
    fn unwrap_itemvars<'a>(&'a self, format: &'a Format) -> &'a Format {
        match format {
            &Format::ItemVar(level, ..) => self.unwrap_itemvars(self.module.get_format(level)),
            _ => format,
        }
    }

    /// Generates a fragment that identifies the location of a value within the input buffer,
    /// or as being synthetic.
    fn compile_location(loc: ParseLoc) -> Fragment {
        match loc {
            ParseLoc::InBuffer { offset, length } => {
                Fragment::string(format!("BUF({offset}:+{length})"))
            }
            ParseLoc::Synthesized => Fragment::string("<SYNTH>"),
        }
    }

    /// Given the Fragment `frag` representing a value, and a location `loc` we wish to attach to it,
    /// generates a fragment that annotates the value-fragment with a fragment identifying the location.
    fn compile_with_location(frag: Fragment, loc: ParseLoc) -> Fragment {
        Fragment::intervene(
            frag,
            Fragment::string(" \t"),
            Self::compile_location(loc).delimit(Fragment::Char('['), Fragment::Char(']')),
        )
    }

    /// Produces the `Fragment` representation of a `ParsedValue`, as a standalone value. Used primarily
    /// as a fallback when the `Format` of the value does not affect its display-form, when the format
    /// cannot be fully inferred, or when the `Format`-depenent fragments are being handled separately
    /// and we want to produce the value-specific component to compose into the final display.
    fn compile_parsed_value(&mut self, value: &ParsedValue) -> Fragment {
        match value {
            ParsedValue::Flat(Parsed { loc, inner }) => {
                let symbol = match inner {
                    // Non-flat cases listed in order they are handled in the outer match
                    // REVIEW - whenever any new shapeful variants are added to Value, make sure that they are handled correctly here
                    Value::Tuple(..)
                    | Value::Seq(..)
                    | Value::Record(..)
                    | Value::Variant(..)
                    | Value::Mapped(..)
                    | Value::Branch(..)
                    | Value::Option(..)
                    | Value::Permit(..) => {
                        unreachable!("found non-flat Value in ParsedValue::Flat: {inner:?}")
                    }
                    // fall-through to all flat cases here
                    value => self.compile_value(value),
                };
                Self::compile_with_location(symbol, *loc)
            }
            ParsedValue::Tuple(vals) => self.compile_parsed_tuple(vals, None),
            ParsedValue::Seq(vals) => self.compile_parsed_seq(vals, None),
            ParsedValue::Record(fields) => self.compile_parsed_record(fields, None),
            ParsedValue::Variant(label, value) => self.compile_parsed_variant(label, value, None),
            ParsedValue::Mapped(orig, value) => {
                if self.flags.collapse_mapped_values {
                    self.compile_parsed_value(value)
                } else {
                    self.compile_parsed_value(orig)
                }
            }
            ParsedValue::Branch(_n, value) => self.compile_parsed_value(value),
            ParsedValue::Option(None) => Fragment::string("none"),
            ParsedValue::Option(Some(value)) => self.compile_parsed_variant("some", value, None),
            ParsedValue::Permit(Ok(value)) => self.compile_parsed_value(value),
            ParsedValue::Permit(Err(Some(value))) => self.compile_parsed_value(value),
            ParsedValue::Permit(Err(None)) => fragment_permit_err_none(),
        }
    }

    fn compile_byteset(bs: &ByteSet) -> Fragment {
        if bs.is_empty() {
            unreachable!("matches against empty byteset are unsatisfiable")
        } else {
            Fragment::String(bs.to_best_string())
        }
    }
}

impl<'module> TreePrinter<'module> {
    pub fn new(module: &'module FormatModule) -> TreePrinter<'module> {
        let flags = Flags {
            collapse_mapped_values: true,
            omit_implied_values: true,
            tables_for_record_sequences: true,
            pretty_ascii_strings: true,
            pretty_utf8_strings: true,
            hide_double_underscore_fields: true,
            show_redundant_formats: false,
            summarize_boolean_record_set_fields: true,
        };
        TreePrinter {
            gutter: Vec::new(),
            preview_len: Some(10),
            flags,
            module,
        }
    }

    fn compile_parsed_permit_err(&mut self, value: &Option<Box<ParsedValue>>) -> Fragment {
        match value {
            Some(v) => Fragment::string("(FALLBACK)").join_with_wsp(self.compile_parsed_value(v)),
            None => fragment_permit_err_none(),
        }
    }

    fn compile_permit_err(&mut self, err: Option<&Box<Value>>) -> Fragment {
        match err {
            None => fragment_permit_err_none(),
            Some(v) => Fragment::string("(FALLBACK)").join_with_wsp(self.compile_value(v)),
        }
    }

    /// Generate the proper display-form for a `ParsedValue`, using its original `Format` as a guideline.
    // TODO - review the naming conventions for this method and the other `loc_decoder` method-variants
    pub fn compile_decoded_parsedvalue(&mut self, value: &ParsedValue, fmt: &Format) -> Fragment {
        let mut frag = Fragment::Empty;
        match fmt {
            Format::Phantom(_) => {
                if !matches!(
                    value,
                    ParsedValue::Flat(Parsed {
                        inner: Value::PhantomData,
                        ..
                    })
                ) {
                    log::error!("expected Flat(PhantomData), found {value:?}");
                }

                // REVIEW - we used to panic here and it never came up, so we should probably test this a bit more thoroughly
                self.compile_parsed_value(value)
            }
            Format::ItemVar(level, _args, _views) => {
                self.compile_decoded_parsedvalue(value, self.module.get_format(*level))
            }
            Format::RecVar(_) => unreachable!(
                "Format::RecVar is rewritten to ItemVar at batch registration; never appears in a stored Format"
            ),
            Format::FailWith(_) => panic!("uninhabited format (value={value:?}"),
            Format::EndOfInput | Format::SkipRemainder => self.compile_parsed_value(value),
            Format::Align(_) => self.compile_parsed_value(value),
            Format::Byte(_) => self.compile_parsed_value(value),
            // NOTE : Pos self-documents its position so we don't really need to annotate that...
            Format::Pos => self.compile_value(value.into_cow_value().as_ref()),
            Format::DecodeBytes(_bytes, format) => self.compile_decoded_parsedvalue(value, format),
            Format::ParseFromView(_view, format) => self.compile_decoded_parsedvalue(value, format),
            Format::Variant(label, format) => match value {
                ParsedValue::Variant(label2, value) => {
                    if label == label2 {
                        self.compile_parsed_variant(label, value, Some(format))
                    } else {
                        panic!("expected variant label {label}, found {label2}");
                    }
                }
                _ => panic!("expected variant, found {value:?}"),
            },
            Format::Union(branches) | Format::UnionNondet(branches) => match value {
                ParsedValue::Branch(n, value) => {
                    let format = &branches[*n];
                    self.compile_decoded_parsedvalue(value, format)
                }
                _ => panic!("expected branch, found {value:?}"),
            },
            Format::Tuple(formats) => match value {
                ParsedValue::Tuple(parsed_tuple) => {
                    if self.flags.pretty_ascii_strings && self.are_all_ascii_formats(formats) {
                        Self::compile_parsed_ascii_seq(parsed_tuple)
                    } else {
                        self.compile_parsed_tuple(parsed_tuple, Some(formats))
                    }
                }
                _ => panic!("expected tuple, found {value:?}"),
            },
            Format::Sequence(formats) => match value {
                ParsedValue::Seq(parsed_seq) => {
                    if self.flags.pretty_ascii_strings && self.are_all_ascii_formats(formats) {
                        Self::compile_parsed_ascii_seq(parsed_seq)
                    } else {
                        self.compile_parsed_seq_formats(parsed_seq, Some(formats.as_slice()))
                    }
                }
                _ => panic!("expected sequence, found {value:?}"),
            },
            Format::Repeat(format)
            | Format::Repeat1(format)
            | Format::ForEach(_, _, format)
            | Format::RepeatCount(_, format)
            | Format::RepeatBetween(_, format)
            | Format::RepeatUntilLast(_, format)
            | Format::RepeatUntilSeq(_, format) => match value {
                ParsedValue::Seq(values) => {
                    if self.flags.tables_for_record_sequences
                        && self.try_as_record_with_atomic_fields(format).is_some()
                    {
                        self.compile_parsed_seq_records(values, format)
                    } else if self.flags.pretty_ascii_strings
                        && format.is_ascii_char_format(self.module)
                    {
                        Self::compile_parsed_ascii_seq(values)
                    } else {
                        self.compile_parsed_seq(values, Some(format))
                    }
                }
                _ => panic!("expected sequence, found {value:?}"),
            },
            Format::AccumUntil(.., format) => match value {
                ParsedValue::Tuple(values) => match values.get_inner().as_slice() {
                    [accum, vs] => {
                        let accum = self.compile_parsed_value(accum);
                        let vs = match vs {
                            ParsedValue::Seq(values) => {
                                if self.flags.tables_for_record_sequences
                                    && self.try_as_record_with_atomic_fields(format).is_some()
                                {
                                    self.compile_parsed_seq_records(values, format)
                                } else if self.flags.pretty_ascii_strings
                                    && format.is_ascii_char_format(self.module)
                                {
                                    Self::compile_parsed_ascii_seq(values)
                                } else {
                                    self.compile_parsed_seq(values, Some(format))
                                }
                            }
                            _ => panic!("expected sequence, found {vs:?}"),
                        };

                        // FIXME - this will probably break often, so adjust as necessary
                        self.compile_impromptu_pair(accum, vs)
                    }
                    _ => panic!("expected 2-tuple, found {values:#?}"),
                },
                _ => panic!("expected sequence, found {value:?}"),
            },
            Format::Maybe(_, format) => match value {
                ParsedValue::Option(opt_val) => match opt_val {
                    Some(val) => self.compile_parsed_variant("some", val, Some(format)),
                    None => self.compile_parsed_variant(
                        "none",
                        &ParsedValue::from_evaluated(Value::UNIT),
                        Some(&Format::EMPTY),
                    ),
                },
                _ => panic!("expected Option, found {value:?}"),
            },
            Format::LiftedOption(fmt) => match value {
                ParsedValue::Option(opt_val) => match (fmt, opt_val) {
                    (None, None) => Fragment::string("none"),
                    (Some(fmt), Some(val)) => self.compile_parsed_variant("some", val, Some(fmt)),
                    (Some(_), None) => panic!("expected Some, found None"),
                    (None, Some(_)) => panic!("expected None, found {opt_val:?}"),
                },
                _ => panic!("expected Option, found {value:?}"),
            },
            Format::Peek(format) => self.compile_decoded_parsedvalue(value, format),
            // (count, value), shown as a tuple whose count is displayed as a `Pos` would be
            Format::SkipTo(format) => match value {
                ParsedValue::Tuple(parsed_tuple) => {
                    let formats = [Format::Pos, (**format).clone()];
                    self.compile_parsed_tuple(parsed_tuple, Some(&formats))
                }
                _ => panic!("expected (count, value) tuple, found {value:?}"),
            },
            Format::PeekNot(_format) => self.compile_parsed_value(value),
            Format::Slice(_, format) => self.compile_decoded_parsedvalue(value, format),
            Format::Bits(format) => self.compile_decoded_parsedvalue(value, format),
            Format::WithRelativeOffset(_, _, format) => {
                self.compile_decoded_parsedvalue(value, format)
            }
            Format::Map(format, _expr) => {
                if self.flags.collapse_mapped_values {
                    self.compile_parsed_value(value)
                } else {
                    match value {
                        ParsedValue::Mapped(orig, _value) => {
                            self.compile_decoded_parsedvalue(orig, format)
                        }
                        _ => panic!("expected mapped value, found {value:?}"),
                    }
                }
            }
            Format::Where(format, _expr) => self.compile_decoded_parsedvalue(value, format),
            Format::Compute(_expr) => self.compile_parsed_value(value),
            Format::Let(_name, _expr, format) => self.compile_decoded_parsedvalue(value, format),
            Format::LetView(_name, format) => self.compile_decoded_parsedvalue(value, format),
            Format::Match(_head, branches) => match value {
                ParsedValue::Branch(index, value) => {
                    let (_pattern, format) = &branches[*index];
                    frag.append(self.compile_decoded_parsedvalue(value, format));
                    frag
                }
                _ => panic!("expected branch, found {value:?}"),
            },
            Format::Dynamic(_name, _dynformat, format) => {
                self.compile_decoded_parsedvalue(value, format)
            }
            Format::Apply(_) => self.compile_parsed_value(value),
            Format::LetFormat(_f0, _name, f) => self.compile_decoded_parsedvalue(value, f),
            Format::MonadSeq(_f0, f) => self.compile_decoded_parsedvalue(value, f),
            Format::Hint(StyleHint::AsciiStr, str_format) => {
                if self.flags.pretty_ascii_strings {
                    Self::compile_parsed_ascii_string(value)
                } else {
                    self.compile_decoded_parsedvalue(value, str_format)
                }
            }
            Format::Hint(StyleHint::AsciiChar, char_format) => {
                if self.flags.pretty_ascii_strings {
                    frag.append(Fragment::Char('\''));
                    frag.append(Self::compile_parsed_ascii_char(value));
                    frag.append(Fragment::Char('\''));
                    frag
                } else {
                    self.compile_decoded_parsedvalue(value, char_format)
                }
            }
            Format::Hint(StyleHint::UTF8Str, str_format) => {
                if self.flags.pretty_utf8_strings {
                    Self::compile_parsed_string(value)
                } else {
                    self.compile_decoded_parsedvalue(value, str_format)
                }
            }
            Format::Hint(_hint, f) => self.compile_decoded_parsedvalue(value, f),
            Format::Permit(f, _e) => match value {
                ParsedValue::Permit(res) => match res {
                    Ok(v) => self.compile_decoded_parsedvalue(v, f),
                    Err(e) => self.compile_parsed_permit_err(e),
                },
                _ => panic!("expected Value::Permit, found {value:?}"),
            },
            #[cfg(feature = "format_enforce")]
            Format::Enforce(f) => self.compile_parsed_decoded_value(value, f),
            // REVIEW[epic=view-format] - is this correct?
            Format::WithView(_ident, _vf) => self.compile_parsed_value(value),
        }
    }

    /// Generates a pretty-printed `Fragment` representing a decoded value, using the original `Format`
    /// as a guide.
    pub fn compile_decoded_value(&mut self, value: &Value, fmt: &Format) -> Fragment {
        let mut frag = Fragment::Empty;
        match fmt {
            Format::Phantom(_) => {
                if !matches!(value, Value::PhantomData) {
                    log::error!("expected PhantomData, found {value:?}");
                }
                // REVIEW - we used to panic here, so we ought to make sure things work properly with this change in place
                self.compile_value(value)
            }
            Format::ItemVar(level, _args, _views) => {
                self.compile_decoded_value(value, self.module.get_format(*level))
            }
            Format::RecVar(_) => unreachable!(
                "Format::RecVar is rewritten to ItemVar at batch registration; never appears in a stored Format"
            ),
            Format::DecodeBytes(_bytes, f) => self.compile_decoded_value(value, f),
            Format::ParseFromView(_view, f) => self.compile_decoded_value(value, f),
            Format::FailWith(_) => panic!("uninhabited format (value={value}"),
            Format::SkipRemainder | Format::EndOfInput => self.compile_value(value),
            Format::Align(_) => self.compile_value(value),
            Format::Byte(_) => self.compile_value(value),
            Format::Pos => self.compile_value(value),
            Format::Variant(label, format) => match value {
                Value::Variant(label2, value) => {
                    if label == label2 {
                        self.compile_variant(label, value, Some(format))
                    } else {
                        panic!("expected variant label {label}, found {label2}");
                    }
                }
                _ => panic!("expected variant, found {value}"),
            },
            Format::Union(branches) | Format::UnionNondet(branches) => match value {
                Value::Branch(n, value) => {
                    let format = &branches[*n];
                    self.compile_decoded_value(value, format)
                }
                _ => panic!("expected branch, found {value}"),
            },
            Format::Tuple(formats) => match value {
                Value::Tuple(values) => {
                    if self.flags.pretty_ascii_strings && self.are_all_ascii_formats(formats) {
                        Self::compile_ascii_seq(values)
                    } else {
                        self.compile_tuple(values, Some(formats))
                    }
                }
                _ => panic!("expected tuple, found {value}"),
            },
            Format::Sequence(formats) => match value {
                Value::Seq(values) => {
                    if self.flags.pretty_ascii_strings && self.are_all_ascii_formats(formats) {
                        Self::compile_ascii_seq(values)
                    } else {
                        self.compile_seq_formats(values, Some(formats.as_slice()))
                    }
                }
                _ => panic!("expected sequence, found {value}"),
            },
            Format::LiftedOption(fmt) => match value {
                Value::Option(opt_val) => match (fmt, opt_val) {
                    (None, None) => Fragment::string("none"),
                    (Some(fmt), Some(val)) => self.compile_variant("some", val, Some(fmt)),
                    (Some(_), None) => panic!("expected Some, found None"),
                    (None, Some(_)) => panic!("expected None, found {opt_val:?}"),
                },
                _ => panic!("expected Option, found {value:?}"),
            },
            Format::Hint(StyleHint::Record { .. }, ..) => match value {
                Value::Record(value_fields) => {
                    let record_format = fmt.to_record_format();
                    self.compile_record(value_fields, Some(&record_format))
                }
                _ => panic!("expected record, found {value}"),
            },
            Format::Hint(StyleHint::AsciiStr, str_format) => {
                if self.flags.pretty_ascii_strings {
                    Self::compile_ascii_string(value)
                } else {
                    self.compile_decoded_value(value, str_format)
                }
            }
            Format::Hint(StyleHint::AsciiChar, char_format) => {
                if self.flags.pretty_ascii_strings {
                    Self::compile_ascii_char(value)
                } else {
                    self.compile_decoded_value(value, char_format)
                }
            }
            Format::Hint(StyleHint::UTF8Str, str_format) => {
                if self.flags.pretty_utf8_strings {
                    Self::compile_string(value)
                } else {
                    self.compile_decoded_value(value, str_format)
                }
            }
            Format::Hint(StyleHint::Common(CommonOp::EndianParse(..)), inner) => {
                // REVIEW - do we want to modify the output based on the hint?
                self.compile_decoded_value(value, inner)
            }
            Format::Permit(format, _) => match value {
                Value::Permit(res) => match res {
                    Ok(ok) => self.compile_decoded_value(ok, format),
                    Err(err) => self.compile_permit_err(err.as_ref()),
                },
                _ => panic!("expected Value::Permit, found {value}"),
            },
            #[cfg(feature = "format_enforce")]
            Format::Enforce(format) => self.compile_decoded_value(value, format),
            Format::Repeat(format)
            | Format::Repeat1(format)
            | Format::ForEach(_, _, format)
            | Format::RepeatCount(_, format)
            | Format::RepeatBetween(_, format)
            | Format::RepeatUntilLast(_, format)
            | Format::RepeatUntilSeq(_, format) => match value {
                Value::Seq(values) => {
                    if self.flags.tables_for_record_sequences
                        && self.try_as_record_with_atomic_fields(format).is_some()
                    {
                        self.compile_seq_records(values, format)
                    } else if self.flags.pretty_ascii_strings
                        && format.is_ascii_char_format(self.module)
                    {
                        Self::compile_ascii_seq(values)
                    } else {
                        self.compile_seq(values, Some(format))
                    }
                }
                _ => panic!("expected sequence, found {value}"),
            },
            Format::AccumUntil(.., format) => match value {
                Value::Tuple(values) => match &values[..] {
                    [accum, seq] => {
                        let accum = self.compile_value(accum);
                        let seq = match seq {
                            Value::Seq(values) => {
                                if self.flags.tables_for_record_sequences
                                    && self.try_as_record_with_atomic_fields(format).is_some()
                                {
                                    self.compile_seq_records(values, format)
                                } else if self.flags.pretty_ascii_strings
                                    && format.is_ascii_char_format(self.module)
                                {
                                    Self::compile_ascii_seq(values)
                                } else {
                                    self.compile_seq(values, Some(format))
                                }
                            }
                            _ => panic!("expected sequence, found {seq}"),
                        };
                        // FIXME - this may be easily-broken formatting and need some tweaking
                        frag.append(accum);
                        frag.append(Fragment::string(", "));
                        frag.append(seq);
                        frag.delimit(Fragment::Char('('), Fragment::Char(')'))
                    }
                    _ => panic!("expected 2-tuple, found {values:#?}"),
                },
                _ => panic!("expected tuple, found {value}"),
            },
            Format::Maybe(_, inner) => match value {
                Value::Option(opt_val) => match opt_val {
                    Some(val) => self.compile_variant("some", val, Some(inner)),
                    None => self.compile_variant("none", &Value::UNIT, Some(&Format::EMPTY)),
                },
                _ => panic!("expected Option, found {value}"),
            },
            Format::Peek(format) => self.compile_decoded_value(value, format),
            // (count, value), shown as a tuple whose count is displayed as a `Pos` would be
            Format::SkipTo(format) => match value {
                Value::Tuple(values) => {
                    let formats = [Format::Pos, (**format).clone()];
                    self.compile_tuple(values, Some(&formats))
                }
                _ => panic!("expected (count, value) tuple, found {value}"),
            },
            Format::PeekNot(_format) => self.compile_value(value),
            Format::Slice(_, format) => self.compile_decoded_value(value, format),
            Format::Bits(format) => self.compile_decoded_value(value, format),
            Format::WithRelativeOffset(_base_addr, _offset, format) => {
                self.compile_decoded_value(value, format)
            }
            Format::Map(format, _expr) => {
                if self.flags.collapse_mapped_values {
                    self.compile_value(value)
                } else {
                    match value {
                        Value::Mapped(orig, _value) => self.compile_decoded_value(orig, format),
                        _ => panic!("expected mapped value, found {value}"),
                    }
                }
            }
            Format::Where(format, _expr) => self.compile_decoded_value(value, format),
            Format::Compute(_expr) => self.compile_value(value),
            Format::Let(_name, _expr, format) => self.compile_decoded_value(value, format),
            Format::LetView(_name, format) => self.compile_decoded_value(value, format),
            Format::Match(_head, branches) => match value {
                Value::Branch(index, value) => {
                    let (_pattern, format) = &branches[*index];
                    frag.append(self.compile_decoded_value(value, format));
                    frag
                }
                _ => panic!("expected branch, found {value}"),
            },
            Format::Dynamic(_name, _dynformat, format) => self.compile_decoded_value(value, format),
            Format::Apply(_) => self.compile_value(value),
            Format::LetFormat(.., f) | Format::MonadSeq(_, f) => {
                self.compile_decoded_value(value, f)
            }
            // REVIEW[epic=view-format] - is this correct?
            Format::WithView(_ident, _vf) => self.compile_value(value),
        }
    }

    fn are_all_ascii_formats(&self, formats: &[Format]) -> bool {
        !formats.is_empty() && formats.iter().all(|f| f.is_ascii_char_format(self.module))
    }
    pub fn compile_value(&mut self, value: &Value) -> Fragment {
        match value {
            Value::Bool(true) => Fragment::string("true"),
            Value::Bool(false) => Fragment::string("false"),
            Value::U8(i) => Fragment::DisplayAtom(Rc::new(*i)),
            Value::U16(i) => Fragment::DisplayAtom(Rc::new(*i)),
            Value::U32(i) => Fragment::DisplayAtom(Rc::new(*i)),
            Value::U64(i) => Fragment::DisplayAtom(Rc::new(*i)),
            Value::Numeric(n) => Fragment::DisplayAtom(n.clone()),
            Value::Char(c) => Fragment::DebugAtom(Rc::new(*c)),
            Value::View { offset } => Fragment::string(format!("VIEW[+{offset}]")),
            Value::Tuple(vals) => self.compile_tuple(vals, None),
            Value::Seq(vals) => self.compile_seq(vals, None),
            Value::EnumFromTo(range, tag) => Fragment::intervene(
                Fragment::DisplayAtom(Rc::new(range.start)),
                Fragment::string(".."),
                Fragment::DisplayAtom(Rc::new(range.end))
                    .cat(Fragment::string(tag.to_static_str())),
            )
            .delimit(Fragment::Char('['), Fragment::Char(']')),
            Value::Record(fields) => self.compile_record(fields, None),
            Value::Variant(label, value) => self.compile_variant(label, value, None),
            Value::Mapped(orig, value) => {
                if self.flags.collapse_mapped_values {
                    self.compile_value(value)
                } else {
                    self.compile_value(orig)
                }
            }
            Value::Branch(_n, value) => self.compile_value(value),
            Value::Option(None) => Fragment::string("none"),
            Value::Option(Some(value)) => self.compile_variant("some", value, None),
            Value::PhantomData => {
                Fragment::string("PhantomData<_>").delimit(Fragment::Char('<'), Fragment::Char('>'))
            }
            // NOTE - defaulting to the Display implementation on Value to keep presentation consistent
            Value::Permit(..) => Fragment::string(format!("{value}")),
        }
    }

    fn extract_string_field<'a, T>(fields: &'a [Field<T>]) -> Option<&'a T> {
        fields
            .iter()
            .find_map(|(label, value)| (label == "string").then_some(value))
    }

    pub fn compile_parsed_string(value: &ParsedValue) -> Fragment {
        let vs = match value.coerce_mapped_value() {
            ParsedValue::Record(fields) => {
                match Self::extract_string_field(fields.inner.as_slice())
                    .unwrap_or_else(|| unreachable!("no string field"))
                {
                    ParsedValue::Seq(vs) => vs,
                    v => panic!("expected sequence (parsed-)value, found {v:?}"),
                }
            }
            ParsedValue::Seq(vs) => vs,
            v => panic!("expected record or sequence, found {v:?}"),
        };
        Self::compile_parsed_char_seq(vs)
    }

    pub fn compile_string(value: &Value) -> Fragment {
        let vs = match value.coerce_mapped_value().into_inner() {
            Value::Record(fields) => {
                match Self::extract_string_field(fields)
                    .unwrap_or_else(|| unreachable!("no string field"))
                {
                    Value::Seq(vs) => vs,
                    v => panic!("expected sequence value, found {v}"),
                }
            }
            Value::Seq(vs) => vs,
            v => panic!("expected record or sequence, found {v}"),
        };
        Self::compile_char_seq(vs)
    }

    pub fn compile_parsed_ascii_string(value: &ParsedValue) -> Fragment {
        let vs = match value.coerce_mapped_value() {
            ParsedValue::Record(fields) => {
                match Self::extract_string_field(fields.get_inner())
                    .unwrap_or_else(|| unreachable!("no string field"))
                {
                    ParsedValue::Seq(vs) => vs,
                    v => panic!("expected sequence value, found {v:?}"),
                }
            }
            ParsedValue::Seq(vs) => vs,
            _ => panic!("expected record value, found {value:?}"),
        };
        Self::compile_parsed_ascii_seq(vs)
    }

    pub fn compile_ascii_string(value: &Value) -> Fragment {
        let vs = match value.coerce_mapped_value().into_inner() {
            Value::Record(fields) => {
                match Self::extract_string_field(fields)
                    .unwrap_or_else(|| unreachable!("no string field"))
                {
                    Value::Seq(vs) => vs,
                    v => panic!("expected sequence value, found {v}"),
                }
            }
            Value::Seq(vs) => vs,
            _ => panic!("expected record value, found {value}"),
        };
        Self::compile_ascii_seq(vs)
    }

    fn compile_parsed_char_seq(vals: &Parsed<SeqKind<ParsedValue>>) -> Fragment {
        let mut frag = Fragment::new();
        frag.append(Fragment::Char('"'));
        for v in vals.inner.iter() {
            frag.append(Self::compile_parsed_char(v));
        }
        frag.append(Fragment::Char('"'));
        Self::compile_with_location(frag.group(), vals.loc)
    }

    fn compile_char_seq<'a, S>(vals: &'a S) -> Fragment
    where
        S: Clone,
        &'a S: IntoIterator<Item = &'a Value>,
    {
        let mut frag = Fragment::new();
        frag.append(Fragment::Char('"'));
        for v in vals {
            frag.append(Self::compile_char(v));
        }
        frag.append(Fragment::Char('"'));
        frag.group()
    }

    fn compile_parsed_ascii_seq<'a, S>(vals: &'a Parsed<S>) -> Fragment
    where
        &'a S: IntoIterator<Item = &'a ParsedValue>,
        S: Clone,
    {
        let mut frag = Fragment::new();
        frag.append(Fragment::Char('"'));
        for v in &vals.inner {
            frag.append(Self::compile_parsed_ascii_char(v));
        }
        frag.append(Fragment::Char('"'));
        Self::compile_with_location(frag.group(), vals.loc)
    }

    fn compile_ascii_seq<'a, S>(vals: &'a S) -> Fragment
    where
        S: Clone,
        &'a S: IntoIterator<Item = &'a Value>,
    {
        let mut frag = Fragment::new();
        frag.append(Fragment::Char('"'));
        for v in vals {
            frag.append(Self::compile_ascii_char(v));
        }
        frag.append(Fragment::Char('"'));
        frag.group()
    }

    fn compile_parsed_char(v: &ParsedValue) -> Fragment {
        let c = match v.coerce_mapped_value() {
            ParsedValue::Flat(Parsed { inner, .. }) => match inner {
                Value::U8(b) => *b as char,
                Value::Char(c) => *c,
                _v => panic!("expected U8 or Char value, found {_v:?}"),
            },
            _other => panic!("expected Flat (parsed-)value, found {_other:?}"),
        };
        match c {
            '\x00'..='\x7f' => Fragment::String(c.escape_debug().collect::<String>().into()),
            _ => Fragment::Char(c),
        }
    }

    fn compile_char(v: &Value) -> Fragment {
        let c = match v.coerce_mapped_value().into_inner() {
            Value::U8(b) => *b as char,
            Value::Char(c) => *c,
            _ => panic!("expected U8 or Char value, found {v}"),
        };
        match c {
            '\x00'..='\x7f' => Fragment::String(c.escape_debug().collect::<String>().into()),
            _ => Fragment::Char(c),
        }
    }

    fn compile_parsed_ascii_char(v: &ParsedValue) -> Fragment {
        let (_loc, b) = match v.coerce_mapped_value() {
            ParsedValue::Flat(Parsed {
                loc,
                inner: Value::U8(b),
            }) => (*loc, *b),
            _ => panic!("expected U8 value, found {v:?}"),
        };

        // NOTE - ignoring location because ascii strings are printed inline and we can't clutter them
        match b {
            0x00 => Fragment::String("\\0".into()),
            0x09 => Fragment::String("\\t".into()),
            0x0A => Fragment::String("\\n".into()),
            0x0D => Fragment::String("\\r".into()),
            32..=127 => Fragment::Char(b as char),
            _ => Fragment::String(format!("\\x{b:02X}").into()),
        }
    }

    fn compile_ascii_char(v: &Value) -> Fragment {
        let b = match v.coerce_mapped_value().into_inner() {
            Value::U8(b) => *b,
            _ => panic!("expected U8 value, found {v}"),
        };
        match b {
            0x00 => Fragment::String("\\0".into()),
            0x09 => Fragment::String("\\t".into()),
            0x0A => Fragment::String("\\n".into()),
            0x0D => Fragment::String("\\r".into()),
            32..=127 => Fragment::Char(b as char),
            _ => Fragment::String(format!("\\x{b:02X}").into()),
        }
    }

    fn compile_tuple(&mut self, vals: &[Value], formats: Option<&[Format]>) -> Fragment {
        if vals.is_empty() {
            Fragment::String("()".into())
        } else {
            let mut frag = Fragment::new();
            let last_index = vals.len() - 1;
            for index in 0..last_index {
                frag.append(self.compile_field_value_continue(
                    index,
                    &vals[index],
                    formats.map(|fs| &fs[index]),
                    true,
                ));
            }
            frag.append(self.compile_field_value_last(
                last_index,
                &vals[last_index],
                formats.map(|fs| &fs[last_index]),
                true,
            ));
            frag
        }
    }

    fn compile_seq_formats(
        &mut self,
        vals: &SeqKind<Value>,
        formats: Option<&[Format]>,
    ) -> Fragment {
        if vals.is_empty() {
            Fragment::String("[]".into())
        } else {
            let mut frag = Fragment::new();
            let last_index = vals.len() - 1;
            let (upper_bound, any_skipped) = match self.preview_len {
                Some(preview_len) if vals.len() > preview_len => {
                    (preview_len, preview_len != last_index)
                }
                Some(_) | None => (last_index, false),
            };
            for index in 0..upper_bound {
                let val = &vals[index];
                let format = formats.map(|fs| &fs[index]);
                frag.append(self.compile_field_value_continue(index, val, format, false));
            }
            if any_skipped {
                frag.append(self.compile_field_skipped());
            }
            let format = formats.map(|fs| &fs[last_index]);
            frag.append(self.compile_field_value_last(
                last_index,
                &vals[last_index],
                format,
                false,
            ));
            frag
        }
    }

    fn compile_parsed_tuple(
        &mut self,
        vals: &Parsed<Vec<ParsedValue>>,
        formats: Option<&[Format]>,
    ) -> Fragment {
        let Parsed { inner, .. } = vals;
        let frag_value = if inner.is_empty() {
            Fragment::String("()".into())
        } else {
            let mut frag = Fragment::new();
            let last_index = inner.len() - 1;
            for index in 0..last_index {
                frag.append(self.compile_parsed_field_value_continue(
                    index,
                    &inner[index],
                    formats.map(|fs| &fs[index]),
                    true,
                ));
            }
            frag.append(self.compile_parsed_field_value_last(
                last_index,
                &inner[last_index],
                formats.map(|fs| &fs[last_index]),
                true,
            ));
            frag
        };
        frag_value
    }

    fn compile_parsed_seq(
        &mut self,
        vals: &Parsed<SeqKind<ParsedValue>>,
        format: Option<&Format>,
    ) -> Fragment {
        let Parsed { inner, .. } = vals;
        if inner.is_empty() {
            Fragment::String("[]".into())
        } else {
            let mut frag = Fragment::new();
            let last_index = inner.len() - 1;
            let (upper_bound, any_skipped) = match self.preview_len {
                Some(preview_len) if inner.len() > preview_len => {
                    (preview_len, preview_len != last_index)
                }
                Some(_) | None => (last_index, false),
            };
            for ix in 0..upper_bound {
                let val = &inner[ix];
                frag.append(self.compile_parsed_field_value_continue(ix, val, format, false));
            }
            if any_skipped {
                frag.append(self.compile_field_skipped());
            }
            frag.append(self.compile_parsed_field_value_last(
                last_index,
                &inner[last_index],
                format,
                false,
            ));
            frag
        }
    }

    fn compile_parsed_seq_formats(
        &mut self,
        vals: &Parsed<SeqKind<ParsedValue>>,
        formats: Option<&[Format]>,
    ) -> Fragment {
        let Parsed { inner, .. } = vals;
        if inner.is_empty() {
            Fragment::String("[]".into())
        } else {
            let mut frag = Fragment::new();
            let last_index = inner.len() - 1;
            let (upper_bound, any_skipped) = match self.preview_len {
                Some(preview_len) if inner.len() > preview_len => {
                    (preview_len, preview_len != last_index)
                }
                Some(_) | None => (last_index, false),
            };
            for ix in 0..upper_bound {
                let val = &inner[ix];
                let format = formats.map(|fs| &fs[ix]);
                frag.append(self.compile_parsed_field_value_continue(ix, val, format, false));
            }
            if any_skipped {
                frag.append(self.compile_field_skipped());
            }
            let format = formats.map(|fs| &fs[last_index]);
            frag.append(self.compile_parsed_field_value_last(
                last_index,
                &inner[last_index],
                format,
                false,
            ));
            frag
        }
    }

    fn compile_seq(&mut self, vals: &SeqKind<Value>, format: Option<&Format>) -> Fragment {
        if vals.is_empty() {
            Fragment::String("[]".into())
        } else {
            let mut frag = Fragment::new();
            let last_index = vals.len() - 1;
            let (upper_bound, any_skipped) = match self.preview_len {
                Some(preview_len) if vals.len() > preview_len => {
                    (preview_len, preview_len != last_index)
                }
                Some(_) | None => (last_index, false),
            };
            for index in 0..upper_bound {
                let val = &vals[index];
                frag.append(self.compile_field_value_continue(index, val, format, false));
            }
            if any_skipped {
                frag.append(self.compile_field_skipped());
            }
            frag.append(self.compile_field_value_last(
                last_index,
                &vals[last_index],
                format,
                false,
            ));
            frag
        }
    }

    fn compile_parsed_seq_records(
        &mut self,
        vals: &Parsed<SeqKind<ParsedValue>>,
        format: &Format,
    ) -> Fragment {
        let fields = self.try_as_record_with_atomic_fields(format).unwrap();
        let mut cols = Vec::new();
        let mut header = Vec::new();
        for (label, _) in fields.into_iter() {
            cols.push(label.len());
            header.push(label.clone());
        }
        let mut rows = Vec::new();
        let mut locs = Vec::new();
        for v in vals.inner.iter() {
            let mut row = Vec::new();
            if let ParsedValue::Record(Parsed { loc, inner: fields }) = v {
                for (i, (_l, v)) in fields.iter().enumerate() {
                    let cell = atomic_value_to_string(&v.clone_into_value());
                    cols[i] = std::cmp::max(cols[i], cell.len());
                    row.push(cell);
                    locs.push(*loc);
                }
            } else {
                panic!("expected record value: {v:?}");
            }
            rows.push(row);
        }
        self.compile_parsed_table(&cols, &header, &rows, &locs)
    }

    fn compile_seq_records<'a, S>(&mut self, vals: &'a S, format: &Format) -> Fragment
    where
        S: Clone,
        &'a S: IntoIterator<Item = &'a Value>,
    {
        let fields = self.try_as_record_with_atomic_fields(format).unwrap();
        let mut cols = Vec::new();
        let mut header = Vec::new();
        for (label, _) in fields.into_iter() {
            cols.push(label.len());
            header.push(label.clone());
        }
        let mut rows = Vec::new();
        for v in vals {
            let mut row = Vec::new();
            if let Value::Record(fields) = v {
                for (i, (_l, v)) in fields.iter().enumerate() {
                    let cell = atomic_value_to_string(v);
                    cols[i] = std::cmp::max(cols[i], cell.len());
                    row.push(cell);
                }
            } else {
                panic!("expected record value: {v}");
            }
            rows.push(row);
        }
        self.compile_table(&cols, &header, &rows)
    }

    fn compile_parsed_table(
        &mut self,
        cols: &[usize],
        header: &[Label],
        rows: &[Vec<String>],
        locs: &[ParseLoc],
    ) -> Fragment {
        let mut frags = FragmentBuilder::new();
        let frag = frags.active_mut();
        frag.append(self.compile_gutter());
        frag.append(Fragment::Symbol(Symbol::Elbow));
        for (i, th) in header.iter().enumerate() {
            frag.append(Fragment::String(
                format!(" {:>width$}", th, width = cols[i]).into(),
            ));
        }
        frag.enclose().append_break();
        let mut frag = frags.renew();
        self.gutter.push(Column::Space);
        for (tr, loc) in Iterator::zip(rows.iter(), locs.iter()) {
            frag.append(self.compile_gutter());
            for (i, td) in tr.iter().enumerate() {
                frag.append(Fragment::String(
                    format!(" {:>width$}", td, width = cols[i]).into(),
                ));
            }
            frag.enclose()
                .append(Fragment::string(" \t"))
                .append(
                    Self::compile_location(*loc).delimit(Fragment::Char('['), Fragment::Char(']')),
                )
                .append_break();
            frag = frags.renew();
        }
        self.gutter.pop();
        frags.finalize()
    }

    fn compile_table(
        &mut self,
        cols: &[usize],
        header: &[Label],
        rows: &[Vec<String>],
    ) -> Fragment {
        let mut frags = FragmentBuilder::new();
        let frag = frags.active_mut();
        frag.append(self.compile_gutter());
        frag.append(Fragment::Symbol(Symbol::Elbow));
        for (i, th) in header.iter().enumerate() {
            frag.append(Fragment::String(
                format!(" {:>width$}", th, width = cols[i]).into(),
            ));
        }
        frag.enclose().append_break();
        let mut frag = frags.renew();
        self.gutter.push(Column::Space);
        for tr in rows {
            frag.append(self.compile_gutter());
            for (i, td) in tr.iter().enumerate() {
                frag.append(Fragment::String(
                    format!(" {:>width$}", td, width = cols[i]).into(),
                ));
            }
            frag.enclose().append_break();
            frag = frags.renew();
        }
        self.gutter.pop();
        frags.finalize()
    }

    fn compile_parsed_record(
        &mut self,
        p_value_fields: &Parsed<Vec<FieldPValue>>,
        format_fields: Option<&RecordFormat<'_>>,
    ) -> Fragment {
        let Parsed {
            inner: value_fields,
            ..
        } = p_value_fields;
        let mut value_fields_keep = Vec::new();

        let v_fields = if self.flags.hide_double_underscore_fields
            && value_fields.iter().any(|(lab, _)| lab.starts_with("__"))
        {
            value_fields_keep.extend(
                value_fields
                    .iter()
                    .filter(|(lab, _)| !lab.starts_with("__"))
                    .cloned(),
            );
            value_fields_keep.as_slice()
        } else {
            value_fields
        };

        if v_fields.is_empty() {
            Fragment::String("{}".into())
        } else if v_fields.iter().all(|(_, v)| v.is_boolean())
            && self.flags.summarize_boolean_record_set_fields
        {
            self.compile_parsed_bool_flags(v_fields)
        } else {
            let mut frag = Fragment::new();
            let last_index = v_fields.len() - 1;
            for (label, value) in v_fields[..last_index].iter() {
                let format = format_fields
                    .and_then(|fs| fs.lookup_value_field(label))
                    .map(|(f, _)| f);
                frag.append(self.compile_parsed_field_value_continue(label, value, format, true));
            }
            let (label, value) = &v_fields[last_index];
            let format = format_fields
                .and_then(|fs| fs.lookup_value_field(label))
                .map(|(f, _)| f);
            frag.append(self.compile_parsed_field_value_last(label, value, format, true));
            frag
        }
    }

    fn compile_parsed_bool_flags(&self, value_fields: &[FieldPValue]) -> Fragment {
        let mut set_fields = Vec::with_capacity(value_fields.len());

        for (label, value) in value_fields {
            if value.coerce_mapped_value().into_cow_value().unwrap_bool() {
                set_fields.push(Fragment::String(label.clone()));
            }
        }
        Fragment::string("bool-flags").cat(
            Fragment::seq(set_fields, Some(Fragment::Char('|')))
                .delimit(Fragment::Char('['), Fragment::Char(']')),
        )
    }

    fn compile_record(
        &mut self,
        value_fields: &[FieldValue],
        format_spine: Option<&RecordFormat<'_>>,
    ) -> Fragment {
        let mut value_fields_keep = Vec::new();

        let v_fields = if self.flags.hide_double_underscore_fields
            && value_fields.iter().any(|(lab, _)| lab.starts_with("__"))
        {
            value_fields_keep.extend(
                value_fields
                    .iter()
                    .filter(|(lab, _)| !lab.starts_with("__"))
                    .cloned(),
            );
            value_fields_keep.as_slice()
        } else {
            value_fields
        };

        if v_fields.is_empty() {
            Fragment::String("{}".into())
        } else if v_fields.iter().all(|(_, v)| v.is_boolean())
            && self.flags.summarize_boolean_record_set_fields
        {
            self.compile_bool_flags(v_fields)
        } else {
            let mut frag = Fragment::new();
            let last_index = v_fields.len() - 1;
            for (label, value) in v_fields[..last_index].iter() {
                let format = format_spine
                    .and_then(|fs| fs.lookup_value_field(label))
                    .map(|(f, _)| f);
                frag.append(self.compile_field_value_continue(label, value, format, true));
            }
            let (label, value) = &v_fields[last_index];
            let format = format_spine
                .and_then(|fs| fs.lookup_value_field(label))
                .map(|(f, _)| f);
            frag.append(self.compile_field_value_last(label, value, format, true));
            frag
        }
    }

    fn compile_bool_flags(&self, value_fields: &[FieldValue]) -> Fragment {
        let mut set_fields = Vec::with_capacity(value_fields.len());

        for (label, value) in value_fields {
            if value.coerce_mapped_value().unwrap_bool() {
                set_fields.push(Fragment::String(label.clone()));
            }
        }
        Fragment::string("bool-flags").cat(
            Fragment::seq(set_fields, Some(Fragment::Char('|')))
                .delimit(Fragment::Char('['), Fragment::Char(']')),
        )
    }

    fn compile_parsed_variant(
        &mut self,
        label: &str,
        value: &ParsedValue,
        format: Option<&Format>,
    ) -> Fragment {
        if self.flags.omit_implied_values
            && format.is_some_and(|format| self.is_implied_value_format(format))
        {
            Fragment::string(label.to_string())
        } else if self.is_atomic_parsed_value(value, format) {
            let mut frag = Fragment::new();
            frag.append(Fragment::String(format!("{{ {label} := ").into()));
            if let Some(format) = format {
                frag.append(self.compile_decoded_parsedvalue(value, format));
            } else {
                frag.append(self.compile_parsed_value(value));
            }
            frag.append(Fragment::String(" }".into()));
            frag.enclose();
            frag
        } else {
            self.compile_parsed_field_value_last(label, value, format, true)
        }
    }

    /// Compiles the display-fragment form of [`Value`]s parsed according to [`Format::Variant(label, format)`](crate::Format::Variant).
    ///
    /// `format`, if it is provided, is the inner format
    fn compile_variant(&mut self, label: &str, value: &Value, format: Option<&Format>) -> Fragment {
        if self.flags.omit_implied_values
            && format.is_some_and(|format| self.is_implied_value_format(format))
        {
            Fragment::string(label.to_string())
        } else if self.is_atomic_value(value, format) {
            let mut frag = Fragment::new();
            frag.append(Fragment::String(format!("{{ {label} := ").into()));
            if let Some(format) = format {
                frag.append(self.compile_decoded_value(value, format));
            } else {
                frag.append(self.compile_value(value));
            }
            frag.append(Fragment::String(" }".into()));
            frag.enclose();
            frag
        } else {
            self.compile_field_value_last(label, value, format, true)
        }
    }

    fn compile_gutter(&self) -> Fragment {
        let mut frags = FragmentBuilder::new();
        for column in &self.gutter {
            match column {
                Column::Branch => frags.push(Fragment::Symbol(Symbol::Pipe)),
                Column::Space => frags.push(Fragment::Symbol(Symbol::Vacuum)),
            }
        }
        frags.finalize()
    }

    /// Returns true if `format` is 'indirect'
    fn is_indirect_format(format: &Format) -> bool {
        matches!(
            format,
            // FIXME - determine whether any of the cases that are not explicitly listed below *ought* to be considered indirect
            Format::ItemVar(..) | Format::Dynamic(..) | Format::Apply(..)
        )
    }

    /// Alternate version of [`Self::compile_field_value_continue`] for the `loc_decoder`/`ParsedValue` path.
    // TODO: figure out if there is any way to reduce the code-duplication between this and [`Self::compile_field_value_continue`]
    fn compile_parsed_field_value_continue(
        &mut self,
        label: impl fmt::Display,
        value: &ParsedValue,
        format: Option<&Format>,
        format_needed: bool,
    ) -> Fragment {
        let mut frags = FragmentBuilder::new();
        frags.push(self.compile_gutter());
        frags.push(Fragment::cat(
            Fragment::Symbol(Symbol::Junction),
            Fragment::String(format!("{label}").into()),
        ));

        self.gutter.push(Column::Branch);
        let frag_value = self.compile_parsed_field_value(value, format);
        self.gutter.pop();

        if let Some(format) = format {
            if format_needed || self.should_interject_format(format, &frag_value) {
                frags.push(Fragment::String(" <- ".into()));
                frags.push(self.compile_format(format, Precedence::FORMAT_COMPOUND));
            }
        }
        // let tagged = Self::compile_with_location(frag_value, value.get_loc());
        frags.push(frag_value);
        frags.finalize().group()
    }

    /// Produces the per-field display of the value (with accompanying format hint) for any non-final field of a record-like format being displayed.
    ///
    /// When `format_needed` is set to `true`, the format will always be displayed if provided.
    ///
    /// Otherwise, the display of `format` may be selectively omitted according to the internal flags of `self` or on more complex pretty-printing heuristics.
    fn compile_field_value_continue(
        &mut self,
        label: impl fmt::Display,
        value: &Value,
        format: Option<&Format>,
        format_needed: bool,
    ) -> Fragment {
        let mut frags = FragmentBuilder::new();
        frags.push(self.compile_gutter());
        frags.push(Fragment::cat(
            Fragment::Symbol(Symbol::Junction),
            Fragment::String(format!("{label}").into()),
        ));

        self.gutter.push(Column::Branch);
        let frag_value = self.compile_field_value(value, format);
        self.gutter.pop();

        if let Some(format) = format {
            if format_needed || self.should_interject_format(format, &frag_value) {
                frags.push(Fragment::String(" <- ".into()));
                frags.push(self.compile_format(format, Precedence::FORMAT_COMPOUND));
            }
        }
        frags.push(frag_value);
        frags.finalize().group()
    }

    // TODO: figure out if there is any way to reduce the code-duplication between this and [`Self::compile_field_value_last`]
    fn compile_parsed_field_value_last(
        &mut self,
        label: impl fmt::Display,
        value: &ParsedValue,
        format: Option<&Format>,
        format_needed: bool,
    ) -> Fragment {
        let mut frags = FragmentBuilder::new();
        frags.push(self.compile_gutter());
        frags.push(Fragment::cat(
            Fragment::Symbol(Symbol::Elbow),
            Fragment::String(format!("{label}").into()),
        ));

        self.gutter.push(Column::Space);
        let frag_value = self.compile_parsed_field_value(value, format);
        self.gutter.pop();

        if let Some(format) = format {
            if format_needed || self.should_interject_format(format, &frag_value) {
                frags.push(Fragment::String(" <- ".into()));
                frags.push(self.compile_format(format, Default::default()));
            }
        }
        // let tagged = Self::compile_with_location(frag_value, value.get_loc());
        frags.push(frag_value);
        frags.finalize().group()
    }

    fn compile_field_value_last(
        &mut self,
        label: impl fmt::Display,
        value: &Value,
        format: Option<&Format>,
        format_needed: bool,
    ) -> Fragment {
        let mut frags = FragmentBuilder::new();
        frags.push(self.compile_gutter());
        frags.push(Fragment::cat(
            Fragment::Symbol(Symbol::Elbow),
            Fragment::String(format!("{label}").into()),
        ));

        self.gutter.push(Column::Space);
        let frag_value = self.compile_field_value(value, format);
        self.gutter.pop();

        if let Some(format) = format {
            if format_needed
                || self.flags.show_redundant_formats
                || (Self::is_indirect_format(format) && !frag_value.is_single_line(true))
            {
                frags.push(Fragment::String(" <- ".into()));
                frags.push(self.compile_format(format, Default::default()));
            }
        }
        frags.push(frag_value);
        frags.finalize().group()
    }

    fn compile_parsed_field_value(
        &mut self,
        value: &ParsedValue,
        format: Option<&Format>,
    ) -> Fragment {
        match format {
            Some(format) => {
                if self.flags.omit_implied_values && self.is_implied_value_format(format) {
                    Fragment::cat(
                        Fragment::string(" \t"),
                        Self::compile_location(value.get_loc())
                            .delimit(Fragment::Char('['), Fragment::Char(']')),
                    )
                    .cat_break()
                } else {
                    Fragment::join_with_wsp_eol(
                        Fragment::String(" :=".into()),
                        self.compile_decoded_parsedvalue(value, format),
                        Fragment::cat(
                            Fragment::string(" \t"),
                            Self::compile_location(value.get_loc())
                                .delimit(Fragment::Char('['), Fragment::Char(']')),
                        ),
                    )
                    .group()
                }
            }
            None => Fragment::join_with_wsp_eol(
                Fragment::String(" :=".into()),
                self.compile_parsed_value(value),
                Fragment::cat(
                    Fragment::string(" \t"),
                    Self::compile_location(value.get_loc())
                        .delimit(Fragment::Char('['), Fragment::Char(']')),
                ),
            )
            .group(),
        }
    }

    fn compile_field_value(&mut self, value: &Value, format: Option<&Format>) -> Fragment {
        match format {
            Some(format) => {
                if self.flags.omit_implied_values && self.is_implied_value_format(format) {
                    Fragment::Char('\n')
                } else {
                    Fragment::join_with_wsp(
                        Fragment::String(" :=".into()),
                        self.compile_decoded_value(value, format),
                    )
                    .group()
                }
            }
            None => {
                Fragment::join_with_wsp(Fragment::String(" :=".into()), self.compile_value(value))
                    .group()
            }
        }
    }

    fn compile_field_skipped(&self) -> Fragment {
        self.compile_gutter()
            .cat(Fragment::String("~\n".into()))
            .group()
    }
}

impl<'module> TreePrinter<'module> {
    /// Renders a binary operator applied to two `Expr` terms, each rendered according to a provided [`Precedence`].
    fn binary_op(
        op: &'static str,
        lhs: &Expr,
        rhs: &Expr,
        lhs_prec: Precedence,
        rhs_prec: Precedence,
    ) -> Fragment {
        Fragment::intervene(
            Self::compile_expr(lhs, lhs_prec),
            Fragment::string(op),
            Self::compile_expr(rhs, rhs_prec),
        )
        .group()
    }

    /// Renders an Expr as a prefix-operator (with optional auxiliary arguments in parentheses)
    /// applied to a nested Expr.
    fn prefix_op(op: &'static str, args: Option<&[&Expr]>, operand: &Expr) -> Fragment {
        let mut frags = FragmentBuilder::new();

        frags.push(Fragment::String(op.into()));
        match args {
            None => (),
            Some(args) => {
                let frag = frags.active_mut();
                frag.append(Fragment::Char('('));
                frag.append(Fragment::seq(
                    args.iter()
                        .map(|arg| Self::compile_expr(arg, Precedence::default()))
                        .collect::<Vec<_>>(),
                    Some(Fragment::String(", ".into())),
                ));
                frag.append(Fragment::Char(')'));
            }
        }
        frags.push(Self::compile_expr(operand, Precedence::ATOM));
        frags.finalize_with_sep(Fragment::Char(' '))
    }

    /// Helper for [`Expr::Destructure`] that generates a fragment for the enclosed pattern.
    ///
    /// # Panics
    ///
    /// Panics for any patterns that are not legal in a `Destructure` expression (i.e. constant primitive literals).
    fn compile_pattern(pat: &Pattern) -> Fragment {
        match pat {
            Pattern::Binding(name) => Fragment::String(name.clone()),
            Pattern::Tuple(elts) => Fragment::seq(
                elts.iter().map(Self::compile_pattern),
                Some(Fragment::String(", ".into())),
            )
            .delimit(Fragment::Char('('), Fragment::Char(')'))
            .group(),
            Pattern::Option(Some(pat)) => Fragment::string("Some")
                .cat(Fragment::Char('('))
                .cat(Self::compile_pattern(pat))
                .cat(Fragment::Char(')'))
                .group(),
            Pattern::Option(None) => Fragment::string("None"),
            Pattern::Wildcard => Fragment::string("_"),
            Pattern::Seq(pats) => Fragment::seq(
                pats.iter().map(Self::compile_pattern),
                Some(Fragment::String(", ".into())),
            )
            .delimit(Fragment::Char('['), Fragment::Char(']'))
            .group(),
            Pattern::Variant(name, pat) => Fragment::String(name.clone())
                .cat(Self::compile_pattern(pat).delimit(Fragment::Char('('), Fragment::Char(')')))
                .group(),
            Pattern::Int(..)
            | Pattern::ZConst(..)
            | Pattern::ZRange(..)
            | Pattern::U8(..)
            | Pattern::U16(..)
            | Pattern::U32(..)
            | Pattern::U64(..)
            | Pattern::Bool(..)
            | Pattern::Char(..) => unreachable!("compile_pattern: unexpected pattern: {pat:?}"),
        }
    }

    fn compile_expr(expr: &Expr, prec: Precedence) -> Fragment {
        match expr {
            Expr::Match(head, _) => cond_paren(
                Fragment::String("match ".into())
                    .cat(Self::compile_expr(head, Precedence::MATCH))
                    .cat(Fragment::String(" { ... }".into()))
                    .group(),
                prec,
                Precedence::MATCH,
            ),
            Expr::Destructure(head, pat, expr) => cond_paren(
                Fragment::String("pat-bind ".into())
                    .cat(Fragment::Char('['))
                    .cat(Self::compile_pattern(pat))
                    .cat(Fragment::String(" = ".into()))
                    .cat(Self::compile_expr(head, Precedence::TOP))
                    .cat(Fragment::string("] "))
                    .cat(Self::compile_expr(expr, prec)),
                prec,
                // REVIEW - does this need its own precedence level?
                Precedence::MATCH,
            ),
            Expr::Lambda(name, expr) => cond_paren(
                Fragment::String(name.clone())
                    .cat(Fragment::String(" -> ".into()))
                    .cat(Self::compile_expr(expr, Precedence::ARROW))
                    .group(),
                prec,
                Precedence::ARROW,
            ),
            Expr::IntRel(IntRel::Eq, lhs, rhs) => cond_paren(
                Self::binary_op(" == ", lhs, rhs, Precedence::EQUALITY, Precedence::EQUALITY),
                prec,
                Precedence::COMPARE,
            ),
            Expr::IntRel(IntRel::Ne, lhs, rhs) => cond_paren(
                Self::binary_op(" != ", lhs, rhs, Precedence::EQUALITY, Precedence::EQUALITY),
                prec,
                Precedence::COMPARE,
            ),
            Expr::IntRel(IntRel::Lt, lhs, rhs) => cond_paren(
                Self::binary_op(" < ", lhs, rhs, Precedence::COMPARE, Precedence::COMPARE),
                prec,
                Precedence::COMPARE,
            ),
            Expr::IntRel(IntRel::Gt, lhs, rhs) => cond_paren(
                Self::binary_op(" > ", lhs, rhs, Precedence::COMPARE, Precedence::COMPARE),
                prec,
                Precedence::COMPARE,
            ),
            Expr::IntRel(IntRel::Lte, lhs, rhs) => cond_paren(
                Self::binary_op(" <= ", lhs, rhs, Precedence::COMPARE, Precedence::COMPARE),
                prec,
                Precedence::COMPARE,
            ),
            Expr::IntRel(IntRel::Gte, lhs, rhs) => cond_paren(
                Self::binary_op(" >= ", lhs, rhs, Precedence::COMPARE, Precedence::COMPARE),
                prec,
                Precedence::COMPARE,
            ),
            Expr::Arith(Arith::Add, lhs, rhs) => cond_paren(
                Self::binary_op(" + ", lhs, rhs, Precedence::ADD_SUB, Precedence::ADD_SUB),
                prec,
                Precedence::ADD_SUB,
            ),
            Expr::Arith(Arith::Sub, lhs, rhs) => cond_paren(
                Self::binary_op(" - ", lhs, rhs, Precedence::ADD_SUB, Precedence::ADD_SUB),
                prec,
                Precedence::ADD_SUB,
            ),
            Expr::Arith(Arith::Mul, lhs, rhs) => cond_paren(
                Self::binary_op(" * ", lhs, rhs, Precedence::MUL, Precedence::MUL),
                prec,
                Precedence::MUL,
            ),
            Expr::Arith(Arith::Div, lhs, rhs) => cond_paren(
                Self::binary_op(" / ", lhs, rhs, Precedence::DIV_REM, Precedence::DIV_REM),
                prec,
                Precedence::DIV_REM,
            ),
            Expr::Arith(Arith::Rem, lhs, rhs) => cond_paren(
                Self::binary_op(" % ", lhs, rhs, Precedence::DIV_REM, Precedence::DIV_REM),
                prec,
                Precedence::DIV_REM,
            ),
            Expr::Arith(Arith::BitAnd, lhs, rhs) => cond_paren(
                Self::binary_op(" & ", lhs, rhs, Precedence::BITAND, Precedence::BITAND),
                prec,
                Precedence::BITAND,
            ),
            Expr::Arith(Arith::BitOr, lhs, rhs) => cond_paren(
                Self::binary_op(" | ", lhs, rhs, Precedence::BITOR, Precedence::BITOR),
                prec,
                Precedence::BITOR,
            ),
            Expr::Arith(Arith::BoolAnd, lhs, rhs) => cond_paren(
                Self::binary_op(" && ", lhs, rhs, Precedence::BITAND, Precedence::BITAND),
                prec,
                Precedence::LOGICAL_AND,
            ),
            Expr::Arith(Arith::BoolOr, lhs, rhs) => cond_paren(
                Self::binary_op(" || ", lhs, rhs, Precedence::BITOR, Precedence::BITOR),
                prec,
                Precedence::LOGICAL_OR,
            ),
            Expr::Arith(Arith::Shl, lhs, rhs) => cond_paren(
                Self::binary_op(
                    " << ",
                    lhs,
                    rhs,
                    Precedence::BIT_SHIFT,
                    Precedence::BIT_SHIFT,
                ),
                prec,
                Precedence::BIT_SHIFT,
            ),
            Expr::Arith(Arith::Shr, lhs, rhs) => cond_paren(
                Self::binary_op(
                    " >> ",
                    lhs,
                    rhs,
                    Precedence::BIT_SHIFT,
                    Precedence::BIT_SHIFT,
                ),
                prec,
                Precedence::BIT_SHIFT,
            ),
            Expr::Append(lhs, rhs) => cond_paren(
                Self::binary_op(" ++ ", lhs, rhs, Precedence::APPEND, Precedence::APPEND),
                prec,
                Precedence::APPEND,
            ),
            Expr::Unary(UnaryOp::BoolNot, expr) => cond_paren(
                Self::prefix_op("!", None, expr),
                prec,
                Precedence::LOGICAL_NEGATE,
            ),
            Expr::Unary(UnaryOp::IntPred, expr) => cond_paren(
                Self::prefix_op("pred", None, expr),
                prec,
                Precedence::NUMERIC_PREFIX,
            ),
            Expr::Unary(UnaryOp::IntSucc, expr) => cond_paren(
                Self::prefix_op("succ", None, expr),
                prec,
                Precedence::NUMERIC_PREFIX,
            ),
            Expr::AsU8(expr) => cond_paren(
                Self::prefix_op("as-u8", None, expr),
                prec,
                Precedence::CAST_PREFIX,
            ),
            Expr::AsU16(expr) => cond_paren(
                Self::prefix_op("as-u16", None, expr),
                prec,
                Precedence::CAST_PREFIX,
            ),
            Expr::AsU32(expr) => cond_paren(
                Self::prefix_op("as-u32", None, expr),
                prec,
                Precedence::CAST_PREFIX,
            ),
            Expr::AsU64(expr) => cond_paren(
                Self::prefix_op("as-u64", None, expr),
                prec,
                Precedence::CAST_PREFIX,
            ),
            Expr::AsChar(expr) => cond_paren(
                Self::prefix_op("as-char", None, expr),
                prec,
                Precedence::CAST_PREFIX,
            ),
            Expr::U16Be(bytes) => cond_paren(
                Self::prefix_op("u16be", None, bytes),
                prec,
                Precedence::CAST_PREFIX,
            ),
            Expr::U16Le(bytes) => cond_paren(
                Self::prefix_op("u16le", None, bytes),
                prec,
                Precedence::CAST_PREFIX,
            ),
            Expr::U32Be(bytes) => cond_paren(
                Self::prefix_op("u32be", None, bytes),
                prec,
                Precedence::CAST_PREFIX,
            ),
            Expr::U32Le(bytes) => cond_paren(
                Self::prefix_op("u32le", None, bytes),
                prec,
                Precedence::CAST_PREFIX,
            ),
            Expr::U64Be(bytes) => cond_paren(
                Self::prefix_op("u64be", None, bytes),
                prec,
                Precedence::CAST_PREFIX,
            ),
            Expr::U64Le(bytes) => cond_paren(
                Self::prefix_op("u64le", None, bytes),
                prec,
                Precedence::CAST_PREFIX,
            ),
            Expr::SeqLength(seq) => cond_paren(
                Self::prefix_op("seq-length", None, seq),
                prec,
                Precedence::FUN_APPLICATION,
            ),
            Expr::SeqIx(seq, index) => cond_paren(
                Self::prefix_op("seq-ix", Some(&[index]), seq),
                prec,
                Precedence::FUN_APPLICATION,
            ),
            Expr::SubSeq(seq, start, length) => cond_paren(
                Self::prefix_op("sub-seq", Some(&[start, length]), seq),
                prec,
                Precedence::FUN_APPLICATION,
            ),
            Expr::SubSeqInflate(seq, start, length) => cond_paren(
                Self::prefix_op("sub-seq-inflate", Some(&[start, length]), seq),
                prec,
                Precedence::FUN_APPLICATION,
            ),
            Expr::FlatMap(expr, seq) => cond_paren(
                Self::prefix_op("flat-map", Some(&[expr]), seq),
                prec,
                Precedence::FUN_APPLICATION,
            ),
            Expr::FlatMapAccum(expr, accum, _accum_type, seq) => cond_paren(
                Self::prefix_op("flat-map-accum", Some(&[expr, accum]), seq),
                prec,
                Precedence::FUN_APPLICATION,
            ),
            Expr::LeftFold(expr, accum, _accum_type, seq) => cond_paren(
                Self::prefix_op("left-fold", Some(&[expr, accum]), seq),
                prec,
                Precedence::FUN_APPLICATION,
            ),
            Expr::FindByKey(search, keying_fn, query, seq) => cond_paren(
                Self::prefix_op(
                    match search {
                        KeySearch::Sorted => "binary-search",
                        KeySearch::First => "linear-search",
                        KeySearch::Last => "linear-search-last",
                    },
                    Some(&[keying_fn, query]),
                    seq,
                ),
                prec,
                Precedence::FUN_APPLICATION,
            ),
            Expr::FlatMapList(expr, _ret_type, seq) => cond_paren(
                Self::prefix_op("flat-map-list", Some(&[expr]), seq),
                prec,
                Precedence::FUN_APPLICATION,
            ),
            Expr::Dup(count, expr) => cond_paren(
                Self::prefix_op("dup", Some(&[count]), expr),
                prec,
                Precedence::FUN_APPLICATION,
            ),
            Expr::EnumFromTo(start, stop) => cond_paren(
                Self::binary_op(
                    " .. ",
                    start,
                    stop,
                    Precedence::FUN_APPLICATION, // REVIEW - determine whether this precedence is proper
                    Precedence::FUN_APPLICATION,
                ),
                prec,
                // REVIEW - determine whether this precedence is proper
                Precedence::FUN_APPLICATION,
            ),
            Expr::LiftOption(Some(expr)) => cond_paren(
                Self::prefix_op("some", None, expr),
                prec,
                Precedence::FUN_APPLICATION,
            ),
            Expr::LiftOption(None) => Fragment::string("none"),
            Expr::TupleProj(head, index) => cond_paren(
                Self::compile_expr(head, Precedence::PROJ)
                    .cat(Fragment::Char('.'))
                    .cat(Fragment::DisplayAtom(Rc::new(*index)))
                    .group(),
                prec,
                Precedence::PROJ,
            ),
            Expr::RecordProj(head, label) => cond_paren(
                Self::compile_expr(head, Precedence::PROJ)
                    .cat(Fragment::Char('.'))
                    .cat(Fragment::String(label.clone()))
                    .group(),
                prec,
                Precedence::PROJ,
            ),
            Expr::Var(name) => Fragment::String(name.clone()),
            Expr::Bool(b) => Fragment::DisplayAtom(Rc::new(*b)),
            Expr::U8(i) => Fragment::DisplayAtom(Rc::new(*i)),
            Expr::U16(i) => Fragment::DisplayAtom(Rc::new(*i)),
            Expr::U32(i) => Fragment::DisplayAtom(Rc::new(*i)),
            Expr::U64(i) => Fragment::DisplayAtom(Rc::new(*i)),
            Expr::Tuple(..) => Fragment::String("(...)".into()),
            Expr::Record(..) => Fragment::String("{ ... }".into()),
            Expr::Variant(label, expr) => Fragment::String("{ ".into())
                .cat(Fragment::String(label.clone()))
                .cat(Fragment::String(" := ".into()))
                .cat(Self::compile_expr(expr, Default::default()))
                .cat(Fragment::String(" }".into()))
                .group(),
            Expr::Seq(..) => Fragment::String("[..]".into()),
            Expr::Numeric(n_tree) => crate::numeric::printer::compile_expr(n_tree, prec),
        }
    }
}

impl<'module> TreePrinter<'module> {
    /// Creates a [Fragment] representing a compound format as a prefix label
    /// followed by a nested inner format.
    fn compile_nested_format(
        &self,
        label: &'static str,
        args: Option<&[Fragment]>,
        inner: &Format,
        prec: Precedence,
    ) -> Fragment {
        let mut frags = FragmentBuilder::new();
        frags.push(Fragment::String(label.into()));
        if let Some(args) = args {
            for arg in args.iter() {
                frags.push(arg.clone());
            }
        }
        frags.push(self.compile_format(inner, prec.bump_format()));
        frags.finalize_with_sep(Fragment::Char(' '))
    }

    //
    fn compile_format(&self, format: &Format, prec: Precedence) -> Fragment {
        match format {
            Format::Phantom(_f) => Fragment::string("phantom"),
            Format::RecVar(_) => unreachable!(
                "Format::RecVar is rewritten to ItemVar at batch registration; never appears in a stored Format"
            ),
            Format::Variant(label, f) => cond_paren(
                self.compile_nested_format(
                    "variant",
                    Some(&[Fragment::String(label.clone())]),
                    f,
                    prec,
                ),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::UnionNondet(_) | Format::Union(_) => cond_paren(
                Fragment::String("_ |...| _".into()),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::Maybe(expr, f) => {
                let frag_expr = Self::compile_expr(expr, Precedence::ATOM);
                cond_paren(
                    self.compile_nested_format("maybe", Some(&[frag_expr]), f, prec),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::Repeat(format) => cond_paren(
                self.compile_nested_format("repeat", None, format, prec),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::Repeat1(format) => cond_paren(
                self.compile_nested_format("repeat1", None, format, prec),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::LiftedOption(None) => {
                // REVIEW - do we wish to specify this more formally, or is this good enough?
                Fragment::string("lifted-none")
            }
            Format::LiftedOption(Some(format)) => cond_paren(
                self.compile_nested_format("lifted-some", None, format, prec),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::RepeatCount(len, format) => {
                let expr_frag = Self::compile_expr(len, Precedence::ATOM);
                cond_paren(
                    self.compile_nested_format("repeat-count", Some(&[expr_frag]), format, prec),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::RepeatBetween(range, format) => {
                let expr_frag = Fragment::String(range.to_string().into());
                cond_paren(
                    self.compile_nested_format("repeat-between", Some(&[expr_frag]), format, prec),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::RepeatUntilLast(expr, format) => {
                let expr_frag = Self::compile_expr(expr, Precedence::ATOM);
                cond_paren(
                    self.compile_nested_format(
                        "repeat-until-last",
                        Some(&[expr_frag]),
                        format,
                        prec,
                    ),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::RepeatUntilSeq(expr, format) => {
                let expr_frag = Self::compile_expr(expr, Precedence::ATOM);
                cond_paren(
                    self.compile_nested_format(
                        "repeat-until-seq",
                        Some(&[expr_frag]),
                        format,
                        prec,
                    ),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::AccumUntil(f_done, f_update, init, _vt, format) => {
                let done_frag = Self::compile_expr(f_done, Precedence::ATOM);
                let update_frag = Self::compile_expr(f_update, Precedence::ATOM);
                let init_frag = Self::compile_expr(init, Precedence::ATOM);
                cond_paren(
                    self.compile_nested_format(
                        "accum-until",
                        Some(&[done_frag, update_frag, init_frag]),
                        format,
                        prec,
                    ),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::DecodeBytes(expr, format) => {
                let expr_frag = Self::compile_expr(expr, Precedence::ATOM);
                cond_paren(
                    self.compile_nested_format("decode-bytes", Some(&[expr_frag]), format, prec),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::ParseFromView(view, format) => {
                let view_frag = Self::compile_view_expr(view, Precedence::ATOM);
                cond_paren(
                    self.compile_nested_format("parse-from-view", Some(&[view_frag]), format, prec),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::ForEach(expr, lbl, format) => {
                let expr_frag = Self::compile_expr(expr, Precedence::ATOM);
                cond_paren(
                    self.compile_nested_format(
                        "for-each",
                        Some(&[expr_frag, Fragment::String(lbl.clone())]),
                        format,
                        prec,
                    ),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::Peek(format) => cond_paren(
                self.compile_nested_format("peek", None, format, prec),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::PeekNot(format) => cond_paren(
                self.compile_nested_format("peek-not", None, format, prec),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::SkipTo(format) => cond_paren(
                self.compile_nested_format("skip-to", None, format, prec),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::Slice(len, format) => {
                let expr_frag = Self::compile_expr(len, Precedence::ATOM);
                cond_paren(
                    self.compile_nested_format("slice", Some(&[expr_frag]), format, prec),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::Bits(format) => cond_paren(
                self.compile_nested_format("bits", None, format, prec),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::WithRelativeOffset(base_addr, offset, format) => {
                let base_frag = Self::compile_expr(base_addr, Precedence::ATOM);
                let offs_frag = Self::compile_expr(offset, Precedence::ATOM);
                cond_paren(
                    self.compile_nested_format(
                        "with-relative-offset",
                        Some(&[base_frag, offs_frag]),
                        format,
                        prec,
                    ),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::Map(format, expr) => {
                let expr_frag = Self::compile_expr(expr, Precedence::ATOM);
                cond_paren(
                    self.compile_nested_format("map", Some(&[expr_frag]), format, prec),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::Where(format, Condition { expr, severity }) => {
                let expr_frag = Self::compile_expr(expr, Precedence::ATOM);
                let label = match severity {
                    Severity::Require => "require",
                    Severity::Expect => "expect",
                };
                cond_paren(
                    self.compile_nested_format(label, Some(&[expr_frag]), format, prec),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::Compute(expr) => cond_paren(
                Fragment::cat(
                    Fragment::String("compute ".into()),
                    Self::compile_expr(expr, Default::default()),
                ),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::Let(name, expr, format) => {
                let expr_frag = Self::compile_expr(expr, Precedence::ATOM);
                cond_paren(
                    self.compile_nested_format(
                        "let",
                        Some(&[Fragment::String(name.clone()), expr_frag]),
                        format,
                        prec,
                    ),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::LetView(name, format) => cond_paren(
                self.compile_nested_format(
                    "let-view",
                    Some(&[Fragment::String(name.clone())]),
                    format,
                    prec,
                ),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::MonadSeq(f0, f) => {
                let fmt_frag = self.compile_format(f0, Precedence::ATOM);
                cond_paren(
                    self.compile_nested_format("monad-seq", Some(&[fmt_frag]), f, prec),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::LetFormat(f0, name, f) => {
                // FIXME - do we want to print more than a stub if the format is simple enough to represent?
                let fmt_frag = self.compile_format(f0, Precedence::ATOM);
                cond_paren(
                    self.compile_nested_format(
                        "let-format",
                        Some(&[Fragment::String(name.clone()), fmt_frag]),
                        f,
                        prec,
                    ),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::Match(head, _) => cond_paren(
                Fragment::String("match ".into())
                    .cat(Self::compile_expr(head, Precedence::PROJ))
                    .cat(Fragment::String(" { ... }".into()))
                    .group(),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::Dynamic(name, dynformat, format) => {
                let dyn_frag = match dynformat {
                    DynFormat::Huffman(_, _) => Fragment::String("huffman".into()),
                };
                cond_paren(
                    self.compile_nested_format(
                        "dynamic",
                        Some(&[Fragment::String(name.clone()), dyn_frag]),
                        format,
                        prec,
                    ),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            Format::Apply(_) => Fragment::String("apply".into()),

            Format::ItemVar(var, args, views) => {
                let mut frag = Fragment::new();
                frag.append(Fragment::String(
                    self.module.get_name(*var).to_string().into(),
                ));
                if !args.is_empty() {
                    frag.append(Fragment::String("(...)".into()));
                }
                if !views.is_empty() {
                    // REVIEW - consider the stylistic decision of how to signify view-arguments
                    frag.append(Fragment::String("{...}".into()));
                }
                frag
            }
            Format::FailWith(None) => Fragment::string("fail"),
            Format::FailWith(Some(msg)) => Fragment::string(format!("fail {msg:?}")),
            Format::SkipRemainder => Fragment::string("skip-remainder"),
            Format::EndOfInput => Fragment::string("end-of-input"),
            Format::Pos => Fragment::string("pos"),
            Format::Align(n) => Fragment::String(format!("align {n}").into()),

            Format::Byte(bs) => Self::compile_byteset(bs),
            Format::Tuple(formats) if formats.is_empty() => Fragment::String("()".into()),
            Format::Tuple(_) => Fragment::String("(...)".into()),

            Format::Sequence(formats) if formats.is_empty() => Fragment::String("[]".into()),
            Format::Sequence(_) => Fragment::String("[ ... ]".into()),

            Format::Hint(StyleHint::Record { old_style }, inner) => {
                Self::compile_record_format(inner, *old_style)
            }
            Format::Hint(StyleHint::AsciiStr, str_format) => cond_paren(
                self.compile_nested_format("ascii-str", None, str_format, prec),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::Hint(StyleHint::AsciiChar, char_format) => cond_paren(
                self.compile_nested_format("ascii-char", None, char_format, prec),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::Hint(StyleHint::UTF8Str, str_format) => cond_paren(
                self.compile_nested_format("utf8-str", None, str_format, prec),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::Hint(StyleHint::Common(CommonOp::EndianParse(kind_endian)), _format) => {
                let kind_fragment = Fragment::string(kind_endian.name());
                Fragment::string("Read").cat(kind_fragment)
            }
            Format::Permit(format, expr) => {
                let dft_frag = Self::compile_expr(expr, Precedence::Top);
                cond_paren(
                    self.compile_nested_format("permit", Some(&[dft_frag]), format, prec),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
            #[cfg(feature = "format_enforce")]
            Format::Enforce(format) => cond_paren(
                self.compile_nested_format("enforce", None, format, prec),
                prec,
                Precedence::FORMAT_COMPOUND,
            ),
            Format::WithView(view, view_format) => {
                let view_frag = Self::compile_view_expr(view, Precedence::Atomic);
                let view_fmt_frag = match view_format {
                    ViewFormat::CaptureBytes(len) => {
                        let len_frag = Self::compile_expr(len, Precedence::Top);
                        let mut builder = FragmentBuilder::new();
                        builder.push(Fragment::string("capture-bytes"));
                        builder.push(Fragment::Char('['));
                        builder.push(len_frag);
                        builder.push(Fragment::Char(']'));
                        builder.finalize()
                    }
                    ViewFormat::ReadArray(len, FixedReadKind::Base(kind)) => {
                        let len_frag = Self::compile_expr(len, Precedence::Top);
                        let mut builder = FragmentBuilder::new();
                        builder.push(Fragment::string("read-array"));
                        builder.push(Fragment::Char('('));
                        builder.push(Fragment::string(kind.name()));
                        builder.push(Fragment::Char(')'));
                        builder.push(Fragment::Char('['));
                        builder.push(len_frag);
                        builder.push(Fragment::Char(']'));
                        builder.finalize()
                    }
                    ViewFormat::ReadArray(len, FixedReadKind::FixedFormat(format_ref)) => {
                        let len_frag = Self::compile_expr(len, Precedence::Top);
                        let mut builder = FragmentBuilder::new();
                        builder.push(Fragment::string("read-array"));
                        builder.push(Fragment::Char('('));
                        builder.push(Fragment::string(
                            self.module.get_name(format_ref.get_level()).to_string(),
                        ));
                        builder.push(Fragment::Char(')'));
                        builder.push(Fragment::Char('['));
                        builder.push(len_frag);
                        builder.push(Fragment::Char(']'));
                        builder.finalize()
                    }
                    ViewFormat::ReifyView => Fragment::string("reify"),
                };
                cond_paren(
                    Fragment::string("with-view")
                        .intervene(Fragment::Char(' '), view_frag)
                        .intervene(Fragment::Char(' '), view_fmt_frag),
                    prec,
                    Precedence::FORMAT_COMPOUND,
                )
            }
        }
    }

    /// Standalone helper for [`Self::compile_format`] for the case of `Format::Hint(StyleHint::Record { old_style }, inner)`
    fn compile_record_format<F: AsRef<Format> + std::fmt::Debug>(
        inner: &F,
        old_style: bool,
    ) -> Fragment {
        // REVIEW - after shifting from first-class records to style-hint, the display-form of record formats may have degraded
        match inner.as_ref() {
            Format::Compute(expr) if matches!(&**expr, Expr::Record(vs) if vs.is_empty()) => {
                Fragment::String("{}".into())
            }
            Format::Compute(..) => Fragment::String("{ ... }".into()),
            Format::LetFormat(..) => Fragment::String("{ ... }".into()),
            Format::MonadSeq(..) => Fragment::String("{ ... }".into()),
            _ => unreachable!(
                "unexpected {which}-style record-hint inner format: {inner:?}",
                which = if old_style { "old" } else { "new" }
            ),
        }
    }
}

impl<'module> TreePrinter<'module> {
    fn compile_view_expr(view_expr: &ViewExpr, prec: Precedence) -> Fragment {
        match view_expr {
            ViewExpr::Var(ident) => Fragment::String(ident.clone()),
            ViewExpr::Offset(base, offs) => {
                let base_frag = Self::compile_view_expr(base, Precedence::ADD_SUB);
                let offs_frag = Self::compile_expr(offs, Precedence::ADD_SUB);
                // TODO - double-check whether this `cond_paren` invocation produces the desired output
                cond_paren(
                    base_frag.intervene(Fragment::Char('+'), offs_frag),
                    prec,
                    Precedence::ADD_SUB,
                )
            }
        }
    }

    /// Helper function for displaying an impromptu pair (2-tuple) from two independently-generated `Fragments`, most notably
    /// when joining the displays of the sequence and accumulator value when compiling values produced via [`Format::AccumUntil`]
    fn compile_impromptu_pair(&self, accum: Fragment, vs: Fragment) -> Fragment {
        // Check whether inline concatenation is possible
        if accum.is_single_line(false) && vs.fits_inline() {
            Fragment::intervene(accum, Fragment::string(", "), vs)
                .delimit(Fragment::Char('('), Fragment::Char(')'))
        } else {
            // REVIEW - the output of this branch is not tested yet, so it may be broken
            log::warn!("non-inlineable concatenation of accum and vs is not properly handled yet");
            let fst = Fragment::cat(
                Fragment::Char('('),
                Fragment::cat(accum, Fragment::Char(',')),
            );
            let snd = Fragment::cat(vs, Fragment::Char(')'));
            // REVIEW - ensure this works properly
            fst.cat_break().cat(self.compile_gutter().cat(snd))
        }
    }

    /// Helper function for deciding whether to interject the fragment describing a `Format` between a field-or-positional label
    /// and the display-fragment for the decoded value itself (`frag_value`).
    fn should_interject_format(&self, format: &Format, frag_value: &Fragment) -> bool {
        self.flags.show_redundant_formats
            || (Self::is_indirect_format(format) && !frag_value.is_single_line(true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_regression_compile_impromptu_pair() {
        let module = FormatModule::new();
        let mut printer = TreePrinter::new(&module);

        // case 0: no gutter, inline
        let accum = Fragment::string("accum");
        let vs = Fragment::string("vs");
        let frag = printer.compile_impromptu_pair(accum, vs);
        let disp = frag.to_string();
        assert_eq!(disp.as_str(), "(accum, vs)");

        // case 1: no gutter, multi-line
        let accum = Fragment::string("accum");
        let vs = {
            let seq = SeqKind::Strict(vec![Value::U8(0), Value::U8(1)]);
            let frag = printer.compile_seq(&seq, None);
            frag
        };
        let frag = printer.compile_impromptu_pair(accum, vs);
        let disp = frag.to_string();
        assert_eq!(
            disp.as_str(),
            r#"(accum,
├── 0 := 0
└── 1 := 1
)"#
        );
    }

    /// A `SkipTo` over text is laid out as its `(count, value)` tuple, not as text.
    #[test]
    fn skip_to_text_renders_as_tuple() {
        use crate::helper::{mk_ascii_string, not_byte, repeat};

        let module = FormatModule::new();
        let skip_to = |f| Format::SkipTo(Box::new(f));
        let seq = |vs: Vec<Value>| Value::Seq(SeqKind::Strict(vs));
        let render = |value: &Value, format: &Format| {
            TreePrinter::new(&module)
                .compile_decoded_value(value, format)
                .to_string()
        };

        // an element of a sequence
        let ascii_char = Format::Hint(StyleHint::AsciiChar, Box::new(not_byte(0x00)));
        let value = seq(vec![Value::Tuple(vec![Value::U64(3), Value::U8(b'a')])]);
        assert_eq!(
            render(&value, &repeat(skip_to(ascii_char))),
            r#"└── 0 :=
    ├── 0 <- pos := 3
    └── 1 <- ascii-char [!= 0] := a
"#
        );

        // the payload of a variant
        let ascii_string = mk_ascii_string(repeat(not_byte(0x00)));
        let format = Format::Variant("v".into(), Box::new(skip_to(ascii_string)));
        let value = Value::Variant(
            "v".into(),
            Box::new(Value::Tuple(vec![
                Value::U64(3),
                seq(vec![Value::U8(b'a')]),
            ])),
        );
        assert_eq!(
            render(&value, &format),
            r#"└── v <- skip-to (ascii-str (repeat [!= 0])) :=
    ├── 0 <- pos := 3
    └── 1 <- ascii-str (repeat [!= 0]) := "a"
"#
        );
    }

    /// The policy on [`Format::SkipTo`]: a projection of the parsed value out of a `SkipTo` over
    /// ASCII-hinted text only prints as text if the projection is itself given the hint.
    #[test]
    fn skip_to_projection_needs_outer_hint() {
        use crate::decoder::Compiler;
        use crate::helper::{byte_in, chain, compute, hint, lambda, map, repeat1, tuple_proj, var};
        use crate::read::ReadCtxt;

        // `format`'s parse of `12abc`, as printed without and with locations
        let render = |format: &Format| {
            let module = FormatModule::new();
            let program = Compiler::compile_program(&module, format).unwrap();
            let (value, _) = program.run(ReadCtxt::new(b"12abc")).unwrap();
            let (parsed, _) = program.run_with_loc(ReadCtxt::new(b"12abc")).unwrap();
            let mut printer = TreePrinter::new(&module);
            (
                printer.compile_decoded_value(&value, format).to_string(),
                printer
                    .compile_decoded_parsedvalue(&parsed, format)
                    .to_string(),
            )
        };
        let by_map = |f| map(f, lambda("x", tuple_proj(var("x"), 1)));
        let by_chain = |f| chain(f, "x", compute(tuple_proj(var("x"), 1)));

        let lower = || byte_in(b'a'..=b'z');
        let ascii_str = |f| hint(StyleHint::AsciiStr, f);
        let ascii_char = |f| hint(StyleHint::AsciiChar, f);
        let skip_to_str = || Format::SkipTo(Box::new(ascii_str(repeat1(lower()))));
        let skip_to_char = || Format::SkipTo(Box::new(ascii_char(lower())));

        let bytes = "├── 0 := 97\n├── 1 := 98\n└── 2 := 99\n";
        for projected in [by_map(skip_to_str()), by_chain(skip_to_str())] {
            // the inner hint alone: a sequence of numbers
            let (plain, located) = render(&projected);
            assert_eq!(plain, bytes);
            assert!(!located.contains("abc"), "{located}");
            // with the hint duplicated around the projection: a string
            let (plain, located) = render(&ascii_str(projected));
            assert_eq!(plain, r#""abc""#);
            assert!(located.starts_with(r#""abc""#), "{located}");
        }

        for projected in [by_map(skip_to_char()), by_chain(skip_to_char())] {
            // the inner hint alone: a number
            let (plain, located) = render(&projected);
            assert_eq!(plain, "97");
            assert!(located.starts_with("97"), "{located}");
            // with the hint duplicated around the projection: a character
            let (plain, located) = render(&ascii_char(projected));
            assert_eq!(plain, "a");
            assert_eq!(located, "'a'");
        }
    }
}
