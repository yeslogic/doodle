use std::collections::HashSet;
use std::num::NonZeroUsize;

use serde::Serialize;

use crate::{Bounds, Expr, FixedReadKind, IntoLabel, Label, StyleHint, TypeHint, ViewExpr};

use crate::FormatModule;
use crate::byte_set::ByteSet;
use crate::pattern::Pattern;
use crate::record_fmt::RecordFormat;
use crate::recursion::RecursiveBounds;
use crate::validation::Condition;

/// The message of a [`Format::FailWith`], reported with the parse error it produces: for now a
/// fixed string, or none (as [`Format::Fail`] has).
///
/// Everything that carries a failure message, from `Format` through the interpreter's
/// `Decoder` and `DecodeErrorKind` to the code generator's intermediate forms, holds it as a
/// `FailMsg`, so that a richer message (such as one built from values, as DaeDaLus allows) can
/// replace this definition rather than every `Option<Label>` that happens to be one.
pub(crate) type FailMsg = Option<Label>;

/// Binary format descriptions
///
/// # Binary formats as regular expressions
///
/// Given a language of [regular expressions]:
///
/// ```text
/// r ∈ Regexp ::=
///   | ∅           empty set
///   | ε           empty byte string
///   | .           any byte
///   | b           literal byte
///   | r|r         alternation
///   | r r         concatenation
///   | r*          Kleene star
/// ```
///
/// We can use these to model a subset of our binary format descriptions:
///
/// ```text
/// ⟦ _ ⟧ : Format ⇀ Regexp
/// ⟦ Fail ⟧                                = ∅
/// ⟦ Byte({}) ⟧                            = ∅
/// ⟦ Byte(!{}) ⟧                           = .
/// ⟦ Byte({b}) ⟧                           = b
/// ⟦ Byte({b₀, ... bₙ}) ⟧                  = b₀ | ... | bₙ
/// ⟦ Union([]) ⟧                           = ∅
/// ⟦ Union([(l₀, f₀), ..., (lₙ, fₙ)]) ⟧    = ⟦ f₀ ⟧ | ... | ⟦ fₙ ⟧
/// ⟦ Tuple([]) ⟧                           = ε
/// ⟦ Tuple([f₀, ..., fₙ]) ⟧                = ⟦ f₀ ⟧ ... ⟦ fₙ ⟧
/// ⟦ Repeat(f) ⟧                           = ⟦ f ⟧*
/// ⟦ Repeat1(f) ⟧                          = ⟦ f ⟧ ⟦ f ⟧*
/// ⟦ RepeatCount(n, f) ⟧                   = ⟦ f ⟧ ... ⟦ f ⟧
///                                           ╰── n times ──╯
/// ```
///
/// Note that the data dependency present in record formats means that these
/// formats no longer describe regular languages.
///
/// [regular expressions]: https://en.wikipedia.org/wiki/Regular_expression#Formal_definition
#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
#[serde(tag = "tag", content = "data")]
pub enum Format {
    /// Reference to a top-level item
    ItemVar(usize, Vec<Expr>, Vec<ViewExpr>), // FIXME - do the exprs here need type(+) info?
    /// Reference to a format within the same recursive batch-definition, given by batch-local index
    /// (`0` is the first format in the batch, or "self" when the batch has only one member).
    ///
    /// Construction-time sugar only: written literally by a caller of `FormatModule::define_batch_recvar`
    /// to allow formats to refer to one another even before they are assigned `ItemVar` levels;
    /// during this registration, `RecVar` is invariably converted to the proper `ItemVar` before
    /// it  is stored in the module, so it should never appear in a `Format` after that point.
    ///
    /// This Format has no individual semantics and it should be treated as an unsupported value
    /// anywhere other than `define_batch_recvar`.
    RecVar(usize),
    /// A format that never matches, with an optional message saying why (as DaeDaLus
    /// `Fail <msg>`), which is reported with the resulting parse error.
    ///
    /// [`Format::Fail`] is the form without a message; [`Format::fail_with`] constructs one with.
    FailWith(FailMsg),
    /// Matches if the end of the input has been reached
    EndOfInput,
    /// Skips bytes if necessary to align the current offset to a multiple of N
    ///
    /// `N` is `NonZeroUsize` rather than `usize` so that "align to a multiple of 0" (which has no
    /// valid interpretation) is unrepresentable, rather than a panic/error to be caught downstream.
    /// Construct via [`Format::align`] to convert from a plain `usize` at the single point where
    /// that (necessarily fallible) conversion has to happen.
    Align(NonZeroUsize),
    /// Matches a byte in the given byte set
    Byte(ByteSet),
    /// Wraps the value from the inner format in a variant
    Variant(Label, Box<Format>),
    /// Matches the union of all the formats, which must have the same type
    Union(Vec<Format>),
    /// Nondeterministic unions, where the formats are not mutually exclusive
    UnionNondet(Vec<Format>),
    /// Matches a sequence of concatenated formats
    Tuple(Vec<Format>),
    /// Matches a fixed-length sequence of homogeneously-typed formats
    Sequence(Vec<Format>),
    /// Repeat a format zero-or-more times
    Repeat(Box<Format>),
    /// Repeat a format one-or-more times
    Repeat1(Box<Format>),
    /// Repeat a format an exact number of times
    RepeatCount(Box<Expr>, Box<Format>),
    /// Repeat a format at least N and at most M times
    ///
    /// The bounds are held in a [`RepeatRange`], which guarantees `N <= M` by construction.
    RepeatBetween(RepeatRange, Box<Format>),
    /// Repeat a format until a condition is satisfied by its last item (condition is only checked post-append)
    RepeatUntilLast(Box<Expr>, Box<Format>),
    /// Repeat a format until a condition is satisfied by the sequence (condition is only checked post-append)
    RepeatUntilSeq(Box<Expr>, Box<Format>),
    /// Repeat a format until a condition is satisfied by a tuple constructed from a left-fold accumulator and the sequence, returning both
    /// `AccumUntil :: ((A, [T]) -> bool) -> ((A, T) -> A) -> A -> Vt(A) -> T -> (A, [T])`
    AccumUntil(Box<Expr>, Box<Expr>, Box<Expr>, TypeHint, Box<Format>),
    /// Apply a parametric format for each element of a sequence-typed Expr using a fused lambda binding
    ForEach(Box<Expr>, Label, Box<Format>),
    /// Parse a format if and only if the given expression evaluates to true, otherwise skip
    Maybe(Box<Expr>, Box<Format>),
    /// Parse a format without advancing the stream position afterwards
    Peek(Box<Format>),
    /// Attempt to parse a format and fail if it succeeds
    PeekNot(Box<Format>),
    /// Restrict a format to a sub-stream of a given number of bytes (skips any leftover bytes in the sub-stream)
    Slice(Box<Expr>, Box<Format>),
    /// Parse bitstream
    Bits(Box<Format>),
    /// Matches a format at a byte offset relative to the given base address
    WithRelativeOffset(Box<Expr>, Box<Expr>, Box<Format>),
    /// Map a value with a lambda expression
    Map(Box<Format>, Box<Expr>),
    /// Assert that a boolean condition (as a lambda) holds on a value
    Where(Box<Format>, Condition),
    /// Compute a value
    Compute(Box<Expr>),
    /// Let binding
    Let(Label, Box<Expr>, Box<Format>),
    /// Pattern match on an expression
    Match(Box<Expr>, Vec<(Pattern, Format)>),
    /// Format generated dynamically
    Dynamic(Label, DynFormat, Box<Format>),
    /// Apply a dynamic format from a named variable in the scope
    Apply(Label),
    /// Current byte-offset relative to start-of-buffer
    // NOTE - default valuetype ascription in absence of any contextual constraints is U64
    Pos,
    /// Skip the remainder of the stream, up until the end of input or the last available byte within a Slice
    SkipRemainder,
    /// Skip positions (bytes, or bits inside [`Format::Bits`]) up to the first offset at which
    /// the format matches, then parse it there
    ///
    /// Yields `(count, value)`: the number of positions skipped before the match, and the value
    /// of the format parsed there. `count` is typed as [`Format::Pos`] is (an unsigned integer
    /// defaulting to 64 bits).
    ///
    /// Equivalent to `S := UnionNondet[f, ANY_BYTE ~ S]` (with `count` incremented per skipped
    /// position; inside `Bits`, `ANY_BYTE` reads one bit), but decoded by iteration rather than
    /// recursion, so neither the number of positions skipped nor the lookahead of `f` is bounded.
    ///
    /// # Policy: style-hints on projections
    ///
    /// When `f` is ASCII-hinted ([`StyleHint::AsciiStr`] or [`StyleHint::AsciiChar`]) and only the
    /// parsed value is kept (`count` is projected away, by [`Format::Map`] or by
    /// [`Format::LetFormat`] into [`Format::Compute`]), the hint must be on the projection as a
    /// whole. [`transfer_hint`](crate::helper::transfer_hint) moves it there:
    ///
    /// ```text
    /// transfer_hint(f, |f, h| h(map(SkipTo(f), lambda("x", tuple_proj(var("x"), 1)))))
    /// ```
    ///
    /// A hint inside the definition of a [`FormatRef`](crate::FormatRef) can't be seen from a call
    /// to it, so must be repeated on the call.
    ///
    /// The hint on `f` describes the second element of the tuple, and is not visible through the
    /// projection: without the outer hint, the value prints as raw bytes.
    SkipTo(Box<Format>),
    /// Given an expression corresponding to a byte-sequence, decode it again using the provided Format. This can be used to reparse the initial decode of formats that output `Vec<u8>` or similar
    DecodeBytes(Box<Expr>, Box<Format>),
    /// Process one format, bind the result to a label, and process a second format, discarding the result of the first
    LetFormat(Box<Format>, Label, Box<Format>),
    /// Process one format without capturing the resultant value, and then process the a second format as normal
    MonadSeq(Box<Format>, Box<Format>),
    /// Encapsulation of a Format with a structurally significant artifact of what it represents or how it was constructed
    Hint(StyleHint, Box<Format>),
    /// Wrap the result of `format` in `Some` if `Some(format)`, yield `None` if `None`
    LiftedOption(Option<Box<Format>>),
    // SECTION - APM-backing formats
    /// Binds a View to the specfied label and processes a format in the ensuing context
    LetView(Label, Box<Format>),
    /// Using a ViewExpr, apply a View-based parse or capture
    WithView(ViewExpr, ViewFormat),
    /// Parses a given format within the context of a View
    ParseFromView(ViewExpr, Box<Format>),
    // !SECTION
    // Include a format in the tree as a placeholder, without ever processing it
    Phantom(Box<Format>),
    /// Parse a format but require it to be fully error-free, including formerly non-critical errors
    #[cfg(feature = "format_enforce")]
    Enforce(Box<Format>),
    /// Parse a format but downgrade any errors it produces to warnings, evaluating the provided expr to produce a fallback value if it has already failed
    Permit(Box<Format>, Box<Expr>),
}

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

