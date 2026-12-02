use num_traits::{One, one};
use std::borrow::Cow;
use std::ops::{Bound, RangeBounds};

pub use crate::byte_set::ByteSet;
pub use crate::numeric::eval::*;
pub use crate::parser::{
    Parser, View,
    error::{PResult, ParseError, Permissible},
};
// NOTE - required by the closures synthesized for `eval_fallback` call-sites in generated code
pub use num_bigint::BigInt;
pub use num_traits::{CheckedAdd, CheckedDiv, CheckedMul, CheckedRem, CheckedSub};
pub use smallsorts::{
    self as allsorts,
    binary::{
        U8, U16Be, U32Be, U64Be,
        read::{ReadArray, ReadCtxt, ReadUnchecked},
    },
};

/// Trait implemented over marker-type proxies that implement the most natural parse for their
pub trait CommonObject {
    type Args<'a>: Sized;
    type Output<'a>: Sized;

    fn parse<'input>(
        p: &mut Parser<'input>,
        args: Self::Args<'input>,
    ) -> PResult<Self::Output<'input>>;

    fn parse_offset<'input>(
        view: View<'input>,
        offset: usize,
        args: Self::Args<'input>,
    ) -> PResult<Self::Output<'input>> {
        let mut p = Parser::from(view.offset(offset)?);
        Self::parse(&mut p, args)
    }

    fn parse_nullable_offset<'input>(
        view: View<'input>,
        offset: usize,
        args: Self::Args<'input>,
    ) -> PResult<Option<Self::Output<'input>>> {
        if offset == 0 {
            Ok(None)
        } else {
            Ok(Some(Self::parse_offset(view, offset, args)?))
        }
    }
}

/// Performs a checked_sub operation, returning an error if the result would be negative
#[macro_export]
macro_rules! try_sub {
    ( $x:expr_2021, $y:expr_2021, $trace:expr_2021 ) => {
        match $x.checked_sub($y) {
            Some(z) => z,
            None => {
                return Err(ParseError::UnsoundOperation(
                    Some("underflow on subtraction"),
                    $trace,
                ))
            }
        }
    };
}

/// `Numeric` trait to support the code-generation pipeline for the `IntSucc` and `IntPred` unary operations defined in the `numeric` engine.
pub trait Numeric {
    /// Computes the predecessor `x - 1`.
    ///
    /// This should produce the same result and behavior as `x - 1`, including for edge-cases.
    fn pred(self) -> Self;

    /// Computes the successor `x + 1`.
    ///
    /// This should produce the same result and behavior as `x + 1`, including for edge-cases.
    fn succ(self) -> Self;
}

impl<T> Numeric for T
where
    T: One + std::ops::Sub<Output = T> + std::ops::Add<Output = T>,
{
    #[inline]
    fn pred(self) -> Self {
        self - one()
    }

    #[inline]
    fn succ(self) -> Self {
        self + one()
    }
}

// REVIEW - after introducing the Numeric trait, the standalone `succ` and `pred` functions can be phased out once all references to them have been migrated
#[inline]
pub fn pred<T>(x: T) -> T
where
    T: One + std::ops::Sub<Output = T>,
{
    x - one()
}

#[inline]
pub fn succ<T>(x: T) -> T
where
    T: One + std::ops::Add<Output = T>,
{
    x + one()
}

/// Helper for normalizing both `&Vec<T>` and `&[T]` to `&[T]`.
///
/// # Examples
///
/// ```
/// # use doodle::prelude::slice_all;
/// let v = vec![true, false];
/// assert_eq!(slice_all(&v), slice_all(&v[..]));
/// ```
pub fn slice_all<'a, T, Arr>(buf: &'a Arr) -> &'a [T]
where
    Arr: ?Sized + AsRef<[T]>,
{
    buf.as_ref()
}

/// Performs a flat-map operation taking an iterator over `T` and returning a vector over `U`.
///
/// Will short-circuit if `f` returns an `Err` at any point, preserving the error returned.
pub fn try_flat_map_vec<T, U, E, F>(iter: impl Iterator<Item = T>, f: F) -> Result<Vec<U>, E>
where
    F: Fn(T) -> Result<Vec<U>, E>,
{
    let mut res: Vec<U> = Vec::new();
    for x in iter {
        let mut y = f(x)?;
        res.append(&mut y);
    }
    Ok(res)
}

