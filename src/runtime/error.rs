use crate::byte_set::ByteSet;
use crate::decoder::{ArithError, Scope, ScopeEntry, SeqBoundsError, Value};
use crate::format::FailMsg;
use crate::loc_decoder::{LocScope, ParsedValue};
use crate::numeric::core::EvalError as NumExprError;
use crate::read::{BufferKind, ReadStream};
use crate::{Expr, Label, Pattern};

#[derive(Debug)]
pub struct UnknownVarError(pub(crate) Label);

impl std::fmt::Display for UnknownVarError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "reference to unknown variable: `{}`", self.0)
    }
}

impl std::error::Error for UnknownVarError {}

/// Error produced while evaluating an [`Expr`] to a [`Value`] (see `Expr::eval`).
///
/// Only covers failures that can be caused by the data being decoded; violations of invariants
/// that the type-checker is responsible for (e.g. applying `AsChar` to a `Seq`) remain panics.
#[derive(Debug)]
pub enum EvalError {
    /// Referenced variable does not exist in provided scope
    UnknownVar(UnknownVarError),
    /// Checked integer arithmetic underflowed, overflowed, or divided by zero.
    Arith(ArithError),
    /// Evaluation of an embedded [`NumExpr`](crate::numeric::core::Expr) failed.
    Numeric(NumExprError),
    /// A fixed-width integer conversion (e.g. a narrowing `AsU8`) was out of range.
    IntCast(std::num::TryFromIntError),
    /// A [`TypedConst`](crate::numeric::core::TypedConst) could not be converted to a native integer type.
    NumericConvert(anyhow::Error),
    /// A `SeqIx`/`SubSeq`/`SubSeqInflate` index or start-offset was out of bounds.
    SeqBounds(SeqBoundsError),
    /// A `Vec` allocation needed to materialize a `SubSeqInflate` result failed — the requested
    /// length (typically derived from parsed data) would exceed available memory.
    Alloc(std::collections::TryReserveError),
    /// An `Expr::Match`'s scrutinee matched none of its branch patterns ("non-exhaustive"), or an
    /// `Expr::Destructure`'s scrutinee did not match its single pattern ("refuted"). Mirrors
    /// `DecodeErrorKind::RefutedPatternMatch`, the analogous error for `Decoder::Match`.
    RefutedPattern {
        /// The pattern(s) that the value was matched against (all branches, for `Match`; the
        /// single pattern, for `Destructure`).
        cases: Vec<Pattern>,
        /// The value that failed to match any of `cases`.
        value: Box<Value>,
    },
}

impl std::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownVar(err) => err.fmt(f),
            Self::Arith(err) => err.fmt(f),
            Self::Numeric(err) => write!(f, "numeric expression evaluation failed: {err}"),
            Self::IntCast(err) => write!(f, "integer conversion failed: {err}"),
            Self::NumericConvert(err) => write!(f, "numeric conversion failed: {err}"),
            Self::SeqBounds(err) => err.fmt(f),
            Self::Alloc(err) => write!(f, "allocation failed: {err}"),
            Self::RefutedPattern { cases, value } => {
                write!(
                    f,
                    "value `{value:?}` failed to match any of the provided patterns: {cases:?}"
                )
            }
        }
    }
}

impl std::error::Error for EvalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::UnknownVar(err) => Some(err),
            Self::Arith(err) => Some(err),
            Self::Numeric(err) => Some(err),
            Self::IntCast(err) => Some(err),
            Self::NumericConvert(err) => Some(err.as_ref()),
            Self::SeqBounds(err) => Some(err),
            Self::Alloc(err) => Some(err),
            Self::RefutedPattern { .. } => None,
        }
    }
}

/// Extension for attaching decode-context to an [`EvalError`] as it crosses into the decoder,
/// so that an otherwise narrow failure (e.g. a bare `TryFromIntError`) records which `Decoder`
/// and which `Expr` it originated from.
pub(crate) trait EvalResultExt<T> {
    /// Converts the error into a [`DecodeError`], pushing the value produced by `ctx` onto its trace.
    ///
    /// `ctx` is only evaluated if `self` is an `Err`.
    fn trace_eval<V, C>(self, ctx: impl FnOnce() -> C) -> Result<T, DecodeError<V>>
    where
        V: Clone + std::fmt::Debug,
        C: std::fmt::Debug + Send + Sync + 'static;
}

