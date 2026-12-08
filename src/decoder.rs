use crate::format::FailMsg;
use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::rc::Rc;

use anyhow::{Result as AResult, anyhow};

use crate::byte_set::ByteSet;
use crate::error::{DecodeError, DecodeErrorKind, EvalResultExt as _};
use crate::fixed::{SpineElem, analyze_fixed_shape};
use crate::read::{BufferKind, ReadCtxt, ReadStream};
use crate::util::{EResult, WithErr};
use crate::util::{ErrTrace as _, try_downgrade_error_with};
use crate::validation::Condition;
use crate::{
    BaseKind, DynFormat, Endian, Expr, Format, FormatModule, Label, MatchTree, MaybeTyped, Next,
    NextDependence, Pattern, RepeatRange, TypeHint, TypeScope, ValueType, ViewExpr, ViewFormat,
};
use crate::{FixedReadKind, try_with};

pub(crate) mod eval;
#[cfg(test)]
mod eval_parity_tests;
pub mod seq_kind;
pub use seq_kind::{SeqBoundsError, SeqBoundsOp, SeqKind, ValueSeq};

mod compile;
pub use compile::Compiler;
mod parse;
pub(crate) use parse::initial_capacity;
mod recursion_guard;
pub(crate) use recursion_guard::{RecursionGuard, recursion_depth};

/// Helper macro for discarding identifiers but keeping their repetition-group
macro_rules! wildcard {
    ( $x:ident ) => {
        _
    };
}
pub(crate) use wildcard;

/// Helper macro for breaking out of a loop if a "done" flag is set in a `WithErr` value.
///
/// Syntax:
///
/// Takes the `WithErr` value as the first argument,
/// with a comma-separated and parenthesized list of identifiers (up to but **excluding** the "done" flag),
/// separated by `=>`.
///
/// ```ignore
/// break_if_done!(expr => (ident1, ident2, ..., identN))
/// ```
macro_rules! break_if_done {
    ( $expr:expr => ( $($x:ident),+ ) ) => {
        let ($($crate::decoder::wildcard!($x)),* , done) = $expr.as_ref();
        if *done {
            break;
        }
    };
}
pub(crate) use break_if_done;

pub(crate) fn extract_pair<T>(mut vec: Vec<T>) -> (T, T) {
    assert_eq!(vec.len(), 2, "expected pair");
    unsafe {
        // Safe because we checked the length above
        let second = vec.pop().unwrap_unchecked();
        let first = vec.pop().unwrap_unchecked();
        (first, second)
    }
}

/// Implements `Expr::SubSeqInflate`: yields `length` items starting at `start`, where an index that runs past
/// the end of `values` refers back into the output built so far (i.e. the sequence repeats, LZ77-style).
///
/// Shared by the `Value` and `ParsedValue` evaluators.
///
/// `length` is typically derived from parsed data (unlike `start`, which is bounds-checked against
/// the source sequence up front, `length` has no natural upper bound - the output buffer is grown
/// to fit it). The output `Vec` is allocated via `try_reserve_exact` rather than the infallible
/// allocation APIs, so a `length` large enough to exhaust available memory surfaces as
/// `EvalError::Alloc` instead of aborting the process.
pub(crate) fn sub_seq_inflate<V: Clone + From<Value>>(
    values: ValueSeq<'_, V>,
    start: usize,
    length: usize,
) -> Result<Vec<V>, EvalError> {
    let len = values.len();
    if start >= len {
        if length == 0 {
            // `start` is never dereferenced when `length == 0` (the loops below don't run), so
            // this isn't a hard error - but it's still a suspicious `Expr` to have produced, so
            // flag it in debug builds without changing behavior.
            #[cfg(debug_assertions)]
            log::error!(
                "SubSeqInflate: start={start} is out of bounds for source length {len}, \
                 but length=0 means it will not be dereferenced; permitting, but this is \
                 likely a bug in the calling Expr"
            );
        } else {
            return Err(SeqBoundsError {
                op: SeqBoundsOp::SubSeqInflate,
                index: start,
                len,
            }
            .into());
        }
    }
    let mut vs = Vec::new();
    vs.try_reserve_exact(length)?;
    match values {
        ValueSeq::ValueSeq(vs0) => {
            for i in 0..length {
                if i + start < vs0.len() {
                    vs.push(vs0[i + start].clone());
                } else {
                    vs.push(vs[i + start - vs0.len()].clone());
                }
            }
        }
        ValueSeq::IntRange(range, tag) => {
            // REVIEW - double-check this logic
            let len = range.len();
            let mut iter = range.skip(start);
            for i in 0..length {
                if let Some(val) = iter.next() {
                    vs.push(tag.mk(val).into());
                } else {
                    vs.push(vs[i + start - len].clone());
                }
            }
        }
    }
    Ok(vs)
}