/// Performs a flat-map operation where the function `f` that successively yields each new span of new elements
/// to append, relies in some fashion on the current value of the accumulated list being extended.
///
/// Like [`try_flat_map_vec`], will short-circuit if `f` returns an `Err` at any point, preserving the error returned.
pub fn try_flat_map_append_vec<T, U, E, F>(iter: impl Iterator<Item = T>, f: F) -> Result<Vec<U>, E>
where
    F: Fn((&[U], T)) -> Result<Vec<U>, E>,
{
    let mut res: Vec<U> = Vec::new();
    for x in iter {
        let mut y = f((&res, x))?;
        res.append(&mut y);
    }
    Ok(res)
}

/// Joins two slices into a single vector via iterator chaining, returning the result
pub fn seq_append<T, S>(lhs: impl AsRef<S>, rhs: impl AsRef<S>) -> Vec<T>
where
    T: Clone,
    for<'a> &'a S: IntoIterator<Item = &'a T>,
{
    let lhs_iter = lhs.as_ref().into_iter().cloned();
    let rhs_iter = rhs.as_ref().into_iter().cloned();
    Iterator::chain(lhs_iter, rhs_iter).collect()
}

/// Performs a fold/reduce-style operation on a given list, starting from an initial accumulator value
/// and replacing it with the evaluation of `f(accum, elem)` for each element in the iterator, in order.
///
/// Will short-circuit if `f` ever returns `Err(_)`, preserving the error returned.
pub fn try_fold_left_curried<T, V, E, F>(
    iter: impl Iterator<Item = T>,
    init: V,
    f: F,
) -> Result<V, E>
where
    F: Fn((V, T)) -> Result<V, E>,
{
    let mut accum = init;
    for x in iter {
        let new_accum = f((accum, x))?;
        accum = new_accum;
    }
    Ok(accum)
}

/// Stateful flat-map over a fallible closure, that short-circuits on first `Err`
///
/// `try_fold_map_curried` expands an iterable sequence (in practice, almost always slice-based, e.g. `Vec`)
/// over one type `T` into a `Vec<U>`, through a stateful flat-map driven by `f`, which maps `(accum, x)` to
/// `(new_accum, ys)` or returns `Err`.
///
/// Every iteration, the return value of `f` is used to simultaneously update the state-value (accumulator)
/// and to extend the `Vec<U>` we ultimately return.
///
/// The state-value is only used internally in each subsequent call to `f`, and is discarded once the iteration
/// over `iter` is finished, with only the finished `Vec<U>` being returned.
///
/// If at any point `f` returns `Err`, the entire function short-circuits and returns that error.
///
/// # Notes
///
/// This function is the prelude backing-function for [`Expr::FlatMapAccum`](crate::Expr::FlatMapAccum).
pub fn try_fold_map_curried<T, U, V, E, F>(
    iter: impl Iterator<Item = T>,
    init: V,
    f: F,
) -> Result<Vec<U>, E>
where
    F: Fn((V, T)) -> Result<(V, Vec<U>), E>,
{
    let mut res: Vec<U> = Vec::new();
    let mut accum = init;
    for x in iter {
        let (new_accum, mut y) = f((accum, x))?;
        res.append(&mut y);
        accum = new_accum;
    }
    Ok(res)
}

/// Performs a binary search through a slice sorted (ascending) by `f`, returning the first
/// (leftmost) element such that `f(elem) == query`, or `None` if there is none.
pub fn find_by_key_sorted<T, K>(mut f: impl FnMut(&T) -> K, query: K, slice: &[T]) -> Option<&T>
where
    K: Ord + Copy,
{
    let ix = slice.partition_point(|x| f(x) < query);
    slice.get(ix).filter(|x| f(x) == query)
}

/// Performs a linear search through a slice, returning the first element such that
/// `f(elem) == query`.
///
/// Short-circuiting, and does not bother to check any further elements after a match is
/// found. This means that even if there are multiple candidate matches, only the first
/// is encountered and returned.
pub fn find_by_key_first<T, K>(mut f: impl FnMut(&T) -> K, query: K, slice: &[T]) -> Option<&T>
where
    K: Eq + Copy,
{
    slice.iter().find(|x| f(x) == query)
}

