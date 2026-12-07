//! General-purpose format combinators in the style of DaeDaLus (Daedalus.ddl and its built-ins).

use doodle::{Expr, Format, FormatRef, IntoLabel, Label, helper::*};

/// Daedalus-style record (a DaeDaLus `block`), built on the field-naming rules of [`record_auto`].
///
/// - `$$` makes the block yield that field's value alone, rather than a record. Every other
///   field, before or after it, is then bound but not kept. At most one field may be `$$`.
/// - `@x` (a DaeDaLus local, `let x`) is bound as `x` but not kept. As in DaeDaLus, it shares
///   its name with any field `x`, and the later binding shadows the earlier one for the fields
///   after it.
/// - `_x` is bound but not kept.
/// - `__x` and the empty label are parsed but neither bound nor kept.
/// - `#x` is bound and kept as `x`, so that a kept field can start with `_`, `__`, `@` or `$`.
/// - Any other label is bound and kept, unless there is a `$$` field.
///
/// Without a `$$` field, the result is a record even if it keeps only one field, as with
/// [`record_auto`].
///
/// # Panics
///
/// Panics if more than one field is `$$`, if `@` is not followed by a name, or if a kept field's
/// name is bound again by a later field.
///
/// DaeDaLus rejects two fields with the same name as well. It accepts a local that shadows an
/// earlier field (`x = P; @x = Q`, where the field keeps the value of `P`), but this does not.
/// The record is built from the variables in scope at the end of the block, so field `x` would
/// take the value of `Q` instead.
pub(super) fn record_daedalus<Name: IntoLabel + AsRef<str>>(
    fields: impl IntoIterator<Item = (Name, Format), IntoIter: DoubleEndedIterator>,
) -> Format {
    let mut result_ix: Option<usize> = None;
    let mut fields_ext: Vec<(Option<(Label, bool)>, Format)> = Vec::new();
    for (ix, (label, format)) in fields.into_iter().enumerate() {
        let name = label.as_ref();
        let field = if let Some(verbatim) = name.strip_prefix('#') {
            Some((Label::from(verbatim.to_owned()), result_ix.is_none()))
        } else if name.is_empty() || name.starts_with("__") {
            None
        } else if let Some(local) = name.strip_prefix('@') {
            assert!(
                !local.is_empty(),
                "record_daedalus: field {ix} is `@` without a name"
            );
            Some((Label::from(local.to_owned()), false))
        } else if name.starts_with('_') {
            Some((Label::from(name.to_owned()), false))
        } else if name == "$$" {
            if let Some(prev) = result_ix.replace(ix) {
                panic!("record_daedalus: fields {prev} and {ix} are both `$$`");
            }
            // The fields before `$$` are bound but not kept
            for (fld_info, _) in fields_ext.iter_mut() {
                if let Some((_, is_persist)) = fld_info {
                    *is_persist = false;
                }
            }
            Some((Label::Borrowed("xx"), true))
        } else {
            Some((Label::from(name.to_owned()), result_ix.is_none()))
        };
        fields_ext.push((field, format))
    }
    // A kept field's value is read from its variable at the end of the block, so no later
    // field may rebind that name.
    for (ix, (fld_info, _)) in fields_ext.iter().enumerate() {
        if let Some((name, true)) = fld_info {
            let rebound = fields_ext[ix + 1..]
                .iter()
                .any(|(later, _)| later.as_ref().is_some_and(|(l, _)| l == name));
            assert!(
                !rebound,
                "record_daedalus: kept field `{name}` is bound again by a later field"
            );
        }
    }
    record_ext(fields_ext, result_ix.is_some())
}

/// Given a sequence of `(f -> e)` mappings, produces a union whose parse-tree is built
/// using `f` but whose parse-output is the computation of `e` for the chosen branch.
///
/// Useful for turning raw byte-parses into meaningful value-level data, e.g. converting
/// byte-strings to interpreted values.
pub(super) fn interpret(assocs: impl IntoIterator<Item = (Format, Expr)>) -> Format {
    union(assocs.into_iter().map(|(f, e)| monad_seq(f, compute(e))))
}

