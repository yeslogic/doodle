//! Helpers and glue-code for sanitization, validation, and tokenization of identifiers
//! (lifetimes, generic type parameters, variable names, type-namees, function names, and
//! decoder-function suffixes).
use crate::Label;

struct RustKeyword;

impl RustKeyword {
    /// 'strict' keywords
    ///
    /// C.f. [rust reference](https://doc.rust-lang.org/reference/keywords.html#r-lex.keywords.strict.syntax)
    ///
    /// Sorted (by byte-order), as [`RustKeyword::dodge`] relies on binary search.
    pub const STRICT: [&str; 39] = [
        "Self", "_", "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else",
        "enum", "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod",
        "move", "mut", "pub", "ref", "return", "self", "static", "struct", "super", "trait",
        "true", "type", "unsafe", "use", "where", "while",
    ];

    /// 'reserved' keywords
    ///
    /// C.f. [rust reference](https://doc.rust-lang.org/reference/keywords.html#r-lex.keywords.reserved.syntax)
    pub const RESERVED: [&str; 14] = [
        "abstract", "become", "box", "do", "final", "gen", "macro", "override", "priv", "try",
        "typeof", "unsized", "virtual", "yield",
    ];

    pub const RESERVED_RAW: [&str; 5] = ["_", "crate", "self", "Self", "super"];

    /// Takes a plain identifier-string originating in a format declaration (i.e. not part of the codegen engine
    /// or [`model`](crate::codegen::model)) and prepends a `r#` (raw identifer prefix) if it is a verbatim-match
    /// for a strict or reserved keyword.
    ///
    /// # Notes
    ///
    /// [Weak keywords](https://doc.rust-lang.org/reference/keywords.html#r-lex.keywords.weak.syntax)
    /// (e.g. `raw`, `union`) are valid identifiers wherever codegen emits them, and are therefore left as-is.
    ///
    /// [Reserved raw identifiers](https://doc.rust-lang.org/reference/identifiers.html#railroad-RESERVED_RAW_IDENTIFIER)
    /// are preserved as-is because their raw-idents are always invalid, whereas their unchanged forms are theoretically valid.
    /// When called on any of these, a log-warning will be emitted.
    pub(crate) fn dodge(input: Label) -> Label {
        // cascading search for `ident` among the strict and reserved rust keywords
        // if found in STRICT, a secondary lookup within RESERVED_RAW (a subset of STRICT) is used to avoid constructing invalid raw-identifiers
        // while simultaneously logging the bad identifer at the 'warning' level

        // Ok(_) means 'raw-eligible keyword', Err(_) means 'non-keyword or reserved-raw-keyword'
        let res_kw = Self::STRICT.binary_search(&input.as_ref()).and_then(
            |ix| if Self::RESERVED_RAW.contains(&input.as_ref()) {
                    // `_` is the wildcard pattern/binding, and is routinely emitted as-is by design
                    if input != "_" {
                        log::warn!(
                            "[codegen::ident]: RustKeyword::dodge passthrough on reserved-raw keyword `{}`",
                            input
                        );
                    }
                    Err(ix)
                } else {
                    Ok(ix)
                }
        ).or_else(
            |_| Self::RESERVED.binary_search(&input.as_ref()));

        if res_kw.is_ok() {
            Label::from(format!("r#{input}"))
        } else {
            input
        }
    }
}

/// Sanitizes a user-provided string into a valid Rust identifier.
///
/// Crucially, this function is invariant and deterministic, so any two instances
/// of a common pre-image will always yield identical images, both within each
/// run of the code-generation phase and between such runs.
///
/// # Panics
///
/// Will panic if called on the empty string.
pub(crate) fn sanitize_label(label: &Label, is_standalone: bool) -> Label {
    debug_assert_ne!(label.len(), 0, "sanitize_label called on empty string");
    let ident = if label.chars().enumerate().all(|(ix, c)| is_valid(ix, c)) {
        label.clone()
    } else {
        let replaced = replace_bad(label.as_ref());
        // only invalid characters: `_` would be the wildcard, which cannot be read back, so spell
        // out each character's codepoint instead (e.g. `-` as `_2d`, `!!` as `_21_21`)
        let all_invalid = replaced == "_";
        let ret = if all_invalid {
            Label::from(
                label
                    .chars()
                    .map(|c| format!("_{:x}", c as u32))
                    .collect::<String>(),
            )
        } else {
            Label::from(replaced)
        };
        // conventional separators in format-names are remapped silently; anything else is unexpected
        if all_invalid
            || label
                .chars()
                .enumerate()
                .any(|(ix, c)| !is_valid(ix, c) && !is_silent_remap(c))
        {
            log::warn!(
                "[codegen::ident]: sanitize_label rewrote invalid identifier `{label}` as `{ret}`"
            );
        }
        ret
    };
    if is_standalone {
        RustKeyword::dodge(ident)
    } else {
        ident
    }
}