/// Inclusive bounds `min..=max` on the number of repetitions in a [`Format::RepeatBetween`].
///
/// The bounds are required to be constant so that `MatchTree` construction can compute exact
/// lookahead patterns for the repetition, and `min <= max` is upheld by construction (see
/// [`RepeatRange::new`]), rather than being checked (or panicking) downstream.
///
/// The fields are private so that the representation can change later (e.g. to admit
/// non-constant bounds) without disturbing consumers that only use the accessor methods.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize)]
pub struct RepeatRange {
    min: u32,
    max: u32,
}

impl RepeatRange {
    /// Returns a `RepeatRange` for `min..=max`, or `None` if `min > max`.
    pub const fn new(min: u32, max: u32) -> Option<Self> {
        if min <= max {
            Some(Self { min, max })
        } else {
            None
        }
    }

    /// Minimum number of repetitions (inclusive)
    pub const fn min(&self) -> usize {
        self.min as usize
    }

    /// Maximum number of repetitions (inclusive)
    pub const fn max(&self) -> usize {
        self.max as usize
    }

    /// Bounds on the number of repetitions
    pub(crate) fn bounds(&self) -> Bounds {
        Bounds::new(self.min(), self.max())
    }
}

impl std::fmt::Display for RepeatRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}..={}", self.min, self.max)
    }
}

/// How a format, as the head of a `Next::Cat(format, next)` continuation, affects the `MatchTree`
/// walk of that continuation. Used by `Next::cat`/`Next::sequence` to drop wrappers that add
/// nothing, so equivalent continuations share `decoder_map`'s `(level, next)` cache key.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LookaheadEffect {
    /// The walk reduces to walking `next`: no bytes consumed, no constraint on what follows.
    Transparent,
    /// The walk accepts without consulting `next` (`EndOfInput`), so it is the same as walking
    /// `Next::Empty`.
    Terminal,
    /// Anything else, including zero-width formats that constrain lookahead (`Peek`, `PeekNot`,
    /// `Fail`).
    Opaque,
}

impl LookaheadEffect {
    /// The effect of a sequence of formats, given each element's effect in order: the first
    /// element that isn't transparent decides, and an empty or all-transparent sequence is
    /// transparent.
    pub(crate) fn of_sequence(effects: impl IntoIterator<Item = LookaheadEffect>) -> Self {
        effects
            .into_iter()
            .find(|e| *e != LookaheadEffect::Transparent)
            .unwrap_or(LookaheadEffect::Transparent)
    }
}

impl Format {
    /// A format that never matches, without a message (see [`Format::FailWith`]).
    #[allow(non_upper_case_globals)]
    pub const Fail: Self = Format::FailWith(None);

    /// A format that never matches, reporting `message` as the reason (see [`Format::FailWith`]).
    pub fn fail_with(message: impl IntoLabel) -> Self {
        Format::FailWith(Some(message.into()))
    }

    pub const EMPTY: Format = Format::Tuple(Vec::new());

    pub const ANY_BYTE: Format = Format::Byte(ByteSet::full());

    pub fn alts<Name: IntoLabel>(fields: impl IntoIterator<Item = (Name, Format)>) -> Format {
        Format::Union(
            fields
                .into_iter()
                .map(|(label, format)| Format::Variant(label.into(), Box::new(format)))
                .collect(),
        )
    }