pub mod value;
pub use crate::error::EvalError;
pub use value::{ArithError, ArithOp, IntTag, Value};

pub type DecodeResult<T> = Result<T, DecodeError>;
pub type EDecodeResult<T> = EResult<T, DecodeError>;

impl Expr {
    pub fn eval<'a>(&'a self, scope: &'a Scope<'a>) -> Result<Cow<'a, Value>, EvalError> {
        self.eval_generic(scope)
    }

    pub fn eval_value<'a>(&self, scope: &'a Scope<'a>) -> Result<Value, EvalError> {
        self.eval_value_generic(scope)
    }

    fn eval_lambda<'a>(&self, scope: &'a Scope<'a>, arg: &'a Value) -> Result<Value, EvalError> {
        self.eval_lambda_generic(scope, arg)
    }
}

pub(crate) mod search;

/// Compiled (interpreter-ready) form of [`FixedReadKind`], used by [`Decoder::ReadArray`].
///
/// Unlike `FixedReadKind::FixedFormat`, which only carries a `FormatRef`, this carries the
/// flattened field-layout precomputed from it (see `record_fmt::analyze_fixed_shape`) -- a
/// compiled `Decoder` tree is fully self-contained and is never given `&FormatModule` access
/// again once built, so the layout has to be resolved once, at compile-time
/// (`Compiler::compile_format`), rather than looked up per-parse.
#[derive(Clone, Debug, PartialEq)]
pub enum ReadArrayKind {
    Base(BaseKind<Endian>),
    /// A single `SpineElem` (see `crate::fixed::FixedShape::Single`), read directly as the
    /// element value with no record-wrapping.
    Single {
        elem: SpineDecoder,
        stride: usize,
    },
    /// A struct-shaped element made up purely of primitive fields. Persisted (named) fields
    /// become entries of the resulting `Value::Record`; anonymous/ephemeral fields (`None`)
    /// are still read -- and so still contribute to `stride` -- but are not persisted.
    ///
    /// NOTE - switching struct `ReadUnchecked`/codegen derivation from on-demand to blanket
    /// (see codegen) requires no change here: this variant already carries the complete field
    /// layout regardless of which structs end up with a generated Rust-side impl.
    FixedFormat {
        fields: Vec<(Option<Label>, SpineDecoder)>,
        stride: usize,
    },
}

/// Compiled (interpreter-ready) form of `crate::fixed::SpineElem`: either a direct base-kind
/// read, or a self-contained sub-`Decoder` compiled from the target of a `SpineElem::Indirect`'s
/// `FormatRef` (which is restricted to a single `CommonOp` read, possibly `Variant`-wrapped, so
/// the compiled `Decoder` never contains a `Decoder::Call` of its own and can be parsed standalone).
#[derive(Debug, Clone, PartialEq)]
pub enum SpineDecoder {
    Raw(BaseKind<Endian>),
    Indirect { dec: Rc<Decoder> },
}

impl ReadArrayKind {
    pub(crate) fn stride(&self) -> usize {
        match self {
            ReadArrayKind::Base(kind) => kind.size(),
            ReadArrayKind::Single { stride, .. } => *stride,
            ReadArrayKind::FixedFormat { stride, .. } => *stride,
        }
    }
}

/// Decoders with a fixed amount of lookahead
#[derive(Clone, Debug, PartialEq)]
pub enum Decoder {
    Call(usize, Vec<(Label, Expr)>, Vec<(Label, ViewExpr)>),
    Pos,
    /// Fails, with the message of its [`Format::FailWith`], if any
    Fail(FailMsg),
    EndOfInput,
    Align(NonZeroUsize),
    Byte(ByteSet),
    Variant(Label, Box<Decoder>),
    Parallel(Vec<Decoder>),
    Branch(MatchTree, Vec<Decoder>),
    Tuple(Vec<Decoder>),
    Sequence(Vec<Decoder>),
    While(MatchTree, Box<Decoder>),
    Until(MatchTree, Box<Decoder>),
    RepeatCount(Box<Expr>, Box<Decoder>),
    RepeatUntilLast(Box<Expr>, Box<Decoder>),
    RepeatUntilSeq(Box<Expr>, Box<Decoder>),
    Maybe(Box<Expr>, Box<Decoder>),
    Peek(Box<Decoder>),
    PeekNot(Box<Decoder>),
    Slice(Box<Expr>, Box<Decoder>),
    Bits(Box<Decoder>),
    WithRelativeOffset(Box<Expr>, Box<Expr>, Box<Decoder>),
    Map(Box<Decoder>, Box<Expr>),
    Where(Box<Decoder>, Condition),
    Compute(Box<Expr>),
    Let(Label, Box<Expr>, Box<Decoder>),
    Match(Box<Expr>, Vec<(Pattern, Decoder)>),
    Dynamic(Label, DynFormat, Box<Decoder>),
    Apply(Label),
    /// RepeatBetween: the MatchTree is an N-ary decision-tree where the matching index corresponds to the number of unparsed repetitions left in the limited LL(k) window.
    RepeatBetween(MatchTree, RepeatRange, Box<Decoder>),
    ForEach(Box<Expr>, Label, Box<Decoder>),
    SkipRemainder,
    /// Tries the decoder at each successive offset, yielding its value at the first one where it succeeds
    SkipTo(Box<Decoder>),
    DecodeBytes(Box<Expr>, Box<Decoder>),
    ParseFromView(ViewExpr, Box<Decoder>),
    LetFormat(Box<Decoder>, Label, Box<Decoder>),
    MonadSeq(Box<Decoder>, Box<Decoder>),
    AccumUntil(Box<Expr>, Box<Expr>, Box<Expr>, TypeHint, Box<Decoder>),
    LiftedOption(Option<Box<Decoder>>),
    LetView(Label, Box<Decoder>),
    CaptureBytes(ViewExpr, Box<Expr>),
    ReadArray(ViewExpr, Box<Expr>, ReadArrayKind),
    ReifyView(ViewExpr),
    Phantom,
    #[cfg(feature = "format_enforce")]
    Enforce(Box<Decoder>),
    Permit(Box<Decoder>, Box<Expr>),
    /// The decoder of a level in a recursive batch (named by the `Label`), which counts towards
    /// the program's recursion limit while it runs (see [`Program::set_recursion_limit`]).
    Recursive(Label, Box<Decoder>),
}