impl<T> EvalResultExt<T> for Result<T, EvalError> {
    fn trace_eval<V, C>(self, ctx: impl FnOnce() -> C) -> Result<T, DecodeError<V>>
    where
        V: Clone + std::fmt::Debug,
        C: std::fmt::Debug + Send + Sync + 'static,
    {
        use crate::util::ErrTrace as _;
        self.map_err(|err| DecodeError::<V>::from(err).with_trace(ctx()))
    }
}

impl From<UnknownVarError> for EvalError {
    fn from(err: UnknownVarError) -> Self {
        Self::UnknownVar(err)
    }
}

impl From<ArithError> for EvalError {
    fn from(err: ArithError) -> Self {
        Self::Arith(err)
    }
}

impl From<NumExprError> for EvalError {
    fn from(err: NumExprError) -> Self {
        Self::Numeric(err)
    }
}

impl From<std::num::TryFromIntError> for EvalError {
    fn from(err: std::num::TryFromIntError) -> Self {
        Self::IntCast(err)
    }
}

impl From<anyhow::Error> for EvalError {
    fn from(err: anyhow::Error) -> Self {
        Self::NumericConvert(err)
    }
}

impl From<SeqBoundsError> for EvalError {
    fn from(err: SeqBoundsError) -> Self {
        Self::SeqBounds(err)
    }
}

impl From<std::collections::TryReserveError> for EvalError {
    fn from(err: std::collections::TryReserveError) -> Self {
        Self::Alloc(err)
    }
}

#[derive(Debug)]
pub struct DecodeError<V: Clone = Value> {
    pub err: Box<DecodeErrorKind<V>>,
    pub _trace: Vec<Box<dyn std::fmt::Debug + Sync + Send + 'static>>,
}

impl<V: Clone> DecodeError<V> {
    /// Whether this is a [`DecodeErrorKind::RecursionLimit`] error, which constructs that recover
    /// from a failed parse must propagate instead.
    pub fn is_recursion_limit(&self) -> bool {
        matches!(*self.err, DecodeErrorKind::RecursionLimit { .. })
    }
}

impl<V: Clone + std::fmt::Debug> crate::util::ErrTrace for DecodeError<V> {
    fn with_trace<T>(mut self, ctxt: T) -> Self
    where
        T: std::fmt::Debug + Sync + Send + 'static,
    {
        self._trace.push(Box::new(ctxt));
        self
    }
}

impl<V: Clone + std::fmt::Debug> From<BufferLimitError> for DecodeError<V> {
    fn from(err: BufferLimitError) -> Self {
        DecodeError {
            err: Box::new(err.into()),
            _trace: Vec::new(),
        }
    }
}

impl<V: Clone + std::fmt::Debug> From<DecodeErrorKind<V>> for DecodeError<V> {
    fn from(err: DecodeErrorKind<V>) -> Self {
        DecodeError {
            err: Box::new(err),
            _trace: Vec::new(),
        }
    }
}

impl<V: Clone + std::fmt::Debug> std::fmt::Display for DecodeError<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self._trace.is_empty() {
            write!(f, "{}", self.err)
        } else {
            writeln!(f, "{} (", self.err)?;
            for item in self._trace.iter() {
                writeln!(f, "\t{item:?}")?;
            }
            write!(f, ")")
        }
    }
}

impl<V: Clone + std::fmt::Debug + 'static> std::error::Error for DecodeError<V> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.err)
    }
}

#[derive(Debug)]
/// Sub-class of errors that are specifically related to violating the bounds of a buffer,
/// and which do not store or depend on the type used to represent the value-layer.
pub enum BufferLimitError {
    /// Attempted to perform an atomic multi-byte read-operation or otherwise advance the buffer-offset by `n` bytes would run past the end of the available data.
    Overrun {
        /// What kind of buffer was being read when the overrun occurred (input, slice, view, or value)
        buffer_kind: BufferKind,
        /// How many bytes the decoder attempted to read as a single operation, or otherwise advance the buffer-offset by
        nbytes: usize,
        /// Immediate offset in the buffer from which the advance was attempted, and subsequently failed
        offset: usize,
    },
    /// Attempted to read a byte at an offset that is past the end of the buffer-view (whether slice, the entire buffer itself, or a computed value-buffer)
    Overbyte {
        /// What kind of buffer was being read when the overbyte occurred (input, slice, view, or value)
        buffer_kind: BufferKind,
        /// Immediate offset in the buffer from which the read was attempted, and subsequently failed
        offset: usize,
    },
    /// Attempted to seek to a buffer-offset that is past the end of the buffer-view (whether slice, the entire buffer itself, or a computed value-buffer)
    SeekPastEnd {
        /// What kind of buffer was being read when the seek-past-end occurred (input, slice, view, or value)
        buffer_kind: BufferKind,
        /// The offset that the decoder attempted to seek to, which would have overrun the buffer
        seek_offset: usize,
        /// The length of the buffer we were seeking within (i.e. one more than the last legal offset)
        buffer_len: usize,
    },
    /// A `Format::WithRelativeOffset`'s `base + offset` computation overflowed `usize`, rather
    /// than merely landing past the end of the buffer (see `SeekPastEnd` for that case).
    OffsetOverflow {
        /// What kind of buffer the offset was being computed relative to
        buffer_kind: BufferKind,
        /// The base address the offset was added to
        base: usize,
        /// The (relative) offset that, added to `base`, overflowed `usize`
        offset: usize,
    },
}