    pub(crate) fn to_record_format(&self) -> RecordFormat<'_> {
        RecordFormat::try_from(self).unwrap()
    }

    /// Old-style record where every field is preserved and the constructed record uses the same names as the individual parse-bindings.
    pub fn record<Name: IntoLabel, I>(fields: I) -> Format
    where
        I: IntoIterator<Item = (Name, Format), IntoIter: DoubleEndedIterator>,
    {
        // NOTE - reverse-order so `.pop()` removes the earliest remaining entry
        let mut rev_fields = fields
            .into_iter()
            .rev()
            .map(|(name, format)| (Some((name, true)), format))
            .collect::<Vec<(Option<(Name, bool)>, Format)>>();
        let accum = Vec::with_capacity(rev_fields.len());
        Format::Hint(
            StyleHint::Record { old_style: true },
            Box::new(Format::__chain_record(accum, &mut rev_fields)),
        )
    }

    pub(crate) fn __chain_record<Name: IntoLabel>(
        mut captured: Vec<(Label, Expr)>,
        remaining: &mut Vec<(Option<(Name, bool)>, Format)>,
    ) -> Format {
        if remaining.is_empty() {
            if captured.is_empty() {
                // NOTE - avoid constructing 'empty records' by returning a unit
                Format::Compute(Box::new(Expr::UNIT))
            } else {
                Format::Compute(Box::new(Expr::Record(captured)))
            }
        } else {
            let this = remaining.pop().unwrap();
            let (label, format) = this;
            match label {
                None => Format::MonadSeq(
                    Box::new(format),
                    Box::new(Format::__chain_record(captured, remaining)),
                ),
                Some((name, is_persist)) => {
                    let name: Label = name.into();
                    if is_persist {
                        captured.push((name.clone(), Expr::Var(name.clone())));
                    }
                    Format::LetFormat(
                        Box::new(format),
                        name,
                        Box::new(Format::__chain_record(captured, remaining)),
                    )
                }
            }
        }
    }

    pub(crate) fn __chain_record_mono<Name: IntoLabel>(
        mut capture: Option<(Label, Expr)>,
        remaining: &mut Vec<(Option<(Name, bool)>, Format)>,
    ) -> Format {
        if remaining.is_empty() {
            match capture {
                None => unreachable!("promised single field-return, found nothing"),
                Some((_, expr)) => Format::Compute(Box::new(expr)),
            }
        } else {
            let this = remaining.pop().unwrap();
            let (label, format) = this;
            match label {
                None => Format::MonadSeq(
                    Box::new(format),
                    Box::new(Format::__chain_record_mono(capture, remaining)),
                ),
                Some((name, is_persist)) => {
                    let name: Label = name.into();
                    if is_persist {
                        match capture.replace((name.clone(), Expr::Var(name.clone()))) {
                            None => (),
                            Some(old) => {
                                unreachable!("bad capture state: old: {:?}, new: {:?})", old, name)
                            }
                        }
                    }
                    Format::LetFormat(
                        Box::new(format),
                        name,
                        Box::new(Format::__chain_record_mono(capture, remaining)),
                    )
                }
            }
        }
    }

    /// Processes an arbitrary sequence of field-like Formats (which may or may not be named) in the order they are provided,
    /// and then processes a final Format which may have data-depenencies on any variables captured along the way.
    ///
    /// Designed to support [`pseudo_record`](crate::helper::pseudo_record), which mimics the operation of
    /// standard record-processing but doesn't construct a record from the field-like formats that are given
    /// names.
    pub fn chaining<Name: IntoLabel>(
        formats: impl IntoIterator<Item = (Option<Name>, Format), IntoIter: DoubleEndedIterator>,
        format: Format,
    ) -> Format {
        let mut remaining = formats.into_iter().rev().collect::<Vec<_>>();
        Format::__chain_format(&mut remaining, format)
    }

    pub(crate) fn __chain_format<Name: IntoLabel>(
        remaining: &mut Vec<(Option<Name>, Format)>,
        ret: Format,
    ) -> Format {
        if remaining.is_empty() {
            ret
        } else {
            let this = remaining.pop().unwrap();
            let (label, format) = this;
            match label {
                None => Format::MonadSeq(
                    Box::new(format),
                    Box::new(Format::__chain_format(remaining, ret)),
                ),
                Some(name) => {
                    let name: Label = name.into();
                    Format::LetFormat(
                        Box::new(format),
                        name,
                        Box::new(Format::__chain_format(remaining, ret)),
                    )
                }
            }
        }
    }

    /// Returns `true` if the format will always match zero bytes, i.e. it is non-productive.
    ///
    /// This is a conservative approximation: some formats that can match zero bytes in some cases but not others may return `false` here.
    ///
    /// Test-only since `Next::cat` switched to [`Self::lookahead_effect`].
    #[cfg(test)]
    pub(crate) fn is_nonproductive(&self, module: &FormatModule) -> bool {
        // NOTE - this is a placeholder but the logic itself is sound; we only need to reimplement if we want more precision
        self.match_bounds(module).as_exact() == Some(0)
    }

    /// How `self`, as the head of a `Next::Cat(self, next)` continuation, affects the `MatchTree`
    /// walk of that continuation; see [`LookaheadEffect`].
    ///
    /// Merely matching zero bytes is not enough to be transparent: `Peek`, `PeekNot` and `Fail`
    /// match zero bytes but constrain lookahead. Conservative: `ItemVar` is not descended into, so
    /// a named zero-width format is [`LookaheadEffect::Opaque`]. Stops at the first node that
    /// isn't transparent.
    pub(crate) fn lookahead_effect(&self) -> LookaheadEffect {
        match self {
            Format::Compute(_)
            | Format::Pos
            | Format::Phantom(_)
            | Format::DecodeBytes(..)
            | Format::ParseFromView(..)
            | Format::WithView(..)
            | Format::LiftedOption(None) => LookaheadEffect::Transparent,
            Format::EndOfInput => LookaheadEffect::Terminal,
            Format::Variant(_, f)
            | Format::Map(f, _)
            | Format::Where(f, _)
            | Format::Let(_, _, f)
            | Format::LetView(_, f)
            | Format::Permit(f, _)
            | Format::Dynamic(_, _, f)
            | Format::Hint(_, f)
            | Format::LiftedOption(Some(f)) => f.lookahead_effect(),
            #[cfg(feature = "format_enforce")]
            Format::Enforce(f) => f.lookahead_effect(),
            Format::Tuple(fs) | Format::Sequence(fs) => {
                LookaheadEffect::of_sequence(fs.iter().map(Format::lookahead_effect))
            }
            Format::MonadSeq(f0, f) | Format::LetFormat(f0, _, f) => {
                LookaheadEffect::of_sequence([f0.lookahead_effect(), f.lookahead_effect()])
            }
            _ => LookaheadEffect::Opaque,
        }
    }
}

impl Format {
    /// Constructs a [`Format::Align`] from a plain `n`.
    ///
    /// This function is the only site where the fallible `usize`-to-`NonZeroUsize` conversion happens.
    ///
    /// # Panics
    ///
    /// Panics if `n == 0`. `Format::Align(0)` has no valid interpretation and it can only be constructed
    /// at time of format registration, as the format itself takes a compile-time constant value for
    /// its argument (as opposed to an `Expr`). Encountering this panic will always be a symptom of an
    /// implementation bug and never an accidental operation over non-conformant binary data at runtime.
    pub fn align(n: usize) -> Format {
        Format::Align(
            NonZeroUsize::new(n).expect("Format::align: alignment modulus must be nonzero"),
        )
    }

    /// Conservative bounds for number of byte-positions advanced after a format is matched (i.e. parsed)
    pub(crate) fn match_bounds(&self, module: &FormatModule) -> Bounds {
        self.match_bounds_recursive(module, &mut HashSet::new())
            .into_bounds()
    }