#[derive(Clone, Debug)]
pub struct Program {
    pub decoders: Vec<(Decoder, ValueType)>,
    /// How deeply decoders of recursive levels may nest; see [`Self::set_recursion_limit`].
    recursion_limit: usize,
}

/// A compiled decoder that may call other decoders of the same program by index.
pub(crate) trait CallIndices {
    /// Applies `f` to the index of every call this decoder makes.
    fn for_each_call_mut(&mut self, f: &mut dyn FnMut(&mut usize));
}

/// Merges decoders of a compiled program that are identical, along with their types, into the
/// first of them, and renumbers every call accordingly; repeats until no two remain identical,
/// since merging the decoders two others call can make those two identical as well. Index 0,
/// the program's entry point, keeps its index.
///
/// The compilers produce such duplicates for a level whose decoder can depend on the
/// continuation it is compiled against (see `NextDependence`) but happens not to for some of
/// the continuations it is called with.
pub(crate) fn merge_identical_decoders<D, T>(decoders: &mut Vec<(D, T)>)
where
    D: CallIndices + PartialEq,
    T: PartialEq,
{
    loop {
        let n = decoders.len();
        let mut canonical: Vec<usize> = (0..n).collect();
        let mut merged = false;
        for i in 1..n {
            if let Some(j) = (0..i).find(|&j| canonical[j] == j && decoders[j] == decoders[i]) {
                canonical[i] = j;
                merged = true;
            }
        }
        if !merged {
            return;
        }
        let mut new_index = vec![usize::MAX; n];
        let mut kept = 0;
        for i in 0..n {
            if canonical[i] == i {
                new_index[i] = kept;
                kept += 1;
            }
        }
        let remap: Vec<usize> = canonical.iter().map(|&c| new_index[c]).collect();
        let old = std::mem::take(decoders);
        for (i, (mut dec, t)) in old.into_iter().enumerate() {
            if canonical[i] == i {
                dec.for_each_call_mut(&mut |ix| *ix = remap[*ix]);
                decoders.push((dec, t));
            }
        }
    }
}