impl std::fmt::Display for BufferLimitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Overrun {
                buffer_kind,
                nbytes,
                offset,
            } => {
                write!(
                    f,
                    "attempt to split {nbytes} bytes ahead at offset {offset} would overrun {buffer_kind}"
                )
            }
            Self::SeekPastEnd {
                buffer_kind,
                seek_offset,
                buffer_len,
            } => {
                write!(
                    f,
                    "attempt to seek to buffer offset {seek_offset} would overrun buffer ({buffer_kind} had length {buffer_len})"
                )
            }
            Self::Overbyte {
                buffer_kind,
                offset,
            } => {
                write!(
                    f,
                    "attempted to read byte at offset {offset} in {buffer_kind}, but encountered {terminus}",
                    terminus = buffer_kind.terminus()
                )
            }
            Self::OffsetOverflow {
                buffer_kind,
                base,
                offset,
            } => {
                write!(
                    f,
                    "relative offset computation {base} + {offset} overflowed while seeking in {buffer_kind}"
                )
            }
        }
    }
}

impl std::error::Error for BufferLimitError {}

#[derive(Debug)]
pub enum DecodeErrorKind<V: Clone = Value> {
    /// Explicit [`Format::FailWith`](crate::Format::FailWith) token encountered, or successful parse in a `PeekNot` context.
    Fail {
        /// The message of the `Format::FailWith`, if it has one
        message: FailMsg,
        bindings: Vec<(Label, ScopeEntry<V>)>,
        offset: usize,
        buffer: Vec<u8>,
    },
    /// `Format::Where` assertion failed on a parsed value
    BadWhere {
        /// The set of in-scope locals and their values at the time of the error
        bindings: Vec<(Label, ScopeEntry<V>)>,
        /// Predicate lambda that the parsed value failed to satisfy
        assertion: Box<Expr>,
        /// The parsed value that failed to satisfy the assertion
        exception: Box<V>,
    },
    /// Input contains at least one trailing byte beyond the scope of what the Decoder processed before being done.
    Trailing {
        buffer_kind: BufferKind,
        /// First byte read after the end of the parse
        byte: u8,
        /// Buffer-offset of the byte in question
        offset: usize,
    },
    BufferLimit(BufferLimitError),
    /// [`Decoder::Byte`](crate::decoder::Decoder::Byte) encountered a byte that was not a member of the expected set.
    Unexpected {
        /// The byte that was read, but not expected
        found: u8,
        /// The set of bytes accepted by the decoder at this point in the parse
        expected: ByteSet,
        /// The offset in the buffer at which the unexpected byte was read
        offset: usize,
    },
    /// Encountered byte-sequence that is not accepted by any of the valid MatchTree branches
    NoValidBranch {
        /// Offset in the buffer at which the invalid branch was encountered
        offset: usize,
    },
    /// [`Decoder::RepeatBetween`](crate::decoder::Decoder::RepeatBetween) lookahead signalled
    /// end-of-repetition before the minimum number of repeats had been parsed.
    InsufficientRepeats {
        /// Minimum number of repeats required
        min: usize,
        /// Number of repeats parsed before the lookahead signalled termination
        found: usize,
        /// Offset in the buffer at which the repetition was terminated
        offset: usize,
    },
    /// Expression evaluated to a value that did not match any of the provided patterns in a [`Decoder::Match`](crate::decoder::Decoder::Match).
    RefutedPatternMatch {
        /// List of patterns that the value was matched against
        cases: Vec<Pattern>,
        /// The value that failed to match any of the provided patterns
        value: Box<V>,
    },
    /// Evaluation of an [`Expr`] failed (see [`EvalError`]).
    Eval(EvalError),
    /// Decoding would nest calls to recursive levels more deeply than the program's limit (see
    /// [`Program::set_recursion_limit`](crate::decoder::Program::set_recursion_limit)).
    ///
    /// Unlike other errors, constructs that recover from a failed parse (`Permit`, `UnionNondet`,
    /// `PeekNot`) never recover from this one: it rejects the input rather than changing how it
    /// decodes.
    RecursionLimit {
        /// Name of the recursive level whose call exceeded the limit
        level: Label,
        /// The limit that was exceeded
        limit: usize,
        /// Offset in the buffer at which the call was made
        offset: usize,
    },
}