    /// Returns `true` if `self` has a non-recursive base-case that can be reached after processing
    /// a finite number of input bytes.
    ///
    /// Uses the `open`-set tracking of [`Format::match_bounds_recursive`] to avoid the need to perform a separate traversal;
    /// If that call returns a [`RecursiveBounds`] whose min is 'unresolved' (i.e. all derivations end up stuck in a recursive-format
    /// cycle), this method returns `false`.
    ///
    /// Otherwise, it returns `true`, indicating that the format is either non-recursive, or is a well-formed recursive definition
    /// with a reachable base-case.
    ///
    /// # Notes
    ///
    /// Called by [`define_batch_recvar`](FormatModule::define_batch_recvar)/[`define_batch_with`](FormatModule::define_batch_with) over every format
    /// in the recursive batch, to prevent silent acceptance of any format definition that can never terminate
    /// over finite-length input. If any definition within the batch fails this predicate, the registration
    /// method will panic.
    ///
    /// This check helps ensure that downstream `Format`-processing machinery
    /// (`MatchTree`/codegen) do not end up recursing indefinitely over a malformed recursive format that
    /// can never terminate.
    ///
    /// Indefinite-recursion and left-recursion are independent forms of invalidity, and the registration-time
    /// guard that requires this predicate to hold for all formats in a batch, does not replace
    /// the left-recursion guards that are enforced during `MatchTree` construction.
    pub(crate) fn has_reachable_base_case(&self, module: &FormatModule) -> bool {
        !self
            .match_bounds_recursive(module, &mut HashSet::new())
            .is_min_unresolved()
    }

    /// Internal helper for `match_bounds` that avoids infinite recursion for recursive formats.
    ///
    /// Takes an extra parameter, `open`, an open-set that is used to track which `ItemVar` levels
    /// have been crossed but not fully resolved. If called on `Format::ItemVar` with a level that
    /// happens to be in `open`, we are on a recursive path, so the result is
    /// [`RecursiveBounds::unresolved`] (unbounded, with a minimum that is not yet trustworthy)
    /// rather than recursing any further. See [`RecursiveBounds`] for how that gets resolved by
    /// an enclosing `Union`/`Match`/`Maybe`, if any.
    fn match_bounds_recursive(
        &self,
        module: &FormatModule,
        open: &mut HashSet<usize>,
    ) -> RecursiveBounds {
        match self {
            &Format::ItemVar(level, ..) => {
                crate::recursion::guarded_bounds(level, open, move |open| {
                    module
                        .get_format(level)
                        .match_bounds_recursive(module, open)
                })
            }
            Format::RecVar(_) => unreachable!(
                "Format::RecVar is rewritten to ItemVar at batch registration; never appears in a stored Format"
            ),
            Format::FailWith(_) => RecursiveBounds::exact(0),
            Format::EndOfInput => RecursiveBounds::exact(0),
            Format::SkipRemainder => RecursiveBounds::any(),
            // any number of skipped bytes, then a match of `f`
            Format::SkipTo(f) => RecursiveBounds::any() + f.match_bounds_recursive(module, open),
            Format::Align(n) => RecursiveBounds::new(0, n.get() - 1),
            Format::Byte(_) => RecursiveBounds::exact(1),
            Format::Variant(_label, f) => f.match_bounds_recursive(module, open),
            Format::Union(branches) | Format::UnionNondet(branches) => {
                let mut acc: Option<RecursiveBounds> = None;
                for f in branches {
                    let b = f.match_bounds_recursive(module, open);
                    acc = Some(acc.map_or(b, |a| a.union(b)));
                }
                acc.unwrap()
            }
            Format::Repeat(_) => RecursiveBounds::any(),
            Format::Repeat1(f) => f.match_bounds_recursive(module, open) * Bounds::at_least(1),
            Format::RepeatCount(expr, f) => f.match_bounds_recursive(module, open) * expr.bounds(),
            Format::RepeatBetween(range, f) => {
                f.match_bounds_recursive(module, open) * range.bounds()
            }
            Format::RepeatUntilLast(_, f) => {
                f.match_bounds_recursive(module, open) * Bounds::at_least(1)
            }
            Format::RepeatUntilSeq(_, _f) | Format::AccumUntil(.., _f) => RecursiveBounds::any(),
            Format::Maybe(_, f) => {
                RecursiveBounds::exact(0).union(f.match_bounds_recursive(module, open))
            }
            Format::Peek(_) => RecursiveBounds::exact(0),
            Format::PeekNot(_) => RecursiveBounds::exact(0),
            Format::Slice(expr, _) => RecursiveBounds::resolved(expr.bounds()),
            Format::Bits(f) => f.match_bounds_recursive(module, open).bits_to_bytes(),
            Format::WithRelativeOffset(..) => RecursiveBounds::exact(0),
            Format::Map(f, _expr) => f.match_bounds_recursive(module, open),
            Format::Where(f, _expr) => f.match_bounds_recursive(module, open),
            Format::Compute(_) | Format::Pos => RecursiveBounds::exact(0),
            Format::Let(_name, _expr, f) => f.match_bounds_recursive(module, open),
            Format::LetView(_name, f) => f.match_bounds_recursive(module, open),
            Format::Match(_, branches) => {
                let mut acc: Option<RecursiveBounds> = None;
                for (_, f) in branches {
                    let b = f.match_bounds_recursive(module, open);
                    acc = Some(acc.map_or(b, |a| a.union(b)));
                }
                acc.unwrap()
            }
            Format::Dynamic(_name, _dynformat, f) => f.match_bounds_recursive(module, open),
            Format::Apply(_) => RecursiveBounds::at_least(1),
            // FIXME - do we have any way of approximating this better?
            Format::ForEach(_expr, _lbl, _f) => RecursiveBounds::any(),
            // NOTE - because we are parsing a sequence of bytes, we do not interact with the actual buffer
            Format::DecodeBytes(_bytes, _f) => RecursiveBounds::exact(0),
            Format::LetFormat(first, _, second) | Format::MonadSeq(first, second) => {
                first.match_bounds_recursive(module, open)
                    + second.match_bounds_recursive(module, open)
            }
            Format::Permit(inner, ..) | Format::Hint(.., inner) => {
                inner.match_bounds_recursive(module, open)
            }
            #[cfg(feature = "format_enforce")]
            Format::Enforce(inner) => inner.match_bounds_recursive(module, open),
            Format::LiftedOption(opt) => match opt {
                None => RecursiveBounds::exact(0),
                Some(f) => f.match_bounds_recursive(module, open),
            },
            Format::Sequence(fmts) | Format::Tuple(fmts) => {
                let mut total = RecursiveBounds::exact(0);
                for fmt in fmts {
                    let bounds = fmt.match_bounds_recursive(module, open);
                    total = total + bounds;
                }
                total
            }
            Format::WithView(_v_expr, vf) => match vf {
                ViewFormat::CaptureBytes(_len) => RecursiveBounds::exact(0),
                ViewFormat::ReadArray(_len, _kind) => RecursiveBounds::exact(0),
                ViewFormat::ReifyView => RecursiveBounds::exact(0),
            },
            Format::ParseFromView(_v_expr, _inner) => RecursiveBounds::exact(0),
            Format::Phantom(_) => RecursiveBounds::exact(0),
        }
    }

    /// Conservative bounds for number of bytes that may be read in order to fully parse the given Format, regardless of how many
    /// are consumed as opposed to being left untouched in the buffer.
    pub(crate) fn lookahead_bounds(&self, module: &FormatModule) -> Bounds {
        self.lookahead_bounds_recursive(module, &mut HashSet::new())
            .into_bounds()
    }