/// Skips bytes up to the first offset at which `f` matches, then parses `f` there.
///
/// If `f` can be parsed without skipping any bytes, equivalent to parsing `f`.
///
/// Projects the value of `f` out of `Format::SkipTo`'s `(count, value)`, along with `f`'s hint
/// if it is hinted as text.
pub(super) fn skip_to(f: Format) -> Format {
    transfer_hint(f, |f, with_hint| {
        with_hint(map(
            Format::SkipTo(Box::new(f)),
            lambda_tuple(["_count", "val"], var("val")),
        ))
    })
}

/// Daedalus `CountTo P 0`: like [`skip_to`], but the returned value is the number of
/// leading bytes that were skipped, and the value of parsing `p` is discarded.
///
/// `p` itself is consumed, along with however many leading bytes were skipped.
///
/// If `p` can be parsed immediately, this parse will yield `0`.
///
/// Projects the count out of `Format::SkipTo`'s `(count, value)`, so it is typed as
/// `Format::Pos` is, and `p` may need unbounded lookahead.
pub(super) fn count_to(p: Format) -> Format {
    map(
        Format::SkipTo(Box::new(p)),
        lambda_tuple(["count", "_val"], var("count")),
    )
}

/// Parse `f` and ensure that there is no trailing content
#[cfg(test)]
pub(super) fn only(f: Format) -> Format {
    followed_by(f, Format::EndOfInput)
}

/// Runs a parser and discards its value, returning `Format::EMPTY`
pub(super) fn void(f: Format) -> Format {
    monad_seq(f, Format::EMPTY)
}

/// Matches a string (as bytes) exactly, and returns it as a Seq(u8)
#[inline(always)]
pub(super) fn match_str(bytes: &[u8]) -> Format {
    byte_seq(bytes)
}

/// Parses `format` and silently consumes an EOL token (failing if not the EOL token is not found)
pub(super) fn then_eol(format: Format, eol: FormatRef) -> Format {
    followed_by(format, eol.call())
}

#[cfg(test)]
mod tests {
    use super::*;

    use doodle::{FormatModule, decoder::Compiler, read::ReadCtxt};

    use crate::pdf::PdfModule;

    /// Decodes each input with `skip_to(f)` and checks whether it succeeds.
    fn check_skip_to(module: &mut FormatModule, f: Format, cases: &[(&[u8], bool)]) {
        let top = module.define_format("test.skip_to", skip_to(f));
        let prog = Compiler::compile_program(module, &top.call()).expect("skip_to must compile");
        for (input, ok) in cases {
            assert_eq!(
                prog.run(ReadCtxt::new(input)).is_ok(),
                *ok,
                "decoding {:?}",
                String::from_utf8_lossy(input)
            );
        }
    }

    /// Decodes `input` with `f` and returns its value, with any `Mapped` layers removed.
    fn decode_value(f: Format, input: &[u8]) -> doodle::decoder::Value {
        let mut module = FormatModule::new();
        let top = module.define_format("test.record_daedalus", f);
        let prog = Compiler::compile_program(&module, &top.call()).expect("format must compile");
        let (value, _) = prog.run(ReadCtxt::new(input)).expect("decode must succeed");
        (*value.coerce_mapped_value()).clone()
    }

    /// The labels of the fields of a record value, in order.
    fn record_labels(value: &doodle::decoder::Value) -> Vec<String> {
        match value {
            doodle::decoder::Value::Record(fields) => {
                fields.iter().map(|(l, _)| l.to_string()).collect()
            }
            other => panic!("expected a record, found {other:?}"),
        }
    }

    /// `_x` and `@x` fields are bound (later fields can refer to them, `@x` as `x`) but not
    /// kept, and `__x` fields are dropped, as in `record_auto`.
    #[test]
    fn record_daedalus_locals_not_kept() {
        let value = decode_value(
            record_daedalus([
                ("_len", Format::ANY_BYTE),
                ("@tag", Format::ANY_BYTE),
                ("__pad", Format::ANY_BYTE),
                ("data", repeat_count(var("_len"), Format::ANY_BYTE)),
                ("label", compute(var("tag"))),
            ]),
            b"\x02TXab",
        );
        assert_eq!(record_labels(&value), ["data", "label"]);
    }