impl BufferLimitError {
    pub fn with_trace<V, T>(self, trace: T) -> DecodeError<V>
    where
        T: std::fmt::Debug + Sync + Send + 'static,
        V: Clone,
    {
        DecodeErrorKind::<V>::from(self).with_trace(trace)
    }
}

impl<V: Clone> DecodeErrorKind<V> {
    /// This error with `message` as its [`Format::FailWith`](crate::Format::FailWith) message,
    /// if it is a [`DecodeErrorKind::Fail`] (other errors are returned unchanged).
    pub fn with_fail_message(mut self, message: FailMsg) -> Self {
        if let DecodeErrorKind::Fail { message: m, .. } = &mut self {
            *m = message;
        }
        self
    }

    pub fn with_trace<T>(self, trace: T) -> DecodeError<V>
    where
        T: std::fmt::Debug + Sync + Send + 'static,
    {
        DecodeError {
            err: Box::new(self),
            _trace: vec![Box::new(trace)],
        }
    }
}

impl<V: std::fmt::Debug + Clone> std::fmt::Display for DecodeErrorKind<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fail {
                message,
                bindings,
                buffer,
                offset,
            } => {
                if let Some(message) = message {
                    write!(f, "decode failure ({message})")?;
                } else {
                    write!(f, "decode failure")?;
                }
                write!(
                    f,
                    " at Offset={offset}, Buffer={buffer:#?} (Scope: {bindings:?})"
                )
            }
            Self::BadWhere {
                bindings,
                assertion,
                exception,
            } => {
                write!(
                    f,
                    "invalidated Format::Where: assertion `{assertion:?}` does not hold for observed value `{exception:?} (Scope: {bindings:?})`"
                )
            }
            Self::Trailing {
                buffer_kind,
                byte,
                offset,
            } => {
                write!(
                    f,
                    "byte `{byte:02x}` found when {terminus} expected (offset = {offset})",
                    terminus = buffer_kind.terminus()
                )
            }
            Self::BufferLimit(err) => err.fmt(f),
            Self::Unexpected {
                found,
                expected,
                offset,
            } => {
                write!(
                    f,
                    "byte `{found:02x}` at offset {offset} not member of expected set {expected:?}"
                )
            }
            Self::NoValidBranch { offset } => {
                write!(
                    f,
                    "no valid branch found for content starting at offset {offset}"
                )
            }
            Self::InsufficientRepeats { min, found, offset } => {
                write!(
                    f,
                    "repetition terminated at offset {offset} after {found} repeats (expected at least {min})"
                )
            }
            Self::RefutedPatternMatch { value, cases } => {
                write!(
                    f,
                    "value `{value:?}` failed to match any of the provided patterns: {cases:?}"
                )
            }
            Self::Eval(err) => err.fmt(f),
            Self::RecursionLimit {
                level,
                limit,
                offset,
            } => {
                write!(
                    f,
                    "recursion limit of {limit} exceeded calling `{level}` at Offset={offset}"
                )
            }
        }
    }
}

impl<V: std::fmt::Debug + Clone> std::error::Error for DecodeErrorKind<V> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BufferLimit(err) => Some(err),
            Self::Eval(err) => Some(err),
            _ => None,
        }
    }
}

impl<V: Clone> From<EvalError> for DecodeErrorKind<V> {
    fn from(err: EvalError) -> Self {
        Self::Eval(err)
    }
}

impl<V: Clone + std::fmt::Debug> From<EvalError> for DecodeError<V> {
    fn from(err: EvalError) -> Self {
        DecodeErrorKind::from(err).into()
    }
}

impl<V: Clone> From<BufferLimitError> for DecodeErrorKind<V> {
    fn from(err: BufferLimitError) -> Self {
        Self::BufferLimit(err)
    }
}