    /// Analog of [`match_bounds_recursive`](Self::match_bounds_recursive) for [`lookahead_bounds`](Self::lookahead_bounds)
    fn lookahead_bounds_recursive(
        &self,
        module: &FormatModule,
        open: &mut HashSet<usize>,
    ) -> RecursiveBounds {
        match self {
            &Format::ItemVar(level, ..) => {
                crate::recursion::guarded_bounds(level, open, move |open| {
                    module
                        .get_format(level)
                        .lookahead_bounds_recursive(module, open)
                })
            }
            Format::RecVar(_) => unreachable!(
                "Format::RecVar is rewritten to ItemVar at batch registration; never appears in a stored Format"
            ),
            Format::FailWith(_) => RecursiveBounds::exact(0),
            Format::EndOfInput => RecursiveBounds::exact(0),
            // NOTE - for PeekNot purposes it is not fully clear how to treat SkipRemainder, but we want to mirror the behavior of `Repeat(Byte)`
            Format::SkipRemainder => RecursiveBounds::any(),
            // `f` is attempted at every offset up to the one where it matches, so any byte may be read
            Format::SkipTo(f) => {
                RecursiveBounds::any() + f.lookahead_bounds_recursive(module, open)
            }
            Format::Align(n) => RecursiveBounds::new(0, n.get() - 1),
            Format::Byte(_) => RecursiveBounds::exact(1),
            Format::Variant(_label, f) => f.lookahead_bounds_recursive(module, open),
            Format::Union(branches) | Format::UnionNondet(branches) => {
                let mut acc: Option<RecursiveBounds> = None;
                for f in branches {
                    let b = f.lookahead_bounds_recursive(module, open);
                    acc = Some(acc.map_or(b, |a| a.union(b)));
                }
                acc.unwrap()
            }
            Format::Tuple(fields) => {
                let mut acc: Option<RecursiveBounds> = None;
                for f in fields {
                    let b = f.lookahead_bounds_recursive(module, open);
                    acc = Some(acc.map_or(b, |a| a + b));
                }
                acc.unwrap_or(RecursiveBounds::exact(0))
            }
            Format::Repeat(_) => RecursiveBounds::any(),
            // FIXME - do we have any way of approximating this better?
            Format::ForEach(_expr, _lbl, _f) => RecursiveBounds::any(),
            Format::Repeat1(f) => f.lookahead_bounds_recursive(module, open) * Bounds::at_least(1),
            Format::RepeatCount(expr, f) => {
                f.lookahead_bounds_recursive(module, open) * expr.bounds()
            }
            Format::RepeatBetween(range, f) => {
                f.lookahead_bounds_recursive(module, open) * range.bounds()
            }
            Format::RepeatUntilLast(_, f) => {
                f.lookahead_bounds_recursive(module, open) * Bounds::at_least(1)
            }
            Format::RepeatUntilSeq(_, _f) | Format::AccumUntil(.., _f) => RecursiveBounds::any(),
            Format::Maybe(_, f) => {
                RecursiveBounds::exact(0).union(f.lookahead_bounds_recursive(module, open))
            }
            Format::Peek(f) => f.lookahead_bounds_recursive(module, open),
            Format::PeekNot(f) => f.lookahead_bounds_recursive(module, open),
            Format::Slice(expr, _) => RecursiveBounds::resolved(expr.bounds()),
            Format::Bits(f) => f.lookahead_bounds_recursive(module, open).bits_to_bytes(),
            // REVIEW - do we have a way of approximating this better?
            Format::WithRelativeOffset(..) => RecursiveBounds::any(),
            Format::Map(f, _expr) => f.lookahead_bounds_recursive(module, open),
            Format::Where(f, _expr) => f.lookahead_bounds_recursive(module, open),
            Format::Compute(_) | Format::Pos => RecursiveBounds::exact(0),
            Format::Let(_name, _expr, f) => f.lookahead_bounds_recursive(module, open),
            Format::LetView(_name, f) => f.lookahead_bounds_recursive(module, open),
            Format::Match(_, branches) => {
                let mut acc: Option<RecursiveBounds> = None;
                for (_, f) in branches {
                    let b = f.lookahead_bounds_recursive(module, open);
                    acc = Some(acc.map_or(b, |a| a.union(b)));
                }
                acc.unwrap()
            }
            Format::Dynamic(_name, _dynformat, f) => f.lookahead_bounds_recursive(module, open),
            Format::Apply(_) => RecursiveBounds::at_least(1),
            Format::DecodeBytes(_bytes, _f) => RecursiveBounds::exact(0),
            // `f0` may read up to its own lookahead, or `f` may read up to its lookahead after `f0`'s match
            Format::MonadSeq(f0, f) | Format::LetFormat(f0, _, f) => f0
                .lookahead_bounds_recursive(module, open)
                .union(f.lookahead_bounds_recursive(module, open) + f0.match_bounds(module)),
            Format::Permit(f, _expr) => f.lookahead_bounds_recursive(module, open),
            #[cfg(feature = "format_enforce")]
            Format::Enforce(f) => f.lookahead_bounds_recursive(module, open),
            Format::Hint(_, f) => f.lookahead_bounds_recursive(module, open),
            Format::LiftedOption(opt) => match opt {
                None => RecursiveBounds::exact(0),
                Some(f) => f.lookahead_bounds_recursive(module, open),
            },
            Format::Sequence(fmts) => {
                let mut sum_match = Bounds::exact(0);
                let mut max_lookahead = RecursiveBounds::exact(0);
                for fmt in fmts.iter() {
                    max_lookahead = max_lookahead
                        .union(fmt.lookahead_bounds_recursive(module, open) + sum_match);
                    sum_match = sum_match + fmt.match_bounds(module);
                }
                max_lookahead
            }
            Format::WithView(_v_expr, vf) => match vf {
                ViewFormat::CaptureBytes(_len) => RecursiveBounds::exact(0),
                ViewFormat::ReadArray(_len, _kind) => RecursiveBounds::exact(0),
                ViewFormat::ReifyView => RecursiveBounds::exact(0),
            },
            Format::ParseFromView(_v_expr, _f) => RecursiveBounds::exact(0),
            Format::Phantom(_) => RecursiveBounds::exact(0),
        }
    }

    /// Returns `true` if the format could match the empty byte string
    pub(crate) fn is_nullable(&self, module: &FormatModule) -> bool {
        self.match_bounds(module).min == 0
    }

    /// Whether parsing `self` can reach a [`Format::Bits`] on the same stream, following calls to
    /// other levels. A `Bits` whose body can is rejected at registration, as the stream cannot
    /// enter bit mode while already in it (`ReadStream::enter_bits`).
    ///
    /// `DecodeBytes` parses a fresh byte stream and `Phantom` is never parsed, so neither is
    /// descended into. Every other sub-format is, whether or not it can be reached on any input.
    ///
    /// That includes the format under `ParseFromView`, as its view may have been taken in bit
    /// mode. Which mode a view is in is not tracked, so this is conservative: a `Bits` under a
    /// `ParseFromView` inside a `Bits` is rejected even when the view was taken in byte mode
    /// (outside the `Bits`), and would parse.
    ///
    /// `visited` holds the levels already walked in this query, so each is walked once.
    pub(crate) fn reaches_bits(&self, module: &FormatModule, visited: &mut HashSet<usize>) -> bool {
        let any = |fs: &[Format], visited: &mut HashSet<usize>| {
            fs.iter().any(|f| f.reaches_bits(module, visited))
        };
        match self {
            Format::Bits(_) => true,
            &Format::ItemVar(level, ..) => {
                visited.insert(level) && module.get_format(level).reaches_bits(module, visited)
            }
            Format::RecVar(_) => unreachable!(
                "Format::RecVar is rewritten to ItemVar at batch registration; never appears in a stored Format"
            ),
            Format::DecodeBytes(..) | Format::Phantom(_) => false,
            Format::FailWith(_)
            | Format::EndOfInput
            | Format::Align(_)
            | Format::Byte(_)
            | Format::Compute(_)
            | Format::Apply(_)
            | Format::Pos
            | Format::SkipRemainder
            | Format::WithView(..)
            | Format::LiftedOption(None) => false,
            Format::Union(fs)
            | Format::UnionNondet(fs)
            | Format::Tuple(fs)
            | Format::Sequence(fs) => any(fs, visited),
            Format::Match(_, branches) => branches
                .iter()
                .any(|(_, f)| f.reaches_bits(module, visited)),
            Format::LetFormat(f0, _, f1) | Format::MonadSeq(f0, f1) => {
                f0.reaches_bits(module, visited) || f1.reaches_bits(module, visited)
            }
            Format::Variant(_, f)
            | Format::Repeat(f)
            | Format::Repeat1(f)
            | Format::RepeatCount(_, f)
            | Format::RepeatBetween(_, f)
            | Format::RepeatUntilLast(_, f)
            | Format::RepeatUntilSeq(_, f)
            | Format::AccumUntil(.., f)
            | Format::ForEach(_, _, f)
            | Format::Maybe(_, f)
            | Format::Peek(f)
            | Format::PeekNot(f)
            | Format::Slice(_, f)
            | Format::WithRelativeOffset(_, _, f)
            | Format::Map(f, _)
            | Format::Where(f, _)
            | Format::Let(_, _, f)
            | Format::Dynamic(_, _, f)
            | Format::SkipTo(f)
            | Format::Hint(_, f)
            | Format::LiftedOption(Some(f))
            | Format::LetView(_, f)
            | Format::ParseFromView(_, f)
            | Format::Permit(f, _) => f.reaches_bits(module, visited),
            #[cfg(feature = "format_enforce")]
            Format::Enforce(f) => f.reaches_bits(module, visited),
        }
    }