    /// Without `$$`, a block that keeps one field is still a record of that field.
    #[test]
    fn record_daedalus_single_field_stays_record() {
        let value = decode_value(
            record_daedalus([("_len", Format::ANY_BYTE), ("only", Format::ANY_BYTE)]),
            b"\x01\x07",
        );
        assert_eq!(record_labels(&value), ["only"]);
    }

    /// `$$` yields its value alone, whatever named, local or discarded fields come before or
    /// after it.
    #[test]
    fn record_daedalus_result_field_alone() {
        let value = decode_value(
            record_daedalus([
                ("before", Format::ANY_BYTE),
                ("@local", Format::ANY_BYTE),
                ("$$", Format::ANY_BYTE),
                ("after", Format::ANY_BYTE),
                ("_tmp", Format::ANY_BYTE),
                ("@later", Format::ANY_BYTE),
                ("__pad", Format::ANY_BYTE),
            ]),
            b"abcdefg",
        );
        assert_eq!(value, doodle::decoder::Value::U8(b'c'));
    }

    /// `#x` keeps the field as `x`, so a kept field can start with `_`.
    #[test]
    fn record_daedalus_verbatim_label() {
        let value = decode_value(
            record_daedalus([("#_raw", Format::ANY_BYTE), ("#@at", Format::ANY_BYTE)]),
            b"ab",
        );
        assert_eq!(record_labels(&value), ["_raw", "@at"]);
    }

    /// A field and a later local of the same name: the field is the later binding, so it
    /// takes that value, and a second local shadows the first for the fields after it.
    #[test]
    fn record_daedalus_local_shadowed_by_field() {
        let value = decode_value(
            record_daedalus([
                ("@x", Format::ANY_BYTE),
                ("@x", Format::ANY_BYTE),
                ("y", compute(var("x"))),
                ("x", Format::ANY_BYTE),
            ]),
            b"abc",
        );
        let doodle::decoder::Value::Record(fields) = value else {
            panic!("expected a record, found {value:?}")
        };
        let fields: Vec<(String, doodle::decoder::Value)> = fields
            .into_iter()
            .map(|(l, v)| (l.to_string(), (*v.coerce_mapped_value()).clone()))
            .collect();
        assert_eq!(
            fields,
            [
                ("y".to_string(), doodle::decoder::Value::U8(b'b')),
                ("x".to_string(), doodle::decoder::Value::U8(b'c')),
            ]
        );
    }

    /// A local after a kept field of the same name is rejected, since the record would read
    /// the local's value for the field.
    #[test]
    #[should_panic(expected = "kept field `x` is bound again")]
    fn record_daedalus_field_shadowed_by_local() {
        record_daedalus([("x", Format::ANY_BYTE), ("@x", Format::ANY_BYTE)]);
    }

    /// Two `$$` fields are rejected.
    #[test]
    #[should_panic(expected = "both `$$`")]
    fn record_daedalus_two_result_fields() {
        record_daedalus([("$$", Format::ANY_BYTE), ("$$", Format::ANY_BYTE)]);
    }

    /// `skip_to` stops at the first offset where its format matches, including offset 0 and
    /// after a partial match, and fails if there is no such offset. The format is the one
    /// `pdf.main` skips to, whose trailing `number` needs unbounded lookahead.
    #[test]
    fn skip_to_finds_first_match() {
        let long = [vec![b'x'; 1000], b"%PDF-7".to_vec()].concat();
        let cases: &[(&[u8], bool)] = &[
            (b"%PDF-1.7", true),
            (b"garbage\n%PDF-4", true),
            (b"%PDF%PDF-2", true),
            (b"%PDF-", false),
            (b"no header here", false),
            (b"", false),
            (&long, true),
        ];
        let mut module = FormatModule::new();
        let number = PdfModule::new(&mut module).number();
        check_skip_to(
            &mut module,
            monad_seq(is_bytes(b"%PDF-"), number.call()),
            cases,
        );
    }
}