/// Copies bytes of `input` from `offset` into a `Vec`, capping the length at
/// `MAX` (see [`ReadStream::snapshot_buffer`] for how this is interpreted in bits-mode).
fn buffer_window<const MAX: usize>(input: ReadStream<'_>) -> Vec<u8> {
    debug_assert!(
        input.offset() <= input.len(),
        "buffer_window: offset {} exceeds input length ({})",
        input.offset(),
        input.len()
    );
    input.snapshot_buffer(Some(MAX))
}

impl<A: Clone> DecodeErrorKind<A> {
    /// Configurable constant that determines the maximm number of bytes we are willing to copy when constructing
    /// a [`DecodeErrorKind::Fail`] from an arbitrarily-long input-buffer.
    const MAX_BYTES: usize = 64;
}

impl DecodeErrorKind<Value> {
    pub fn fail(scope: &Scope<'_>, input: ReadStream<'_>) -> DecodeErrorKind<Value> {
        let mut bindings = Vec::new();
        scope.get_bindings(&mut bindings);
        let offset = input.offset();
        let buffer = buffer_window::<{ Self::MAX_BYTES }>(input);
        DecodeErrorKind::Fail {
            message: None,
            bindings,
            offset,
            buffer,
        }
    }

    pub fn bad_where(
        scope: &Scope<'_>,
        assertion: Box<Expr>,
        exception: Box<Value>,
    ) -> DecodeErrorKind<Value> {
        let mut bindings = Vec::new();
        scope.get_bindings(&mut bindings);
        DecodeErrorKind::BadWhere {
            bindings,
            assertion,
            exception,
        }
    }
}

impl DecodeErrorKind<ParsedValue> {
    pub fn loc_fail(scope: &LocScope<'_>, input: ReadStream<'_>) -> DecodeErrorKind<ParsedValue> {
        let mut bindings = Vec::new();
        scope.get_bindings(&mut bindings);
        let offset = input.offset();
        let buffer = buffer_window::<{ Self::MAX_BYTES }>(input);
        DecodeErrorKind::Fail {
            message: None,
            bindings,
            offset,
            buffer,
        }
    }

    pub fn loc_bad_where(
        scope: &LocScope<'_>,
        assertion: Box<Expr>,
        exception: Box<ParsedValue>,
    ) -> DecodeErrorKind<ParsedValue> {
        let mut bindings = Vec::new();
        scope.get_bindings(&mut bindings);
        DecodeErrorKind::BadWhere {
            bindings,
            assertion,
            exception,
        }
    }
}

impl<V: Clone> DecodeErrorKind<V> {
    pub fn unexpected(found: u8, expected: ByteSet, offset: usize) -> Self {
        Self::Unexpected {
            found,
            expected,
            offset,
        }
    }
}

impl BufferKind {
    /// Returns a string that describes the "terminus" of the buffer, i.e. what kind of end-of-buffer condition was encountered when an overrun or overbyte error occurred.
    pub fn terminus(&self) -> &'static str {
        match self {
            Self::Input => "end-of-stream",
            Self::Slice => "end-of-slice",
            Self::View => "end-of-input",
            Self::Value => "end-of-array",
        }
    }

    pub fn trailing<V: Clone>(self, byte: u8, offset: usize) -> DecodeErrorKind<V> {
        DecodeErrorKind::Trailing {
            buffer_kind: self,
            byte,
            offset,
        }
    }

    pub fn bad_seek(self, seek_offset: usize, buffer_len: usize) -> BufferLimitError {
        BufferLimitError::SeekPastEnd {
            buffer_kind: self,
            seek_offset,
            buffer_len,
        }
    }

    /// Constructs a DecodeError that indicates that a `base + offset` relative-offset
    /// computation overflowed `usize`, rather than merely landing past the end of the buffer.
    pub fn offset_overflow(self, base: usize, offset: usize) -> BufferLimitError {
        BufferLimitError::OffsetOverflow {
            buffer_kind: self,
            base,
            offset,
        }
    }

    /// Constructs a DecodeError that indicates that a split attempt (of `nbytes` bytes) would overrun the buffer based
    /// on the immediate offset (`offset`)
    pub fn overrun(self, nbytes: usize, offset: usize) -> BufferLimitError {
        BufferLimitError::Overrun {
            buffer_kind: self,
            nbytes,
            offset,
        }
    }

    /// Constructs a DecodeError that indicates that a (one-byte) read attempt would overrun the buffer based on the immediate offset (`offset`)
    pub fn overbyte(self, offset: usize) -> BufferLimitError {
        BufferLimitError::Overbyte {
            buffer_kind: self,
            offset,
        }
    }
}