    /// Rewrites every `Format::RecVar(ix)` in `self` to `Format::ItemVar(start + ix, vec![], vec![])`,
    /// recursively. Used exactly once, by `FormatModule::define_batch_recvar`, to desugar a
    /// batch member's body (written using batch-relative `RecVar` indices) into the real, absolute
    /// `ItemVar` references every other pass over `Format` expects to see - see `Format::RecVar`'s
    /// own doc comment.
    ///
    /// # Panics
    ///
    /// Panics if any `RecVar(ix)` has `ix >= len`, where `len` is the number of batch members:
    /// such an index would otherwise point past the batch, either out of bounds or at whatever
    /// unrelated format is registered at that level later. `len == 0` rejects every `RecVar`,
    /// which is how `FormatModule::define_batch_with` checks its builders' output.
    pub(crate) fn substitute_rec_var(self, start: usize, len: usize) -> Format {
        match self {
            Format::RecVar(ix) if len == 0 => panic!(
                "Format::RecVar({ix}) is only valid in the body of a `define_batch_recvar` member \
                 (in a `define_batch_with` builder, use the provided `FormatRef`s instead)"
            ),
            Format::RecVar(ix) => {
                assert!(
                    ix < len,
                    "Format::RecVar({ix}) is out of range for a recursive batch of {len} member(s)"
                );
                Format::ItemVar(start + ix, Vec::new(), Vec::new())
            }
            Format::ItemVar(level, args, views) => Format::ItemVar(level, args, views),
            Format::FailWith(msg) => Format::FailWith(msg),
            Format::EndOfInput => Format::EndOfInput,
            Format::Align(n) => Format::Align(n),
            Format::Byte(bs) => Format::Byte(bs),
            Format::Variant(label, f) => {
                Format::Variant(label, Box::new(f.substitute_rec_var(start, len)))
            }
            Format::Union(fs) => Format::Union(
                fs.into_iter()
                    .map(|f| f.substitute_rec_var(start, len))
                    .collect(),
            ),
            Format::UnionNondet(fs) => Format::UnionNondet(
                fs.into_iter()
                    .map(|f| f.substitute_rec_var(start, len))
                    .collect(),
            ),
            Format::Tuple(fs) => Format::Tuple(
                fs.into_iter()
                    .map(|f| f.substitute_rec_var(start, len))
                    .collect(),
            ),
            Format::Sequence(fs) => Format::Sequence(
                fs.into_iter()
                    .map(|f| f.substitute_rec_var(start, len))
                    .collect(),
            ),
            Format::Repeat(f) => Format::Repeat(Box::new(f.substitute_rec_var(start, len))),
            Format::Repeat1(f) => Format::Repeat1(Box::new(f.substitute_rec_var(start, len))),
            Format::RepeatCount(expr, f) => {
                Format::RepeatCount(expr, Box::new(f.substitute_rec_var(start, len)))
            }
            Format::RepeatBetween(range, f) => {
                Format::RepeatBetween(range, Box::new(f.substitute_rec_var(start, len)))
            }
            Format::RepeatUntilLast(cond, f) => {
                Format::RepeatUntilLast(cond, Box::new(f.substitute_rec_var(start, len)))
            }
            Format::RepeatUntilSeq(cond, f) => {
                Format::RepeatUntilSeq(cond, Box::new(f.substitute_rec_var(start, len)))
            }
            Format::AccumUntil(cond, acc, init, vt, f) => Format::AccumUntil(
                cond,
                acc,
                init,
                vt,
                Box::new(f.substitute_rec_var(start, len)),
            ),
            Format::ForEach(expr, lbl, f) => {
                Format::ForEach(expr, lbl, Box::new(f.substitute_rec_var(start, len)))
            }
            Format::Maybe(expr, f) => {
                Format::Maybe(expr, Box::new(f.substitute_rec_var(start, len)))
            }
            Format::Peek(f) => Format::Peek(Box::new(f.substitute_rec_var(start, len))),
            Format::PeekNot(f) => Format::PeekNot(Box::new(f.substitute_rec_var(start, len))),
            Format::Slice(expr, f) => {
                Format::Slice(expr, Box::new(f.substitute_rec_var(start, len)))
            }
            Format::Bits(f) => Format::Bits(Box::new(f.substitute_rec_var(start, len))),
            Format::WithRelativeOffset(base, off, f) => {
                Format::WithRelativeOffset(base, off, Box::new(f.substitute_rec_var(start, len)))
            }
            Format::Map(f, expr) => Format::Map(Box::new(f.substitute_rec_var(start, len)), expr),
            Format::Where(f, cond) => {
                Format::Where(Box::new(f.substitute_rec_var(start, len)), cond)
            }
            Format::Compute(expr) => Format::Compute(expr),
            Format::Let(name, expr, f) => {
                Format::Let(name, expr, Box::new(f.substitute_rec_var(start, len)))
            }
            Format::Match(expr, branches) => Format::Match(
                expr,
                branches
                    .into_iter()
                    .map(|(pat, f)| (pat, f.substitute_rec_var(start, len)))
                    .collect(),
            ),
            Format::Dynamic(name, dynf, f) => {
                Format::Dynamic(name, dynf, Box::new(f.substitute_rec_var(start, len)))
            }
            Format::Apply(name) => Format::Apply(name),
            Format::Pos => Format::Pos,
            Format::SkipRemainder => Format::SkipRemainder,
            Format::SkipTo(f) => Format::SkipTo(Box::new(f.substitute_rec_var(start, len))),
            Format::DecodeBytes(expr, f) => {
                Format::DecodeBytes(expr, Box::new(f.substitute_rec_var(start, len)))
            }
            Format::LetFormat(f0, name, f1) => Format::LetFormat(
                Box::new(f0.substitute_rec_var(start, len)),
                name,
                Box::new(f1.substitute_rec_var(start, len)),
            ),
            Format::MonadSeq(f0, f1) => Format::MonadSeq(
                Box::new(f0.substitute_rec_var(start, len)),
                Box::new(f1.substitute_rec_var(start, len)),
            ),
            Format::Hint(hint, f) => Format::Hint(hint, Box::new(f.substitute_rec_var(start, len))),
            Format::LiftedOption(opt) => {
                Format::LiftedOption(opt.map(|f| Box::new(f.substitute_rec_var(start, len))))
            }
            Format::LetView(name, f) => {
                Format::LetView(name, Box::new(f.substitute_rec_var(start, len)))
            }
            Format::WithView(vexpr, vf) => Format::WithView(vexpr, vf),
            Format::ParseFromView(vexpr, f) => {
                Format::ParseFromView(vexpr, Box::new(f.substitute_rec_var(start, len)))
            }
            Format::Phantom(f) => Format::Phantom(Box::new(f.substitute_rec_var(start, len))),
            #[cfg(feature = "format_enforce")]
            Format::Enforce(f) => Format::Enforce(Box::new(f.substitute_rec_var(start, len))),
            Format::Permit(f, expr) => {
                Format::Permit(Box::new(f.substitute_rec_var(start, len)), expr)
            }
        }
    }
}