/// Performs a linear search from the end of a slice, returning the last element such that
/// `f(elem) == query`.
pub fn find_by_key_last<T, K>(mut f: impl FnMut(&T) -> K, query: K, slice: &[T]) -> Option<&T>
where
    K: Eq + Copy,
{
    slice.iter().rev().find(|x| f(x) == query)
}

/// As [`find_by_key_sorted`], for a byte-string key ordered lexicographically. `f` borrows the key
/// from each element when it is stored there, and otherwise builds it (`Cow::Owned`).
pub fn find_by_bytes_key_sorted<'a, T>(
    f: impl Fn(&T) -> Cow<'_, [u8]>,
    query: &[u8],
    slice: &'a [T],
) -> Option<&'a T> {
    let ix = slice.partition_point(|x| f(x).as_ref() < query);
    slice.get(ix).filter(|x| f(x).as_ref() == query)
}

/// As [`find_by_key_first`], for a byte-string key, borrowed or built as in
/// [`find_by_bytes_key_sorted`].
pub fn find_by_bytes_key_first<'a, T>(
    f: impl Fn(&T) -> Cow<'_, [u8]>,
    query: &[u8],
    slice: &'a [T],
) -> Option<&'a T> {
    slice.iter().find(|x| f(x).as_ref() == query)
}

/// As [`find_by_key_last`], for a byte-string key, borrowed or built as in
/// [`find_by_bytes_key_sorted`].
pub fn find_by_bytes_key_last<'a, T>(
    f: impl Fn(&T) -> Cow<'_, [u8]>,
    query: &[u8],
    slice: &'a [T],
) -> Option<&'a T> {
    slice.iter().rev().find(|x| f(x).as_ref() == query)
}

pub fn u16le(input: (u8, u8)) -> u16 {
    u16::from_le_bytes([input.0, input.1])
}

pub fn u16be(input: (u8, u8)) -> u16 {
    u16::from_be_bytes([input.0, input.1])
}

pub fn u32le(input: (u8, u8, u8, u8)) -> u32 {
    u32::from_le_bytes([input.0, input.1, input.2, input.3])
}

pub fn u32be(input: (u8, u8, u8, u8)) -> u32 {
    u32::from_be_bytes([input.0, input.1, input.2, input.3])
}

pub fn u64le(input: (u8, u8, u8, u8, u8, u8, u8, u8)) -> u64 {
    u64::from_le_bytes([
        input.0, input.1, input.2, input.3, input.4, input.5, input.6, input.7,
    ])
}

pub fn u64be(input: (u8, u8, u8, u8, u8, u8, u8, u8)) -> u64 {
    u64::from_be_bytes([
        input.0, input.1, input.2, input.3, input.4, input.5, input.6, input.7,
    ])
}

/// Constructs a new vector containing `value` repeated `count` times.
///
/// The code-generator casts the count to `usize` at the call site, whatever its unsigned type.
pub fn dup_n<T: Clone>(count: usize, value: T) -> Vec<T> {
    Vec::from_iter(std::iter::repeat_n(value, count))
}

/// Parses a DEFLATE-style huffman code-length table, with optional code-value table to reconsider the lengths
/// passed in as applying to a custom ordering of the available symbols whose lengths we are interested in.
///
/// For Fixed Huffman, lengths will be the standard `[8+, 9+, 7+, 8+]` sequence directly specifying LL code-lengths in order.
///
/// For Dynamic Huffman, lengths initially be the CL code-lengths reordered by `code_values` according to the shuffle
/// `[16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15]`. Once the CL table is parsed and expanded,
/// this function will be re-used for each of the dynamic LL code-length and distance code-length tables, independently,
/// and code_values unset.
pub fn parse_huffman(
    lengths: impl AsRef<[u8]>,
    code_values: Option<Vec<u8>>,
) -> impl for<'a> Fn(&mut Parser<'a>) -> PResult<u16> {
    let lengths = lengths
        .as_ref()
        .iter()
        .map(|n| *n as usize)
        .collect::<Vec<usize>>();
    let lengths = match code_values {
        None => lengths,
        Some(e) => {
            let values = e.iter().map(|n| (*n).into()).collect::<Vec<usize>>();
            let mut new_lengths = [0].repeat(values.len());
            for i in 0..lengths.len() {
                new_lengths[values[i]] = lengths[i];
            }
            new_lengths
        }
    };
    join_fallible(make_huffman_decoder(&lengths))
}