/// Returns `true` if the given character at the given index is valid in general Rust-compatible identifiers
///
/// Permits `_` and ascii letters (either case) in every position, and ASCII digits everywhere but the first character.
pub(super) fn is_valid(ix: usize, c: char) -> bool {
    match c {
        '_' | 'a'..='z' | 'A'..='Z' => true,
        '0'..='9' => ix != 0,
        _ => false,
    }
}

/// Returns `true` for characters that are conventionally used as separators in format-names
/// (e.g. `pdf.xref-stream`), and whose remapping to `_` by [`replace_bad`] warrants no warning.
///
/// Leading ASCII digits are likewise prefixed with `_` silently.
fn is_silent_remap(c: char) -> bool {
    matches!(c, '-' | '.' | ' ' | '\t' | '0'..='9')
}

/// Sanitizes a given identifier by replacing all runs of one or more disallowed characters with a single underscore,
/// and preceding any initial ASCII digits with a leading underscore
pub(super) fn replace_bad(input: &str) -> String {
    let mut ret = String::new();
    let mut dashed = false;
    for c in input.chars() {
        if c.is_ascii_digit() && ret.is_empty() {
            // push '_' before pushing `c` when `c` is a digit
            ret.push('_');
            ret.push(c);
            dashed = false;
        } else if is_valid(ret.len(), c) {
            // push all valid characters and clear `dashed`
            ret.push(c);
            dashed = false;
        } else if !dashed {
            // when we haven't just inserted '_', insert '_' instead of any invalid character
            ret.push('_');
            dashed = true;
        }
    }
    ret
}

/// Name of a user-declarable lifetime, stored without its leading `'` (which is supplied when printed).
///
/// The built-in lifetimes `'static` and `'_` are not representable, as they cannot be declared;
/// they are instead [`RustLt::Static`](super::RustLt::Static) and [`RustLt::Wild`](super::RustLt::Wild).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct LtIdent(Label);

impl LtIdent {
    /// Constructs a lifetime identifier from a name, with or without its leading `'`.
    ///
    /// # Panics
    ///
    /// In debug builds, panics if the name is empty or names a built-in lifetime (`static` or `_`).
    pub(crate) fn new(name: impl Into<Label>) -> Self {
        let name: Label = name.into();
        let name = match name.strip_prefix('\'') {
            Some(bare) => Label::from(bare.to_owned()),
            None => name,
        };
        debug_assert!(
            !matches!(name.as_ref(), "" | "_" | "static"),
            "LtIdent::new: `'{name}` is not a declarable lifetime"
        );
        LtIdent(name)
    }

    /// Returns the name of this lifetime, without its leading `'`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn name(&self) -> &Label {
        &self.0
    }

    /// Renders this lifetime as a token (with its leading `'`).
    ///
    /// The name is sanitized as a standalone identifier, so that keywords are emitted as raw
    /// lifetimes (`'r#<keyword>`) and invalid names are rewritten rather than emitted verbatim.
    pub(super) fn render(&self) -> String {
        format!("'{}", sanitize_label(&self.0, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyword_tables_are_sorted() {
        assert!(RustKeyword::STRICT.is_sorted());
        assert!(RustKeyword::RESERVED.is_sorted());
    }

    #[test]
    fn lt_ident_render() {
        let render = |s: &'static str| LtIdent::new(s).render();
        assert_eq!(render("input"), "'input");
        assert_eq!(render("'input"), "'input");
        assert_eq!(render("fn"), "'r#fn");
        assert_eq!(render("a-b"), "'a_b");
        assert_eq!(render("0a"), "'_0a");
        assert_eq!(render("raw"), "'raw");
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "not a declarable lifetime")]
    fn lt_ident_rejects_static() {
        let _ = LtIdent::new("'static");
    }

    #[test]
    fn sanitize_label_dodges_only_standalone() {
        let sanitize =
            |s: &'static str, standalone| sanitize_label(&Label::Borrowed(s), standalone);
        assert_eq!(sanitize("type", true), "r#type");
        assert_eq!(sanitize("type", false), "type");
        assert_eq!(sanitize("Self", true), "Self");
        assert_eq!(sanitize("raw", true), "raw");
        assert_eq!(sanitize("union", true), "union");
        assert_eq!(sanitize("a.b", true), "a_b");
        assert_eq!(sanitize("try_sub!", true), "try_sub_");
    }

    /// A label made only of invalid characters must not sanitize to the wildcard `_`, which
    /// cannot be read back; a label that is `_` itself stays the wildcard.
    #[test]
    fn sanitize_label_never_invents_wildcard() {
        let sanitize = |s: &'static str| sanitize_label(&Label::Borrowed(s), true);
        assert_eq!(sanitize("_"), "_");
        for s in ["-", ".", "!!", "- ."] {
            let ident = sanitize(s);
            assert_ne!(ident, "_", "`{s}` sanitized to the wildcard");
            assert!(
                ident.chars().enumerate().all(|(ix, c)| is_valid(ix, c)),
                "{ident}"
            );
        }
        // distinct all-invalid labels stay distinct
        assert_ne!(sanitize("-"), sanitize("."));
    }
}