impl Format {
    /// Returns the outermost [`StyleHint`] of the format, if any. If the format is a [`Format::Hint`], returns that hint; otherwise returns `None`.
    pub fn get_hint(&self) -> Option<&StyleHint> {
        match self {
            Format::Hint(hint, _) => Some(hint),
            _ => None,
        }
    }

    /// Extracts the outermost [`StyleHint`] of the format, if any.
    ///
    /// If the format is a [`Format::Hint`], returns that hint and the inner format; otherwise, returns the original format wrapped in `Err`.
    pub fn extract_hint(self) -> Result<(StyleHint, Format), Format> {
        match self {
            Format::Hint(hint, inner) => Ok((hint, *inner)),
            _ => Err(self),
        }
    }

    /// Wraps the format in a [`Format::Hint`] with the given [`StyleHint`].
    ///
    /// # Notes
    ///
    /// As implemented, [`StyleHint`]s are non-additive, and a format wrapped in multiple layers of [`Format::Hint`] will be treated
    /// as if it were wrapped in only the outermost layer. Therefore, this method is intended to be used only once per format,
    /// and should not be called on a format that is already wrapped in a [`Format::Hint`].
    pub fn with_hint(self, hint: StyleHint) -> Format {
        #[cfg(debug_assertions)]
        {
            if let Some(_) = self.get_hint() {
                log::warn!(
                    "Format::with_hint called on a format that is already wrapped in a Format::Hint"
                );
            }
        }
        Format::Hint(hint, Box::new(self))
    }

    /// Unwraps procedural layers like [`Format::Slice`], [`Format::MonadSeq`], [`Format::Permit`],
    /// and other non-hint, non-structural wrappers around 'inner' formats.
    ///
    /// Only type-preserving nodes are unwrapped, any layer that changes the valuetype of the format is preserved.
    ///
    /// If called on a leaf-node without a meaningful valuetype, or an interpretation barrier (peek, peeknot), returns `None`.
    ///
    /// Returns `Some(self)` for [`ItemVar`](Format::ItemVar), [`Hint`](Format::Hint), and any structurally-significant wrappers.
    pub fn as_inner_format(&self) -> Option<&Self> {
        match self {
            // Format indirections - return Some(self)
            Format::ItemVar(..) | Format::RecVar(_) | Format::Apply(_) => Some(self),

            // Leaf node (meaningful value) - return Some(self)
            Format::Byte(_) | Format::Compute(_) | Format::WithView(..) => Some(self),

            // Leaf node (non-productive) - return None
            Format::FailWith(_)
            | Format::EndOfInput
            | Format::Align(_)
            | Format::Pos
            | Format::SkipRemainder => None,

            // Structural wrappers - return Some(self)
            Format::Variant(..)
            | Format::Union(..)
            | Format::UnionNondet(..)
            | Format::Tuple(..)
            | Format::Sequence(..)
            | Format::Repeat(..)
            | Format::Repeat1(..)
            | Format::RepeatCount(..)
            | Format::RepeatBetween(..)
            | Format::RepeatUntilLast(..)
            | Format::RepeatUntilSeq(..)
            | Format::AccumUntil(..)
            | Format::ForEach(..)
            | Format::Maybe(..) => Some(self),

            // Hint - return Some(self)
            Format::Hint(..) => Some(self),

            // Interpretation barriers - return None
            Format::Peek(_) | Format::PeekNot(_) | Format::Phantom(_) => None,

            // Type-affecting wrapper - return Some(self)
            Format::Map(..) => Some(self),
            Format::LiftedOption(..) => Some(self),
            Format::SkipTo(_) => Some(self),

            // Multiple paths - return Some(self)
            Format::Match(..) => Some(self),

            // Procedural layers - recurse inner
            Format::Bits(inner)
            | Format::Slice(.., inner)
            | Format::ParseFromView(.., inner)
            | Format::LetView(.., inner)
            | Format::Permit(inner, _)
            | Format::WithRelativeOffset(.., inner)
            | Format::MonadSeq(.., inner)
            | Format::Where(inner, ..)
            | Format::Let(.., inner)
            | Format::Dynamic(.., inner)
            | Format::DecodeBytes(.., inner)
            | Format::LetFormat(.., inner) => inner.as_inner_format(),
        }
    }

    /// Returns `true` if values associated to this format should be handled as single ASCII characters
    pub fn is_ascii_char_format(&self, module: &FormatModule) -> bool {
        let Some(this) = self.as_inner_format() else {
            return false;
        };
        match this {
            Format::Hint(StyleHint::AsciiChar, _) => true,
            Format::ItemVar(level, ..) => module.get_format(*level).is_ascii_char_format(module),
            Format::RecVar(..) => unreachable!("RecVar should have been resolved"),
            _ => false,
        }
    }

    /// Returns `true` if values associated to this format should be handled as multi-character ASCII strings
    pub fn is_ascii_string_format(&self, module: &FormatModule) -> bool {
        let Some(this) = self.as_inner_format() else {
            return false;
        };
        match this {
            Format::Hint(StyleHint::AsciiStr, _) => true,
            Format::ItemVar(level, ..) => module.get_format(*level).is_ascii_string_format(module),
            Format::RecVar(..) => unreachable!("RecVar should have been resolved"),
            Format::Tuple(formats) | Format::Sequence(formats) => {
                !formats.is_empty() && formats.iter().all(|f| f.is_ascii_char_format(module))
            }
            Format::Repeat(format)
            | Format::Repeat1(format)
            | Format::RepeatCount(_, format)
            | Format::RepeatBetween(_, format)
            | Format::RepeatUntilLast(_, format)
            | Format::RepeatUntilSeq(_, format)
            | Format::ForEach(.., format) => format.is_ascii_char_format(module),
            _ => false,
        }
    }

    /// Returns `true` if values associated to this format should be handled as single UTF-8 characters
    pub fn is_utf8_char_format(&self, module: &FormatModule) -> bool {
        let Some(this) = self.as_inner_format() else {
            return false;
        };
        match this {
            // STUB - implement proper detection of StyleHint::UTF8Char if implemented
            Format::ItemVar(level, ..) => module.get_format(*level).is_utf8_char_format(module),
            Format::RecVar(..) => unreachable!("RecVar should have been resolved"),
            Format::Compute(expr) => match expr.as_ref() {
                Expr::AsChar(..) => true,
                _ => false,
            },
            _ => false,
        }
    }

    /// Returns `true` if values associated to this format should be handled as UTF-8 strings
    pub fn is_utf8_string_format(&self, module: &FormatModule) -> bool {
        let Some(this) = self.as_inner_format() else {
            return false;
        };
        match this {
            Format::Hint(StyleHint::UTF8Str, _) => true,
            Format::ItemVar(level, ..) => module.get_format(*level).is_utf8_string_format(module),
            Format::RecVar(..) => unreachable!("RecVar should have been resolved"),
            Format::Tuple(formats) | Format::Sequence(formats) => {
                !formats.is_empty() && formats.iter().all(|f| f.is_utf8_char_format(module))
            }
            Format::Repeat(format)
            | Format::Repeat1(format)
            | Format::RepeatCount(_, format)
            | Format::RepeatBetween(.., format)
            | Format::RepeatUntilLast(_, format)
            | Format::RepeatUntilSeq(_, format)
            | Format::ForEach(.., format) => format.is_utf8_char_format(module),
            _ => false,
        }
    }