impl CallIndices for Decoder {
    fn for_each_call_mut(&mut self, f: &mut dyn FnMut(&mut usize)) {
        match self {
            Decoder::Call(ix, _, _) => f(ix),
            Decoder::Pos
            | Decoder::Fail(_)
            | Decoder::EndOfInput
            | Decoder::Align(_)
            | Decoder::Byte(_)
            | Decoder::Compute(_)
            | Decoder::Apply(_)
            | Decoder::SkipRemainder
            | Decoder::CaptureBytes(..)
            // `SpineDecoder`s never contain a `Call`
            | Decoder::ReadArray(..)
            | Decoder::ReifyView(_)
            | Decoder::Phantom
            | Decoder::LiftedOption(None) => {}
            Decoder::Parallel(ds)
            | Decoder::Branch(_, ds)
            | Decoder::Tuple(ds)
            | Decoder::Sequence(ds) => {
                for d in ds {
                    d.for_each_call_mut(f);
                }
            }
            Decoder::Match(_, branches) => {
                for (_, d) in branches {
                    d.for_each_call_mut(f);
                }
            }
            Decoder::LetFormat(d0, _, d1) | Decoder::MonadSeq(d0, d1) => {
                d0.for_each_call_mut(f);
                d1.for_each_call_mut(f);
            }
            Decoder::Variant(_, d)
            | Decoder::While(_, d)
            | Decoder::Until(_, d)
            | Decoder::RepeatCount(_, d)
            | Decoder::RepeatUntilLast(_, d)
            | Decoder::RepeatUntilSeq(_, d)
            | Decoder::Maybe(_, d)
            | Decoder::Peek(d)
            | Decoder::PeekNot(d)
            | Decoder::SkipTo(d)
            | Decoder::Slice(_, d)
            | Decoder::Bits(d)
            | Decoder::WithRelativeOffset(_, _, d)
            | Decoder::Map(d, _)
            | Decoder::Where(d, _)
            | Decoder::Let(_, _, d)
            | Decoder::Dynamic(_, _, d)
            | Decoder::RepeatBetween(_, _, d)
            | Decoder::ForEach(_, _, d)
            | Decoder::DecodeBytes(_, d)
            | Decoder::ParseFromView(_, d)
            | Decoder::AccumUntil(_, _, _, _, d)
            | Decoder::LiftedOption(Some(d))
            | Decoder::LetView(_, d)
            | Decoder::Permit(d, _)
            | Decoder::Recursive(_, d) => d.for_each_call_mut(f),
            #[cfg(feature = "format_enforce")]
            Decoder::Enforce(d) => d.for_each_call_mut(f),
        }
    }
}

impl Program {
    /// The default for [`Self::set_recursion_limit`].
    pub const DEFAULT_RECURSION_LIMIT: usize = 256;

    pub(crate) fn new() -> Self {
        let decoders = Vec::new();
        Program {
            decoders,
            recursion_limit: Self::DEFAULT_RECURSION_LIMIT,
        }
    }

    /// Sets how many decoders of recursive levels (levels registered by
    /// [`FormatModule::define_batch_recvar`] or [`FormatModule::define_batch_with`]) may
    /// be running at once, nested within each other; a call that would exceed it fails with
    /// [`DecodeErrorKind::RecursionLimit`]. Defaults to [`Self::DEFAULT_RECURSION_LIMIT`].
    ///
    /// The limit counts nested calls, not stack space, so it prevents a stack overflow only if
    /// the stack can hold that many: how much each call takes depends on the format, the build
    /// profile and what the thread's stack size is. Nested BSON documents, for instance, count two
    /// calls per level of nesting. The count is per thread, and is shared by any programs running
    /// nested within each other on that thread.
    pub fn set_recursion_limit(&mut self, limit: usize) {
        self.recursion_limit = limit;
    }

    /// See [`Self::set_recursion_limit`].
    pub fn recursion_limit(&self) -> usize {
        self.recursion_limit
    }

    pub fn run<'input>(&self, input: ReadCtxt<'input>) -> DecodeResult<(Value, ReadCtxt<'input>)> {
        let (v, rest) = self.decoders[0]
            .0
            .parse(self, &Scope::Empty, ReadStream::from_ctxt(input))?
            .extract_warn();
        Ok((v, rest.into_ctxt()))
    }
}

// `Scope`/`MultiScope`/`SingleScope`/`DecoderScope`/`ViewScope`/`ScopeEntry`/`View` are generic
// over the leaf value representation (`Value` here, `ParsedValue` for `LocScope` et al. in
// `loc_decoder.rs`) and defined once in `crate::scope` as `GScope<'a, V>` and friends.
pub use crate::scope::{DecoderScope, MultiScope, Scope, ScopeEntry, SingleScope, View, ViewScope};

/// Applies a lifetime-preserving transformation to a reference held behind a [`std::borrow::Cow`],
/// referencing when possible and forcing ownership only when necessary.
pub(crate) fn cow_map<'a, T, U>(x: Cow<'a, T>, f: impl for<'i> Fn(&'i T) -> &'i U) -> Cow<'a, U>
where
    T: 'static + Clone,
    U: 'static + Clone + ToOwned,
{
    match x {
        Cow::Borrowed(x) => Cow::Borrowed(f(x)),
        Cow::Owned(x) => Cow::Owned(f(&x).to_owned()),
    }
}

/// Like [`cow_map`], but applies a closure argument `f` that itself returns a `Cow<'i, U>` value (instead of a `&'i U` value)
pub(crate) fn cow_remap<'a, T, U>(
    x: Cow<'a, T>,
    f: impl for<'i> Fn(&'i T) -> Cow<'i, U>,
) -> Cow<'a, U>
where
    T: 'static + Clone,
    U: 'static + Clone + ToOwned,
{
    match x {
        Cow::Borrowed(x) => f(x),
        Cow::Owned(x) => Cow::Owned(f(&x).into_owned()),
    }
}

#[cfg(test)]
#[allow(clippy::redundant_clone)]
mod tests;