type ParseFn<'f, T> = Box<dyn 'f + for<'a> Fn(&mut Parser<'a>) -> PResult<T>>;

/// Monad-joins `PResult<impl Fn(&mut Parser) -> PResult<u16>>` into either the exact closure passed in,
/// or a closure that always returns the error passed in.
// NOTE - this is hardcoded to only work for `u16`-parsers, but could be polymorphic if necessary
fn join_fallible<'f, F>(rf: PResult<F>) -> ParseFn<'f, u16>
where
    F: 'f + for<'a> Fn(&mut Parser<'a>) -> PResult<u16>,
{
    match rf {
        Ok(f) => Box::new(f),
        Err(e) => Box::new(move |_| Err(e.clone())),
    }
}

/// Constructs and returns a parse-function for a given natural-order prefix-code-length table, according
/// to the canonical prefix-code reconstruction algorithm used in DEFLATE.
pub fn make_huffman_decoder(
    lengths: &[usize],
) -> PResult<impl for<'a> Fn(&mut Parser<'a>) -> PResult<u16> + use<>> {
    let max_length = *lengths.iter().max().unwrap();
    let mut bl_count = [0].repeat(max_length + 1);

    for len in lengths {
        bl_count[*len] += 1;
    }

    let mut next_code = [0].repeat(max_length + 1);
    let mut code = 0;
    bl_count[0] = 0;

    for bits in 1..max_length + 1 {
        code = (code + bl_count[bits - 1]) << 1;
        next_code[bits] = code;
    }

    let mut driver = huffman::HuffmanDriver::new();

    for (n, &len) in lengths.iter().enumerate() {
        if len != 0 {
            driver.push(bit_range(len, next_code[len]), n.try_into().unwrap())?;
            next_code[len] += 1;
        }
    }

    Ok(move |p: &mut Parser<'_>| driver.parse_one(p))
}

pub(crate) mod huffman {
    use crate::parser::error::{DataStateError, StateError};

    use super::{PResult, ParseError, Parser};

    #[derive(Clone, Debug)]
    pub(super) struct HuffmanDriver {
        tree_root: HuffmanNode,
    }

    #[derive(Clone, Debug, Default, Hash)]
    pub(super) enum HuffmanNode {
        #[default]
        Empty,
        Leaf(u16),
        Branch {
            children: [Box<HuffmanNode>; 2],
        },
    }

    impl HuffmanNode {
        pub fn is_leaf(&self) -> bool {
            matches!(self, Self::Leaf(..))
        }

        pub fn unpack(&self) -> u16 {
            let &HuffmanNode::Leaf(value) = self else {
                panic!("unpack called on non-leaf")
            };
            value
        }

        pub fn insert(&mut self, suffix: &[u8], value: u16) -> PResult<()> {
            match (self, suffix) {
                (this @ &mut HuffmanNode::Empty, []) => {
                    *this = HuffmanNode::Leaf(value);
                    Ok(())
                }
                (this, []) | (this @ HuffmanNode::Leaf(..), &[_, ..]) => {
                    let trace = crate::parser::error::mk_trace(&(this, suffix, value));
                    Err(ParseError::UnsoundOperation(
                        Some("huffman code collision"),
                        trace,
                    ))
                }
                (this @ &mut HuffmanNode::Empty, &[b @ (0 | 1), ..]) => {
                    let mut children = [Box::new(HuffmanNode::Empty), Box::new(HuffmanNode::Empty)];
                    match children[b as usize].insert(&suffix[1..], value) {
                        Ok(()) => {}
                        Err(_e) => {
                            eprintln!("{this:?}");
                            return Err(_e);
                        }
                    }
                    *this = HuffmanNode::Branch { children };
                    Ok(())
                }
                (HuffmanNode::Branch { children }, &[b @ (0 | 1), ..]) => {
                    children[b as usize].insert(&suffix[1..], value)
                }
                (_, &[other, ..]) => {
                    unreachable!("suffix of huffman code begins with {other} != 0, 1")
                }
            }
        }

        pub fn follow(&self, b: u8) -> Result<&Self, DescentError> {
            match self {
                HuffmanNode::Empty => Err(DescentError::FromEmpty),
                HuffmanNode::Leaf(_) => Err(DescentError::FromLeaf),
                HuffmanNode::Branch { children } => Ok(&*children[b as usize]),
            }
        }
    }

    #[derive(Clone, Debug, PartialEq, PartialOrd, Eq, Ord, Hash, Copy)]
    pub enum DescentError {
        FromLeaf,
        FromEmpty,
    }

    impl std::fmt::Display for DescentError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                DescentError::FromLeaf => write!(f, "attempted to descend from a leaf node"),
                DescentError::FromEmpty => write!(f, "attempted to descend from an empty node"),
            }
        }
    }

    impl HuffmanDriver {
        pub fn new() -> Self {
            Self {
                tree_root: HuffmanNode::Empty,
            }
        }

        pub fn push(&mut self, code: Vec<u8>, value: u16) -> PResult<()> {
            self.tree_root.insert(&code[..], value)
        }

        pub fn parse_one(&self, p: &mut Parser<'_>) -> PResult<u16> {
            let mut node = &self.tree_root;

            while !node.is_leaf() {
                let b = p.read_byte()?;

                node = match node.follow(b) {
                    Ok(node) => node,
                    Err(e) => {
                        return Err(ParseError::InternalError(StateError::Data(
                            DataStateError::HuffmanDescentError(e),
                        )));
                    }
                }
            }
            Ok(node.unpack())
        }
    }
}