    pub fn is_record_format(&self) -> bool {
        // we take it on faith that a format is a record iff it is hinted as such
        matches!(self, Format::Hint(StyleHint::Record { .. }, _))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::helper::*;

    /// `is_ascii_string_format` sees through the same type-preserving wrappers as its UTF-8 and
    /// ASCII-character siblings, e.g. `tar`'s `filename`, a `Slice` around a call to an
    /// ASCII-string-hinted format.
    #[test]
    fn is_ascii_string_format_sees_through_wrappers() {
        let mut module = FormatModule::new();
        let ascii = || mk_ascii_string(repeat(not_byte(0x00)));
        let named = module.define_format("test.ascii-string", ascii());
        let cases = [
            ("ItemVar", named.call()),
            ("Slice", slice(Expr::U16(100), ascii())),
            ("Slice(ItemVar)", slice(Expr::U16(100), named.call())),
            ("MonadSeq", monad_seq(is_byte(0x00), ascii())),
            ("LetFormat", chain(is_byte(0x00), "x", ascii())),
        ];
        for (name, format) in cases {
            assert!(
                format.is_ascii_string_format(&module),
                "{name}: expected an ASCII-string format"
            );
        }
        assert!(!Format::Peek(Box::new(ascii())).is_ascii_string_format(&module));
    }

    /// `SkipTo` yields a `(count, value)` tuple, so it is never a character or a string, whatever
    /// its inner format is.
    #[test]
    fn skip_to_is_not_text() {
        let module = FormatModule::new();
        let skip_to = |f| Format::SkipTo(Box::new(f));

        let ascii_char = || Format::Hint(StyleHint::AsciiChar, Box::new(not_byte(0x00)));
        assert!(ascii_char().is_ascii_char_format(&module));
        assert!(!skip_to(ascii_char()).is_ascii_char_format(&module));
        assert!(!repeat(skip_to(ascii_char())).is_ascii_string_format(&module));

        let ascii_string = || mk_ascii_string(repeat(not_byte(0x00)));
        assert!(ascii_string().is_ascii_string_format(&module));
        assert!(!skip_to(ascii_string()).is_ascii_string_format(&module));

        let utf8_char = || compute(Expr::AsChar(Box::new(Expr::U32(0x61))));
        assert!(utf8_char().is_utf8_char_format(&module));
        assert!(!skip_to(utf8_char()).is_utf8_char_format(&module));
        assert!(!repeat(skip_to(utf8_char())).is_utf8_string_format(&module));
    }

    /// `lookahead_effect` must only call a format transparent when skipping it in a `Next` cannot
    /// change any `MatchTree`: zero-width formats that constrain lookahead are opaque, and the
    /// first non-transparent element of a sequence decides.
    #[test]
    fn lookahead_effect_classification() {
        use LookaheadEffect::*;

        let cases = [
            (compute(Expr::U8(0)), Transparent),
            (Format::Pos, Transparent),
            (Format::EMPTY, Transparent),
            (Format::Phantom(Box::new(is_byte(0))), Transparent),
            (Format::EndOfInput, Terminal),
            (Format::Peek(Box::new(is_byte(0))), Opaque),
            (Format::PeekNot(Box::new(is_byte(0))), Opaque),
            (Format::Fail, Opaque),
            (is_byte(0), Opaque),
            (Format::ItemVar(0, vec![], vec![]), Opaque),
            (tuple([compute(Expr::U8(0)), Format::Fail]), Opaque),
            (
                tuple([compute(Expr::U8(0)), Format::EndOfInput, Format::Fail]),
                Terminal,
            ),
            (monad_seq(Format::Pos, compute(Expr::U8(0))), Transparent),
        ];
        for (f, expected) in cases {
            assert_eq!(f.lookahead_effect(), expected, "for {f:?}");
        }
    }

    /// `MonadSeq(f0, f)`/`LetFormat(f0, _, f)` may read up to `f0.lookahead` bytes while parsing
    /// `f0`, or up to `f0.match + f.lookahead` bytes once `f` starts after it. With a 1-byte `f0`
    /// and a 3-byte `f`, the maximum lookahead is 4. With the operands swapped
    /// (`f.lookahead ∪ (f0.lookahead + f0.match)`) it comes out as 3.
    #[test]
    fn lookahead_bounds_monad_seq_counts_f0_match_before_f() {
        let module = FormatModule::new();
        let f0 = || is_byte(0x01);
        let f = || byte_seq(&[0x02, 0x03, 0x04]);
        for (name, fmt) in [
            ("MonadSeq", monad_seq(f0(), f())),
            ("LetFormat", chain(f0(), "x", f())),
        ] {
            assert_eq!(
                fmt.lookahead_bounds(&module).max(),
                Some(4),
                "{name}: max lookahead must include f0's match before f's lookahead"
            );
        }
    }

    /// Tests that `match_bounds` correctly estimates the minimum bytes consumed when processing
    /// a recursive `Union`.
    ///
    /// Test-case is a recursive union whose recursive branch has a 1-byte prefix and whose
    /// non-recursive branch consists of a simple byte-sequence of length 10.
    /// If the value of `match_bounds` called on this format is `Bounds::at_least(10)`,
    /// then the test passes. Otherwise, it fails.
    ///
    /// The most likely cause of potential failure would be the recursive self-call in
    /// the 1-byte-prefix branch returning `Bounds::any()`.
    #[test]
    fn match_bounds_recursive_union_excludes_open_branch_from_minimum() {
        let mut module = FormatModule::new();
        let body = alts([
            ("Long", byte_seq(&[b'A'; 10])),
            ("Rec", tuple([is_byte(b'x'), Format::RecVar(0)])),
        ]);
        let refs = module.define_batch_recvar(vec![("test.rec", body)]);
        let bounds = refs[0].call().match_bounds(&module);
        assert_eq!(
            bounds.min(),
            10,
            "recursive branch's open self-reference must not drag the union's minimum down to its own non-recursive prefix"
        );
        assert_eq!(
            bounds.max(),
            None,
            "the recursive branch keeps the format's maximum genuinely unbounded"
        );
    }

    /// Tests that `match_bounds` finds the path with the fewest-bytes to report as minimum,
    /// even when that path happens to follow one or more mutually-recursive layers.
    #[test]
    fn match_bounds_mutual_recursion_picks_shortest_path() {
        let mut module = FormatModule::new();
        let refs = {
            let a0 = alts([
                ("Longer", byte_seq(&[b'A'; 10])),
                ("Rec", tuple([is_byte(b'x'), Format::RecVar(1)])),
            ]);
            let b1 = alts([
                ("Shorter", byte_seq(&[b'B'; 7])),
                ("Rec", tuple([is_byte(b'y'), Format::RecVar(0)])),
            ]);
            module.define_batch_recvar(vec![("test.a", a0), ("test.b", b1)])
        };
        let bounds = refs[0].call().match_bounds(&module);
        assert_eq!(
            bounds.min(),
            8,
            "mutual-recursion incorrectly discounted shorter recursive path in favor of non-recursive path when computing match_bounds"
        );
        assert_eq!(
            bounds.max(),
            None,
            "mutual recursion should always report unbounded maximum"
        );
    }
}