fn bit_range(nbits: usize, value: usize) -> Vec<u8> {
    let mut fs = Vec::with_capacity(nbits);
    for i in 0..nbits {
        let r = nbits - 1 - i;
        let b = ((value & (1 << r)) >> r) != 0;
        fs.push(bit_as_u8(b));
    }
    fs
}

fn bit_as_u8(b: bool) -> u8 {
    if b { 1 } else { 0 }
}

pub fn extend_from_within_ext(vs: &mut Vec<u8>, range: std::ops::Range<usize>) {
    match range.end_bound() {
        Bound::Excluded(&range_max) if range_max <= vs.len() => vs.extend_from_within(range),
        Bound::Included(&last_ix) if last_ix < vs.len() => vs.extend_from_within(range),
        Bound::Unbounded => panic!("cannot extend indefinitely"),
        _ => {
            for i in range {
                vs.push(vs[i])
            }
        }
    }
}

pub fn slice_ext<T: Copy>(vs: &[T], range: std::ops::Range<usize>) -> Cow<'_, [T]> {
    match range.end_bound() {
        Bound::Excluded(&range_max) if range_max <= vs.len() => Cow::Borrowed(&vs[range]),
        Bound::Included(&last_ix) if last_ix < vs.len() => Cow::Borrowed(&vs[range]),
        Bound::Unbounded => panic!("cannot extend indefinitely"),
        _ => {
            let mut ret = Vec::with_capacity(range.len());
            for i in range {
                if i >= vs.len() {
                    let j = i - vs.len();
                    ret.push(ret[j]);
                } else {
                    ret.push(vs[i]);
                }
            }
            Cow::Owned(ret)
        }
    }
}

#[inline]
/// Returns a boolean indicating whether we are finished processing a bounded repetition (`Format::RepeatBetween`)
/// given whether we are out of available repeats (`out_of_reps`), and based on whether the current length (repetition count)
/// is in the half-open range `[min, max)`, or otherwise under `min` or exactly at `max`.
///
/// Will return an error if `out_of_reps` is true and `len < min`.
pub fn repeat_between_finished(
    out_of_reps: bool,
    len: usize,
    min: usize,
    max: usize,
) -> PResult<bool> {
    assert!(
        min <= max,
        "bad repeat-count instance: min is greater than max: ({min} > {max})"
    );
    assert!(
        len <= max,
        "bad repeat-count state: len has exceeded max ({len} > {max})"
    );

    if out_of_reps && len < min {
        return Err(ParseError::InsufficientRepeats);
    };
    Ok(out_of_reps || len == max)
}
