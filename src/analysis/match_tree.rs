use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::rc::Rc;

use anyhow::{Result as AResult, anyhow};

use crate::byte_set::ByteSet;
use crate::codegen::typed_format::{GenType, TypedFormat};
use crate::format::LookaheadEffect;
use crate::read::ReadStream;
use crate::{Expr, Format, FormatModule};

mod lookahead;
pub(crate) use lookahead::NextDependence;
#[cfg(test)]
pub(crate) use lookahead::lookahead_analyses;

mod next;
pub use next::MaybeTyped;
pub(crate) use next::{MTFormatRef, Next};

/// A single choice-point in a conceptual [MatchTree] structure.
#[derive(Clone, Debug)]
pub(crate) struct MatchTreeStep<'a> {
    pub(crate) accept: bool,
    pub(crate) branches: Vec<(ByteSet, Rc<Next<'a>>)>,
}

/// The superposition of choice-points at a common descent-depth into a conceptual [MatchTree] structure.
#[derive(Clone, Debug)]
struct MatchTreeLevel<'a> {
    accept: Option<usize>,
    branches: Vec<(ByteSet, LevelBranch<'a>)>,
}

/// A bundle of follow-sets with an externally significant index, e.g. into an array of decoders
type LevelBranch<'a> = HashSet<(usize, Rc<Next<'a>>)>;

thread_local! {
    // `Format` is not `Sync`, so a `'static` instance is leaked once per thread instead.
    static ANY_BYTE: &'static Format = Box::leak(Box::new(Format::Byte(ByteSet::full())));
}

/// Any single byte, for over-approximating continuations (see [`MatchTreeStep::any_bytes`]).
fn any_byte() -> &'static Format {
    ANY_BYTE.with(|f| *f)
}

/// Maximum number of bytes of lookahead a [`MatchTree`] examines past its decision point.
pub(crate) const MATCH_TREE_MAX_DEPTH: usize = 80;

#[derive(Default)]
struct NextUsage {
    reached_probe: bool,
    trailer: Option<NextPtrAddr>,
    /// Maximum number of bytes of `trailer` that are read, over all possible paths
    trailer_bytes_read: usize,
}

/// A byte-level prefix-tree evaluated to a fixed depth.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct MatchTree {
    pub(crate) accept: Option<usize>,
    pub(crate) branches: Vec<(ByteSet, MatchTree)>,
}

/// Alias used for semantic transparency of the `usize` value used to identify `Rc<Next>`-values within [`CycleGuard`]
type NextPtrAddr = usize;

/// Tracks which levels are currently being eagerly expanded within a single top-level [`MatchTreeStep`]
/// construction (one iteration of [`MatchTreeLevel::try_grow`]'s per-index loop), so that construction
/// terminates instead of recursing forever on a self-referential format.
///
/// Upon visiting `Format::ItemVar` (or the elaborated equivalent, `TypedFormat::FormatCall`),
/// the referenced level is 'opened' (i.e. inserted into `open_levels`) just before recursing
/// into the [`MatchTreeStep::from_format`] on `module.get_format(level)`, and is removed immediately
/// after that call returns.
///
/// # Notes
///
/// In order to distinguish true recursion from sibling-nodes that happen to call into the same level
/// before any additional bytes are read, we track, for each level in the open-set, an 'exit'
/// continuation; this is the `next` value in-hand at the time that we saw the `ItemVar`
/// we are descending into the level for. We can then automatically close a level once
/// we call `MatchTreeStep::from_next` on its exit-continuation, as that means that the
/// full content of the format at that level has been processed. This is done to prevent
/// the second instance of the level from being viewed as a self-recursive descent when
/// it is actually a juxtaposition of nullable format-calls.
///
/// Exits are matched by `Rc` pointer identity: the continuation stays alive for as long as its level is open,
/// so no other live `Next` can share its address, and a structurally equal but separately
/// allocated continuation is simply not recognized as an exit (conservative, never unsound).
///
/// If a level would be added to `open_levels` for the second time, then there must be a zero-progress cycle
/// (provided that a fresh `CycleGuard` is instantiated for each separate pass within [`MatchTreeLevel::try_grow`]).
/// When this happens, `has_cycle` is set to true (and `cycle_level` to the re-entered level), and the
/// return value can be arbitrarily chosen as `MatchTreeStep::reject()`; the calling
/// `MatchTreeLevel::try_grow` is responsible for checking `has_cycle`, and if it is set, then
/// [`MatchTreeError::Cycle`] is returned.
#[derive(Default)]
pub(crate) struct CycleGuard {
    /// Each open level, mapped to the address of the continuation (`exit`) it was opened with.
    open_levels: HashMap<usize, NextPtrAddr>,
    pub(crate) has_cycle: bool,
    /// The first level found to be re-entered, if any.
    cycle_level: Option<usize>,
    /// Whether [`Next::Probe`] was consulted.
    reached_probe: bool,
    /// Address of the trailing continuation that marks the boundary of 'the original Format node we are analyzing' and 'what comes after it'
    trailer: Option<NextPtrAddr>,
    /// Whether `trailer` was consulted
    reached_trailer: bool,
}

impl CycleGuard {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Constructs a [`CycleGuard`] with a specific `trailer` marking the possibly-truncated `Next`-value that
    /// marks the frontier of additional context we read only for formats that 'depend-on-next'.
    fn with_trailer(trailer: Option<NextPtrAddr>) -> Self {
        Self {
            trailer,
            ..Self::default()
        }
    }

    /// Inserts `level` into the open-set, with `exit` the continuation its body is walked under,
    /// updating `has_cycle` based on whether the insertion was novel (i.e. setting it to `true`
    /// if the `level` was already open).
    ///
    /// Returns the value of `self.has_cycle`.
    fn open(&mut self, level: usize, exit: &Rc<Next<'_>>) -> bool {
        if self.open_levels.contains_key(&level) {
            self.has_cycle = true;
            self.cycle_level.get_or_insert(level);
        } else {
            self.open_levels.insert(level, Next::as_ptr_addr(exit));
        }
        self.has_cycle
    }

    /// Closes, and returns, every open level whose `exit` is `next`: the walk is leaving those
    /// levels' bodies. [`Self::reenter`] must be called with the result once the walk of `next`
    /// returns, since other paths through those bodies may still be explored afterwards.
    fn leave(&mut self, next: &Rc<Next<'_>>) -> Vec<(usize, NextPtrAddr)> {
        if self.open_levels.is_empty() {
            return Vec::new();
        }
        let addr = Next::as_ptr_addr(next);
        let left: Vec<(usize, NextPtrAddr)> = self
            .open_levels
            .iter()
            .filter(|(_, exit)| **exit == addr)
            .map(|(level, exit)| (*level, *exit))
            .collect();
        for (level, _) in &left {
            self.open_levels.remove(level);
        }
        left
    }

    /// Reopens the levels returned by [`Self::leave`].
    fn reenter(&mut self, left: Vec<(usize, NextPtrAddr)>) {
        self.open_levels.extend(left);
    }

    /// Marks `level` as closed, removing it from the open-set.
    ///
    /// This should be called after returning from a recursive call to [`MatchTreeStep::from_format`] on `module.get_format(level)`.
    fn close(&mut self, level: usize) {
        self.open_levels.remove(&level);
    }
}

// SECTION - fundamental constructors and combinators for MatchTreeStep
impl<'a> MatchTreeStep<'a> {
    /// Returns a `MatchTreeStep` that rejects all inputs without branching.
    fn reject() -> MatchTreeStep<'a> {
        MatchTreeStep {
            accept: false,
            branches: vec![],
        }
    }

    /// Returns a `MatchTreeStep` that accepts all inputs without branching.
    fn accept() -> MatchTreeStep<'a> {
        MatchTreeStep {
            accept: true,
            branches: vec![],
        }
    }

    /// Constructs a `MatchTreeStep` consisting of a single branch, defined by the argument values.
    fn branch(bs: ByteSet, next: Rc<Next<'a>>) -> MatchTreeStep<'a> {
        MatchTreeStep {
            accept: false,
            branches: vec![(bs, next)],
        }
    }

    /// Modifies a `MatchTreeStep` in place, so that it will accept a new branch given by the argument values.
    fn union_branch(&mut self, mut bs: ByteSet, next: Rc<Next<'a>>) {
        let mut branches = Vec::new();
        for (bs0, next0) in self.branches.iter_mut() {
            let common = bs0.intersection(&bs);
            if !common.is_empty() {
                let orig = bs0.difference(&bs);
                if !orig.is_empty() {
                    branches.push((orig, next0.clone()));
                }
                *bs0 = common;
                *next0 = Rc::new(Next::Union(next0.clone(), next.clone()));
                bs = bs.difference(bs0);
            }
        }
        if !bs.is_empty() {
            self.branches.push((bs, next));
        }
        self.branches.append(&mut branches);
    }

    /// Combines two `MatchTreeSteps` into their logical union
    fn union(mut self, other: MatchTreeStep<'a>) -> MatchTreeStep<'a> {
        self.accept = self.accept || other.accept;
        for (bs, next) in other.branches {
            self.union_branch(bs, next);
        }
        self
    }

    /// Returns a modified version of `self` that rejects any input that is not
    /// accepted by `peek`.
    fn peek(mut self, peek: MatchTreeStep<'a>) -> MatchTreeStep<'a> {
        if peek.accept {
            // can ignore peek as it has already accepted
        } else if self.accept {
            // can ignore self as it has already accepted
            self.accept = peek.accept;
            self.branches = peek.branches;
        } else {
            // take the intersection of peek and self branches
            let mut branches = Vec::new();
            for (bs1, next1) in self.branches {
                for (bs2, next2) in &peek.branches {
                    let bs = bs1.intersection(bs2);
                    if !bs.is_empty() {
                        let next = Rc::new(Next::Peek(next1.clone(), next2.clone()));
                        branches.push((bs, next));
                    }
                }
            }
            self.branches = branches;
        }
        self
    }

    /// Returns a modified version of `self` that rejects any input that is
    /// accepted by `peek`.
    fn peek_not(mut self, peek: MatchTreeStep<'a>) -> MatchTreeStep<'a> {
        if peek.accept {
            self.accept = false;
            self.branches = Vec::new();
        } else {
            let mut branches = Vec::new();
            for (bs1, next1) in self.branches.into_iter() {
                let mut diff = bs1;
                for (bs2, next2) in &peek.branches {
                    let common = bs1.intersection(bs2);
                    if !common.is_empty() {
                        let next = Rc::new(Next::PeekNot(next1.clone(), next2.clone()));
                        branches.push((common, next));
                    }
                    diff = diff.difference(bs2);
                }
                if !diff.is_empty() {
                    branches.push((diff, next1.clone()));
                }
            }
            self.branches = branches;
        }
        self
    }
}
// !SECTION

// SECTION - conversion methods specialized to constructing a `MatchTreeStep` from particular formats
impl<'a> MatchTreeStep<'a> {
    /// Constructs a [MatchTreeStep] that accepts a given series of sequential formats, with a trailing sequence of partially-consumed formats ([`Next`]s).
    fn from_sequential(
        module: &'a FormatModule,
        fields: &'a [Format],
        next: Rc<Next<'a>>,
        guard: &mut CycleGuard,
    ) -> MatchTreeStep<'a> {
        match fields.split_first() {
            None => Self::from_next(module, next, guard),
            Some((f, fs)) => Self::from_format(
                module,
                f,
                Rc::new(Next::Sequence(MaybeTyped::Untyped(fs), next)),
                guard,
            ),
        }
    }

    /// Constructs a [MatchTreeStep] that accepts a fixed-count repetition of a given format, with a trailing sequence of partially-consumed formats ([`Next`]s).
    fn from_repeat_count(
        module: &'a FormatModule,
        n: usize,
        format: &'a Format,
        next: Rc<Next<'a>>,
        guard: &mut CycleGuard,
    ) -> MatchTreeStep<'a> {
        if n > 0 {
            Self::from_format(
                module,
                format,
                Rc::new(Next::RepeatCount(n - 1, MaybeTyped::Untyped(format), next)),
                guard,
            )
        } else {
            Self::from_next(module, next, guard)
        }
    }

    /// Constructs a [MatchTreeStep] that accepts a repetition whose count is bounded above and below, with a trailing sequence of partially-consumed formats ([`Next`]s)
    ///
    /// The format in question will repeat an arbitrary number of times between `min` and `max`, where `min_max ::= (min, max)`
    ///
    /// Presupposes that the invariant `max >= min` is upheld.
    fn from_repeat_between(
        module: &'a FormatModule,
        min_max: (usize, usize),
        format: &'a Format,
        next: Rc<Next<'a>>,
        guard: &mut CycleGuard,
    ) -> MatchTreeStep<'a> {
        let (min, max) = min_max;
        assert!(
            min <= max,
            "min-max pair ({min}, {max}) incoherent (min > max)",
        );
        if min == max {
            Self::from_repeat_count(module, min, format, next, guard)
        } else if min > 0 {
            Self::from_format(
                module,
                format,
                Rc::new(Next::RepeatBetween(
                    min - 1,
                    max - 1,
                    MaybeTyped::Untyped(format),
                    next,
                )),
                guard,
            )
        } else {
            Self::from_next(
                module,
                Rc::new(Next::RepeatMax(
                    max,
                    MaybeTyped::Untyped(format),
                    next.clone(),
                )),
                guard,
            )
        }
    }

    /// Constructs a [`MatchTreeStep`] that matches the various possible align-offset versions of `next`.
    ///
    /// For a given value of `n`, builds a `MatchTreeStep` that represents up to `n - 1` repetitions
    /// of any single byte, followed by `next`.
    ///
    /// For `n == 1`, builds directly from `next`.
    fn from_align(
        module: &'a FormatModule,
        next: Rc<Next<'a>>,
        n: NonZeroUsize,
        guard: &mut CycleGuard,
    ) -> MatchTreeStep<'a> {
        match n.get() {
            1 => Self::from_next(module, next, guard), // guaranteed to already be in alignment
            // skips up to `n - 1` bytes, depending on the position
            n => Self::from_next(
                module,
                Rc::new(Next::RepeatMax(
                    n - 1,
                    MaybeTyped::Untyped(any_byte()),
                    next,
                )),
                guard,
            ),
        }
    }

    /// Constructs a [MatchTreeStep] from a given (partial) format `inner` and a slice-length `n`
    pub fn from_slice(
        module: &'a FormatModule,
        n: usize,
        inner: Rc<Next<'a>>,
        next: Rc<Next<'a>>,
        guard: &mut CycleGuard,
    ) -> MatchTreeStep<'a> {
        if n > 0 {
            let mut tree = Self::from_next(module, inner, guard);
            tree.accept = false;
            if tree.branches.is_empty() {
                let next = Rc::new(Next::Slice(n - 1, Rc::new(Next::Empty), next.clone()));
                tree.branches.push((ByteSet::full(), next));
            } else {
                for (_bs, inside) in tree.branches.iter_mut() {
                    *inside = Rc::new(Next::Slice(n - 1, inside.clone(), next.clone()));
                }
            }
            tree
        } else {
            Self::from_next(module, next.clone(), guard)
        }
    }

    /// Over-approximates a format whose byte-level language cannot be modelled here as `Σ*`,
    /// followed by `next`. A `MatchTree` can then never tell it apart from an alternative by what
    /// the alternative reads, so such a choice is rejected (as ambiguous or needing too much
    /// lookahead) rather than settled by treating the format as matching nothing.
    fn any_bytes(
        module: &'a FormatModule,
        next: Rc<Next<'a>>,
        guard: &mut CycleGuard,
    ) -> MatchTreeStep<'a> {
        Self::from_next(
            module,
            Rc::new(Next::Repeat(MaybeTyped::Untyped(any_byte()), next)),
            guard,
        )
    }
}
// !SECTION

// SECTION - Core convertors from `Next`-values
impl<'a> MatchTreeStep<'a> {
    /// Constructs a [MatchTreeStep] from a [`Next`]
    fn from_next(
        module: &'a FormatModule,
        next: Rc<Next<'a>>,
        guard: &mut CycleGuard,
    ) -> MatchTreeStep<'a> {
        if Some(Next::as_ptr_addr(&next)) == guard.trailer {
            guard.reached_trailer = true;
        }
        let left = guard.leave(&next);
        let step = Self::from_next_inner(module, next, guard);
        guard.reenter(left);
        step
    }

    /// The body of [`Self::from_next`], once any levels exited by `next` have been closed.
    fn from_next_inner(
        module: &'a FormatModule,
        next: Rc<Next<'a>>,
        guard: &mut CycleGuard,
    ) -> MatchTreeStep<'a> {
        match next.as_ref() {
            Next::Empty => Self::accept(),
            Next::Probe => {
                guard.reached_probe = true;
                Self::accept()
            }
            Next::Union(next1, next2) => {
                let tree1 = Self::from_next(module, next1.clone(), guard);
                let tree2 = Self::from_next(module, next2.clone(), guard);
                tree1.union(tree2)
            }
            Next::Cat(f, next) => {
                let next0: Rc<Next<'a>> = next.clone();
                MatchTreeStep::<'a>::from_mt_format(module, *f, next0, guard)
            }
            Next::Sequence(fields, next) => {
                let next = next.clone();
                match fields {
                    MaybeTyped::Untyped(fields) => match fields.split_first() {
                        None => Self::from_next(module, next, guard),
                        Some((f, fs)) => Self::from_format(
                            module,
                            f,
                            Rc::new(Next::Sequence(MaybeTyped::Untyped(fs), next)),
                            guard,
                        ),
                    },
                    MaybeTyped::Typed(fields) => match fields.split_first() {
                        None => Self::from_next(module, next, guard),
                        Some((f, fs)) => Self::from_gt_format(
                            module,
                            f,
                            Rc::new(Next::Sequence(MaybeTyped::Typed(fs), next)),
                            guard,
                        ),
                    },
                }
            }
            Next::Repeat(a, next0) => {
                let tree = MatchTreeStep::<'a>::from_next(module, next0.clone(), guard);
                let next1 = next.clone();
                tree.union(MatchTreeStep::<'a>::from_mt_format(
                    module, *a, next1, guard,
                ))
            }
            Next::RepeatBetween(n, m, a, next0) => {
                let min = *n;
                let max = *m;
                if min == max {
                    log::warn!("RepeatBetween({min}, {max}) converted to RepeatCount({min})");
                    let next1 = Next::RepeatCount(min, *a, next0.clone());
                    return Self::from_next(module, Rc::new(next1), guard);
                }
                if min > 0 {
                    Self::from_mt_format(
                        module,
                        *a,
                        Rc::new(Next::RepeatBetween(min - 1, max - 1, *a, next0.clone())),
                        guard,
                    )
                } else {
                    Self::from_next(
                        module,
                        Rc::new(Next::RepeatMax(max, *a, next0.clone())),
                        guard,
                    )
                }
            }
            Next::RepeatMax(n, a, next0) => {
                let n = *n;
                if n == 0 {
                    Self::from_next(module, next0.clone(), guard)
                } else {
                    let tree0 = MatchTreeStep::<'a>::from_next(module, next0.clone(), guard);
                    tree0.union(MatchTreeStep::<'a>::from_mt_format(
                        module,
                        *a,
                        Rc::new(Next::RepeatMax(n - 1, *a, next0.clone())),
                        guard,
                    ))
                }
            }
            Next::RepeatCount(n, a, next0) => {
                let n = *n;
                let next = next0.clone();
                if n > 0 {
                    Self::from_mt_format(
                        module,
                        *a,
                        Rc::new(Next::RepeatCount(n - 1, *a, next)),
                        guard,
                    )
                } else {
                    Self::from_next(module, next, guard)
                }
            }
            Next::Slice(n, inside, next0) => {
                Self::from_slice(module, *n, inside.clone(), next0.clone(), guard)
            }
            Next::Peek(next1, next2) => {
                let tree1 = Self::from_next(module, next1.clone(), guard);
                let tree2 = Self::from_next(module, next2.clone(), guard);
                tree1.peek(tree2)
            }
            Next::PeekNot(next1, next2) => {
                let tree1 = Self::from_next(module, next1.clone(), guard);
                let tree2 = Self::from_next(module, next2.clone(), guard);
                tree1.peek_not(tree2)
            }
        }
    }
}
// !SECTION

// SECTION - utility methods related to recursion
impl<'a> MatchTreeStep<'a> {
    /// Internal helper to dedup and simplify the common ItemVar/FormatCall handling between `from_format` and `from_gt_format`
    ///
    /// Opens `level` in `guard`, returning `Self::reject` if `level` was already open (a zero-progress cycle; see
    /// [`CycleGuard`]). Otherwise, computes `f(guard)`, yielding its value after marking `level` as closed.
    ///
    /// # Notes
    ///
    /// `exit` is the Rc-wrapped [`Next`] continuation immediately following the `ItemVar`/`FormatCall` whose level we are
    /// guarding descent into. It is recorded (as a [`NextPtrAddr`]) so that [`Self::from_next`] can close `level` once the
    /// walk leaves its body and continues into `exit`. It plays no part in detecting a cycle, which depends on `level`
    /// alone.
    ///
    /// While `level` is open, no byte has been consumed since entering it (the walk stops at the first byte), so reaching
    /// `level` again means re-entering it from within its own body without progress, i.e. left recursion. A sibling
    /// reference to the same, possibly zero-width, level (the second `B` in `B ~ B ~ 'x'`) is only reached through
    /// `exit`, by which point `level` has been closed.
    ///
    /// This guard serves only to prevent left recursion; formats it accepts may still fail elsewhere (e.g. as ambiguous).
    fn guarded<F>(level: usize, exit: &Rc<Next<'a>>, guard: &mut CycleGuard, f: F) -> Self
    where
        F: FnOnce(&mut CycleGuard) -> Self,
    {
        if guard.open(level, exit) {
            return Self::reject();
        }
        let step = f(guard);
        guard.close(level);
        step
    }
}
// !SECTION

// SECTION - high-level `Format`-to-`MatchTreeStep` convertors
impl<'a> MatchTreeStep<'a> {
    pub fn from_mt_format(
        module: &'a FormatModule,
        f: MTFormatRef<'a>,
        next: Rc<Next<'a>>,
        guard: &mut CycleGuard,
    ) -> MatchTreeStep<'a> {
        match f {
            MaybeTyped::Untyped(f) => Self::from_format(module, f, next, guard),
            MaybeTyped::Typed(tf) => Self::from_gt_format(module, tf, next, guard),
        }
    }

    pub fn from_gt_format(
        module: &'a FormatModule,
        f: &'a TypedFormat<GenType>,
        next: Rc<Next<'a>>,
        guard: &mut CycleGuard,
    ) -> MatchTreeStep<'a> {
        match f {
            TypedFormat::FormatCall(_, level, ..) => {
                Self::guarded(*level, &next.clone(), guard, move |guard| {
                    Self::from_format(module, module.get_format(*level), next, guard)
                })
            }
            TypedFormat::Fail(_) => Self::reject(),
            TypedFormat::EndOfInput => Self::accept(),
            TypedFormat::Align(n) => Self::from_align(module, next, *n, guard),
            TypedFormat::Phantom(..) => Self::from_next(module, next, guard),
            TypedFormat::SkipRemainder => Self::any_bytes(module, Rc::new(Next::Empty), guard),
            TypedFormat::Byte(bs) => Self::branch(*bs, next),
            TypedFormat::Variant(_, _label, f) => {
                Self::from_gt_format(module, f, next.clone(), guard)
            }
            TypedFormat::SkipTo(_, f) => Self::any_bytes(
                module,
                Rc::new(Next::Cat(MaybeTyped::Typed(f.as_ref()), next)),
                guard,
            ),
            TypedFormat::Union(_, branches) | TypedFormat::UnionNondet(_, branches) => {
                let mut tree = Self::reject();
                for f in branches {
                    tree = tree.union(Self::from_gt_format(module, f, next.clone(), guard));
                }
                tree
            }
            TypedFormat::Sequence(_, fields) | TypedFormat::Tuple(_, fields) => {
                match fields.split_first() {
                    None => Self::from_next(module, next, guard),
                    Some((f, fs)) => Self::from_gt_format(
                        module,
                        f,
                        Rc::new(Next::Sequence(MaybeTyped::Typed(fs), next)),
                        guard,
                    ),
                }
            }
            TypedFormat::Repeat(_, a) => {
                let tree = Self::from_next(module, next.clone(), guard);
                tree.union(Self::from_gt_format(
                    module,
                    a,
                    Rc::new(Next::Repeat(MaybeTyped::Typed(a), next.clone())),
                    guard,
                ))
            }
            TypedFormat::ForEach(_, _expr, _lbl, a) => {
                let tree = Self::from_next(module, next.clone(), guard);
                // FIXME - we might want a more robust solution to nullable formats in ForEach
                let bounds = a.match_bounds();
                if bounds.min() == 0 {
                    match bounds.max() {
                        Some(0) => tree,
                        _ => Self::any_bytes(module, next, guard),
                    }
                } else {
                    tree.union(Self::from_gt_format(
                        module,
                        a,
                        Rc::new(Next::Repeat(MaybeTyped::Typed(a), next.clone())),
                        guard,
                    ))
                }
            }
            TypedFormat::Repeat1(_, a) => Self::from_gt_format(
                module,
                a,
                Rc::new(Next::Repeat(MaybeTyped::Typed(a), next.clone())),
                guard,
            ),
            TypedFormat::RepeatCount(_, expr, a) => {
                let bounds = expr.bounds();
                if let Some(n) = bounds.as_exact() {
                    {
                        let next = next.clone();
                        if n > 0 {
                            Self::from_gt_format(
                                module,
                                a,
                                Rc::new(Next::RepeatCount(n - 1, MaybeTyped::Typed(a), next)),
                                guard,
                            )
                        } else {
                            Self::from_next(module, next, guard)
                        }
                    }
                } else {
                    {
                        let n = bounds.min;
                        let next = Rc::new(Next::Empty);
                        if n > 0 {
                            Self::from_gt_format(
                                module,
                                a,
                                Rc::new(Next::RepeatCount(n - 1, MaybeTyped::Typed(a), next)),
                                guard,
                            )
                        } else {
                            Self::from_next(module, next, guard)
                        }
                    }
                }
            }
            TypedFormat::RepeatBetween(_, range, a) => {
                let (min, max) = (range.min(), range.max());
                if min == max {
                    let next = next.clone();
                    if min > 0 {
                        Self::from_gt_format(
                            module,
                            a,
                            Rc::new(Next::RepeatCount(min - 1, MaybeTyped::Typed(&**a), next)),
                            guard,
                        )
                    } else {
                        Self::from_next(module, next, guard)
                    }
                } else if min > 0 {
                    Self::from_gt_format(
                        module,
                        a,
                        Rc::new(Next::RepeatBetween(
                            min - 1,
                            max - 1,
                            MaybeTyped::Typed(&**a),
                            next,
                        )),
                        guard,
                    )
                } else {
                    Self::from_next(
                        module,
                        Rc::new(Next::RepeatMax(max, MaybeTyped::Typed(&**a), next.clone())),
                        guard,
                    )
                }
            }
            // as for `Format::RepeatUntilLast`/`RepeatUntilSeq`/`AccumUntil` in `from_format`
            TypedFormat::RepeatUntilLast(_, _expr, a) => {
                if a.is_nullable() {
                    Self::any_bytes(module, next, guard)
                } else {
                    Self::from_gt_format(
                        module,
                        a,
                        Rc::new(Next::Repeat(MaybeTyped::Typed(a), next)),
                        guard,
                    )
                }
            }
            TypedFormat::RepeatUntilSeq(_, _, a) | TypedFormat::AccumUntil(.., a) => {
                if a.is_nullable() {
                    Self::any_bytes(module, next, guard)
                } else {
                    Self::from_next(
                        module,
                        Rc::new(Next::Repeat(MaybeTyped::Typed(a), next)),
                        guard,
                    )
                }
            }
            TypedFormat::Maybe(_, _cond, a) => {
                let tree_some = Self::from_gt_format(module, a, next.clone(), guard);
                let tree_none = Self::from_next(module, next, guard);
                tree_none.union(tree_some)
            }
            TypedFormat::LiftedOption(_, None) => Self::from_next(module, next, guard),
            TypedFormat::LiftedOption(_, Some(a)) => Self::from_gt_format(module, a, next, guard),
            TypedFormat::Peek(_, a) => {
                let tree = Self::from_next(module, next.clone(), guard);
                let peek = Self::from_gt_format(module, a, Rc::new(Next::Empty), guard);
                tree.peek(peek)
            }
            TypedFormat::PeekNot(_, a) => {
                let tree = Self::from_next(module, next.clone(), guard);
                let peek = Self::from_gt_format(module, a, Rc::new(Next::Empty), guard);
                tree.peek_not(peek)
            }
            TypedFormat::Slice(_, expr, f) => {
                let inside = Rc::new(Next::Cat(
                    MaybeTyped::Typed(f.as_ref()),
                    Rc::new(Next::Empty),
                ));
                let bounds = expr.bounds();
                if let Some(n) = bounds.as_exact() {
                    Self::from_slice(module, n, inside, next, guard)
                } else {
                    Self::from_slice(module, bounds.min, inside, Rc::new(Next::Empty), guard)
                }
            }
            TypedFormat::Bits(_, _a) => Self::any_bytes(module, next, guard),
            TypedFormat::WithRelativeOffset(_, _base_addr, _offset, _a) => {
                Self::from_next(module, next, guard)
            }
            TypedFormat::Map(_, f, _) | TypedFormat::Where(_, f, _) => {
                Self::from_gt_format(module, f, next, guard)
            }

            TypedFormat::DecodeBytes(..)
            | TypedFormat::ParseFromView(..)
            | TypedFormat::Compute(..) => Self::from_next(module, next, guard),

            TypedFormat::Pos(_) => Self::from_next(module, next, guard),
            TypedFormat::Let(_, _name, _expr, f) => Self::from_gt_format(module, f, next, guard),
            TypedFormat::LetView(_, _name, f) => Self::from_gt_format(module, f, next, guard),
            TypedFormat::Match(_, _, branches) => {
                let mut tree = Self::reject();
                for (_, f) in branches {
                    tree = tree.union(Self::from_gt_format(module, f, next.clone(), guard));
                }
                tree
            }
            TypedFormat::Dynamic(_, _name, _expr, f) => {
                Self::from_gt_format(module, f, next, guard)
            }
            TypedFormat::Apply(..) => Self::any_bytes(module, next, guard),
            TypedFormat::MonadSeq(_, f0, f) | TypedFormat::LetFormat(_, f0, _, f) => {
                let next0 = Rc::new(Next::Cat(MaybeTyped::Typed(f), next));
                Self::from_gt_format(module, f0, next0, guard)
            }
            TypedFormat::Hint(_, _hint, f) => Self::from_gt_format(module, f, next, guard),
            TypedFormat::Permit(_, f, _expr) => Self::from_gt_format(module, f, next, guard),
            #[cfg(feature = "format_enforce")]
            TypedFormat::Enforce(_, f) => Self::from_gt_format(module, f, next, guard),
            TypedFormat::WithView(_, _ident, _vf) => Self::from_next(module, next, guard),
        }
    }
    /// Constructs a [MatchTreeStep] from an Format and a trailing [`Next`] value
    pub fn from_format(
        module: &'a FormatModule,
        f: &'a Format,
        next: Rc<Next<'a>>,
        guard: &mut CycleGuard,
    ) -> MatchTreeStep<'a> {
        match f {
            Format::ItemVar(level, _args, _views) => {
                let level = *level;
                Self::guarded(level, &next.clone(), guard, move |guard| {
                    Self::from_format(module, module.get_format(level), next, guard)
                })
            }
            Format::RecVar(_) => unreachable!(
                "Format::RecVar is rewritten to ItemVar at batch registration; never appears in a stored Format"
            ),
            // never decoded, so consumes nothing
            Format::Phantom(..) => Self::from_next(module, next, guard),
            Format::FailWith(_) => Self::reject(),
            Format::EndOfInput => Self::accept(),
            // consumes whatever remains, which only the empty continuation can follow
            Format::SkipRemainder => Self::any_bytes(module, Rc::new(Next::Empty), guard),
            // any bytes, then `f`, then `next`
            Format::SkipTo(f) => Self::any_bytes(
                module,
                Rc::new(Next::Cat(MaybeTyped::Untyped(f.as_ref()), next)),
                guard,
            ),
            Format::Align(n) => Self::from_align(module, next, *n, guard),
            Format::DecodeBytes(_bytes, _f) => Self::from_next(module, next, guard),
            Format::ParseFromView(_view, _f) => Self::from_next(module, next, guard),
            Format::Byte(bs) => Self::branch(*bs, next),
            Format::Variant(_label, f) => Self::from_format(module, f, next, guard),
            Format::Union(branches) | Format::UnionNondet(branches) => {
                let mut tree = Self::reject();
                for f in branches {
                    tree = tree.union(Self::from_format(module, f, next.clone(), guard));
                }
                tree
            }
            Format::Sequence(fields) | Format::Tuple(fields) => {
                Self::from_sequential(module, fields, next, guard)
            }
            Format::Repeat(a) => {
                let tree = Self::from_next(module, next.clone(), guard);
                tree.union(Self::from_format(
                    module,
                    a,
                    Rc::new(Next::Repeat(MaybeTyped::Untyped(a), next.clone())),
                    guard,
                ))
            }
            Format::ForEach(_expr, _lbl, a) => {
                let tree = Self::from_next(module, next.clone(), guard);
                // FIXME - we might want a more robust solution to nullable formats in ForEach
                let bounds = a.match_bounds(module);
                if bounds.min() == 0 {
                    match bounds.max() {
                        Some(0) => tree,
                        // `a*` cannot be walked when `a` is nullable
                        _ => Self::any_bytes(module, next, guard),
                    }
                } else {
                    tree.union(Self::from_format(
                        module,
                        a,
                        Rc::new(Next::Repeat(MaybeTyped::Untyped(a), next.clone())),
                        guard,
                    ))
                }
            }
            Format::Repeat1(a) => Self::from_format(
                module,
                a,
                Rc::new(Next::Repeat(MaybeTyped::Untyped(a), next.clone())),
                guard,
            ),
            Format::RepeatCount(expr, a) => {
                let bounds = expr.bounds();
                if let Some(n) = bounds.as_exact() {
                    Self::from_repeat_count(module, n, a, next.clone(), guard)
                } else {
                    Self::from_repeat_count(module, bounds.min, a, Rc::new(Next::Empty), guard)
                }
            }
            Format::RepeatBetween(range, a) => Self::from_repeat_between(
                module,
                (range.min(), range.max()),
                a,
                next.clone(),
                guard,
            ),
            // when to stop is decided by the values read, so these are modelled by the repetitions
            // they could make: at least one `a` for `RepeatUntilLast`, any number for the others
            Format::RepeatUntilLast(_expr, a) => {
                if a.is_nullable(module) {
                    Self::any_bytes(module, next, guard)
                } else {
                    Self::from_format(
                        module,
                        a,
                        Rc::new(Next::Repeat(MaybeTyped::Untyped(a), next)),
                        guard,
                    )
                }
            }
            Format::RepeatUntilSeq(_, a) | Format::AccumUntil(.., a) => {
                if a.is_nullable(module) {
                    Self::any_bytes(module, next, guard)
                } else {
                    Self::from_next(
                        module,
                        Rc::new(Next::Repeat(MaybeTyped::Untyped(a), next)),
                        guard,
                    )
                }
            }
            Format::Maybe(_expr, a) => {
                let tree_some = Self::from_format(module, a, next.clone(), guard);
                let tree_none = Self::from_next(module, next, guard);
                tree_some.union(tree_none)
            }
            Format::Peek(a) => {
                let tree = Self::from_next(module, next.clone(), guard);
                let peek = Self::from_format(module, a, Rc::new(Next::Empty), guard);
                tree.peek(peek)
            }
            Format::PeekNot(a) => {
                let tree = Self::from_next(module, next.clone(), guard);
                let peek = Self::from_format(module, a, Rc::new(Next::Empty), guard);
                tree.peek_not(peek)
            }
            Format::Slice(expr, f) => {
                let inside = Rc::new(Next::Cat(
                    MaybeTyped::Untyped(f.as_ref()),
                    Rc::new(Next::Empty),
                ));
                let bounds = expr.bounds();
                if let Some(n) = bounds.as_exact() {
                    Self::from_slice(module, n, inside, next, guard)
                } else {
                    Self::from_slice(module, bounds.min, inside, Rc::new(Next::Empty), guard)
                }
            }
            // bit-level, so has no byte-level language to model
            Format::Bits(_a) => Self::any_bytes(module, next, guard),
            // reads elsewhere, consuming nothing here
            Format::WithRelativeOffset(_addr, _offset, _a) => Self::from_next(module, next, guard),
            Format::Map(f, _expr) => Self::from_format(module, f, next, guard),
            Format::Where(f, _expr) => Self::from_format(module, f, next, guard),
            Format::Pos => Self::from_next(module, next, guard),
            Format::Compute(_expr) => Self::from_next(module, next, guard),
            Format::Let(_name, _expr, f) => Self::from_format(module, f, next, guard),
            Format::LetView(_name, f) => {
                // FIXME - does the construction of a view-binding affect our matchtree?
                Self::from_format(module, f, next, guard)
            }
            // REVIEW - it isn't fully clear whether Permit should affect the matchtree in some way...
            Format::Permit(f, _) => Self::from_format(module, f, next, guard),
            #[cfg(feature = "format_enforce")]
            Format::Enforce(f) => Self::from_format(module, f, next, guard),
            Format::Match(_, branches) => {
                let mut tree = Self::reject();
                for (_, f) in branches {
                    tree = tree.union(Self::from_format(module, f, next.clone(), guard));
                }
                tree
            }
            Format::Dynamic(_name, _expr, f) => Self::from_format(module, f, next, guard),
            // a dynamically built format, whose language is unknown here
            Format::Apply(_name) => Self::any_bytes(module, next, guard),
            Format::MonadSeq(f0, f) | Format::LetFormat(f0, _, f) => {
                let next0 = Rc::new(Next::Cat(MaybeTyped::Untyped(f), next));
                Self::from_format(module, f0, next0, guard)
            }
            Format::Hint(_hint, f) => Self::from_format(module, f, next, guard),
            Format::LiftedOption(None) => Self::from_next(module, next, guard),
            Format::LiftedOption(Some(f)) => Self::from_format(module, f, next, guard),
            // REVIEW - is this a sound implementation?
            Format::WithView(_ident, _vf) => Self::from_next(module, next, guard),
        }
    }
}
// !SECTION

/// Reason why [`MatchTreeLevel::try_grow`] (and hence [`MatchTree::try_build`]) failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MatchTreeError {
    /// A zero-progress cycle through `level` was detected by the [`CycleGuard`].
    Cycle { level: usize },
    /// Two distinct indices both accept at the same point, so no amount of lookahead can decide
    /// between them.
    Ambiguous { accepted: usize, conflicting: usize },
    /// The lookahead-depth limit was reached without a decisive choice of index.
    DepthExhausted,
}

impl MatchTreeError {
    /// Describes why construction failed, naming the level of a cycle as registered in `module`.
    fn describe(&self, module: &FormatModule) -> String {
        match self {
            MatchTreeError::Cycle { level } => format!(
                "zero-progress recursive cycle through `{}`",
                module.get_name(*level)
            ),
            MatchTreeError::Ambiguous {
                accepted,
                conflicting,
            } => format!(
                "alternatives {accepted} and {conflicting} both accept the same input, so no \
                 amount of lookahead can decide between them"
            ),
            MatchTreeError::DepthExhausted => format!(
                "alternatives cannot be told apart within {MATCH_TREE_MAX_DEPTH} bytes of lookahead"
            ),
        }
    }
}

impl<'a> MatchTreeLevel<'a> {
    /// Constructs a `MatchTreeLevel` that unconditionally rejects all inputs without branching.
    fn reject() -> MatchTreeLevel<'a> {
        MatchTreeLevel {
            accept: None,
            branches: vec![],
        }
    }

    /// Attempts to modify `self` such that `index` is marked as the unique index of the accepting format.
    ///
    /// Returns `Err(i)` if a different index `i` was already marked as accepting, and `Ok(())` otherwise.
    fn merge_accept(&mut self, index: usize) -> Result<(), usize> {
        match self.accept {
            None => {
                self.accept = Some(index);
                Ok(())
            }
            Some(i) if i == index => Ok(()),
            Some(i) => Err(i),
        }
    }

    /// Adds a new branch to `self` using a predicate byte-set and its associated follow-set,
    fn merge_branch(&mut self, index: usize, mut bs: ByteSet, next: Rc<Next<'a>>) {
        let mut new_branches = Vec::new();
        // For each bs0, nexts in the extant branches of `self`:
        for (bs0, nexts) in self.branches.iter_mut() {
            let common = bs0.intersection(&bs);
            // If bs and bs0 are not disjoint:
            if !common.is_empty() {
                let orig = bs0.difference(&bs);
                if !orig.is_empty() {
                    // 1. Enqueue a branch predicated on `bs0 - bs` with an inherited follow-set
                    new_branches.push((orig, nexts.clone()));
                }
                // 2. Leave behind a branch predicated on `bs0 & bs`
                *bs0 = common;
                // 2a. Add the `next` parameter to the follow-set of the existing branch we modified in-place
                nexts.insert((index, next.clone()));
                // 3. Remove all bytes from `bs` that are now covered by the branch we modified in-place
                bs = bs.difference(bs0);
            }
        }
        // If any bytes of bs were completely unique among all extant branches:
        if !bs.is_empty() {
            // 1. Create a novel branch with the follow-set implied by the `next` parameter
            let mut nexts = HashSet::new();
            nexts.insert((index, next.clone()));
            self.branches.push((bs, nexts));
        }
        // Append all enqueued branches from the iteration above
        self.branches.append(&mut new_branches);
    }

    /// Extends the set of choice-points and follow-sets of `self` with a provided [`MatchTreeStep`].
    fn merge_step(
        mut self,
        index: usize,
        step: MatchTreeStep<'a>,
    ) -> Result<MatchTreeLevel<'a>, MatchTreeError> {
        if step.accept {
            self.merge_accept(index)
                .map_err(|accepted| MatchTreeError::Ambiguous {
                    accepted,
                    conflicting: index,
                })?;
        }
        for (bs, next) in step.branches {
            self.merge_branch(index, bs, next);
        }
        Ok(self)
    }

    /// Attempt to construct and return a `MatchTree` that unconditionally accepts
    /// the same, common format-index as all elements of the set `nexts`.
    ///
    /// If `nexts` is empty, the `MatchTree` returned will instead reject all input
    ///
    /// If `nexts` contains multiple associated indices, returns `None`
    fn accepts(nexts: &LevelBranch<'a>) -> Option<MatchTree> {
        let mut tree = Self::reject();
        for (i, _next) in nexts.iter() {
            tree.merge_accept(*i).ok()?;
        }
        Some(MatchTree {
            accept: tree.accept,
            branches: vec![],
        })
    }

    /// Attempts to accumulate a `MatchTree` recursively up to an overall depth of `depth` layers,
    /// with the immediate layer constructed based on a bundle of indexed choice-points ([`LevelBranch`]).
    ///
    /// If the depth limit has been reached without a decisive choice of which index to accept,
    /// returns [`MatchTreeError::DepthExhausted`]; if two indices accept at the same point,
    /// [`MatchTreeError::Ambiguous`]; and if a zero-progress cycle is detected,
    /// [`MatchTreeError::Cycle`].
    ///
    /// Otherwise, returns a `MatchTree` that is guaranteed to decide on a unique branch for
    /// all input within at most `depth` bytes of lookahead.
    ///
    /// If any step consults [`Next::Probe`], sets the corresponding field in `next_usage`.
    fn try_grow(
        module: &'a FormatModule,
        nexts: LevelBranch<'a>,
        depth: usize,
        next_usage: &mut NextUsage,
        offset: usize,
        trailer_offset: Option<usize>,
    ) -> Result<MatchTree, MatchTreeError> {
        if let Some(tree) = Self::accepts(&nexts) {
            Ok(tree)
        } else if depth > 0 {
            let mut tree = Self::reject();
            let mut tmp = Vec::from_iter(nexts);
            tmp.sort_by_key(|(ix, _)| *ix);
            let mut trailer_offset = trailer_offset;
            for (i, next) in tmp.into_iter() {
                let _next = next.clone();
                // instantiate a fresh CycleGuard to detect zero-progress ItemVar cycles in `from_next` call-stack
                let mut guard = CycleGuard::with_trailer(next_usage.trailer);
                let subtree = MatchTreeStep::from_next(module, next, &mut guard);
                next_usage.reached_probe |= guard.reached_probe;
                if guard.reached_trailer && trailer_offset.is_none() {
                    trailer_offset = Some(offset);
                }
                if guard.has_cycle {
                    // Upon detecting a zero-progress cycle, we know the format is not well-formed, and we return early to surface the error to the caller.
                    log::error!(
                        "zero-progress recursive cycle detected in format; cannot construct a valid match tree ({next:?})",
                        next = _next.as_ref()
                    );
                    let level = guard
                        .cycle_level
                        .expect("has_cycle is only set alongside cycle_level");
                    return Err(MatchTreeError::Cycle { level });
                }
                tree = tree.merge_step(i, subtree)?;
            }
            if let Some(trailer_offset) = trailer_offset {
                next_usage.trailer_bytes_read =
                    Ord::max(next_usage.trailer_bytes_read, offset - trailer_offset + 1);
            }
            let mut branches = Vec::new();
            for (bs, nexts) in tree.branches {
                let t = Self::try_grow(
                    module,
                    nexts,
                    depth - 1,
                    next_usage,
                    offset + 1,
                    trailer_offset,
                )?;
                branches.push((bs, t));
            }
            Ok(MatchTree {
                accept: tree.accept,
                branches,
            })
        } else {
            Err(MatchTreeError::DepthExhausted)
        }
    }
}

impl MatchTree {
    /// Returns the accepting index associated with the input-sequence starting from the current offset of `input`,
    /// looking ahead as many bytes as necessary until a definitive index is found or the lookahead limit is reached.
    ///
    /// Returns `None` if not enough lookahead remains to disambiguate multiple candidate indices.
    pub(crate) fn matches(&self, input: ReadStream<'_>) -> Option<usize> {
        match input.read_byte() {
            None => self.accept,
            Some((b, input)) => {
                for (bs, s) in &self.branches {
                    if bs.contains(b) {
                        return s.matches(input);
                    }
                }
                self.accept
            }
        }
    }

    /// Constructs a new `MatchTreeLevel` from an alternation of branches and a follow-set of partially decomposed formats,
    /// to within a fixed but externally opaque lookahead-depth.
    ///
    /// A `FormatModule` is also accepted to contextualize any contextually dependent formats, e.g. [`Format::ItemVar`]
    ///
    /// The compilers use [`Self::build_for`], which reports why construction failed.
    #[cfg(test)]
    pub(crate) fn build(
        module: &FormatModule,
        branches: &[Format],
        next: Rc<Next<'_>>,
    ) -> Option<MatchTree> {
        Self::try_build(module, branches, next).ok()
    }

    /// Builds the `MatchTree` for `branches` followed by `next`, or reports why it cannot be built.
    pub(crate) fn try_build(
        module: &FormatModule,
        branches: &[Format],
        next: Rc<Next<'_>>,
    ) -> Result<MatchTree, MatchTreeError> {
        Self::try_build_probed(module, branches, next, &mut NextUsage::default())
    }

    /// Like [`Self::try_build`], but as an error naming `what` (the format whose choice the tree
    /// would decide) along with why construction failed.
    pub(crate) fn build_for(
        module: &FormatModule,
        branches: &[Format],
        next: Rc<Next<'_>>,
        what: impl FnOnce() -> String,
    ) -> AResult<MatchTree> {
        Self::try_build(module, branches, next).map_err(|err| {
            anyhow!(
                "cannot build match tree for {}: {}",
                what(),
                err.describe(module)
            )
        })
    }

    /// Returns `true` if building the `MatchTree` for `branches` followed by `next` could consult
    /// a [`Next::Probe`] within `next`, i.e. if the tree could differ depending on what that probe
    /// stands for. A failed build also counts, since whether it fails can depend on the probe.
    fn reaches_probe(module: &FormatModule, branches: &[Format], next: Rc<Next<'_>>) -> bool {
        let mut next_usage = NextUsage::default();
        let res = Self::try_build_probed(module, branches, next, &mut next_usage);
        next_usage.reached_probe || res.is_err()
    }

    /// Computes the maximum possible number of bytes of `trailer` that must be available to read when constructing a `MatchTree`
    /// over the union of `branches` followed by `next`.
    ///
    /// When compiling the format-union implied by `branches`, the answer this method returns must be the shortest byte-length
    /// that the trailing continuation may be safely truncated to without affecting the decision-graph of the resulting decoder.
    ///
    /// # Notes
    ///
    /// `trailer` will always be a suffix of `next`, and they may often be the same; `trailer` is specifically
    /// 'the continuation following the enclosing format whose lookahead is being measured'. In contrast, `next` can also
    /// include partial-formats that fall after the branch-union, but which are still part of the node we are determining
    /// extra-lookahead requirements relative to.
    ///
    /// E.g. for entry format `Tuple(<Union>, X)`, `next` will end up being `X + trailer`.
    pub(crate) fn lookahead_into(
        module: &FormatModule,
        branches: &[Format],
        next: Rc<Next<'_>>,
        trailer: &Rc<Next<'_>>,
    ) -> usize {
        let mut next_usage = NextUsage {
            trailer: Some(Next::as_ptr_addr(trailer)),
            ..Default::default()
        };
        let res = Self::try_build_probed(module, branches, next, &mut next_usage);
        match res {
            Err(_) => MATCH_TREE_MAX_DEPTH,
            Ok(_) => next_usage.trailer_bytes_read,
        }
    }

    /// Internal helper for [`Self::try_build`]
    ///
    /// Takes an additional parameter to track a [`NextUsage`] value, which serves to record
    /// how many bytes of the trailing continuation (i.e. `next`) are required for lookahead
    /// purposes, across all branches.
    ///
    /// # Notes
    ///
    /// The mutated `NextUsage` argument tracks whether any path witnessed `Next::Probe`, as well
    /// as the maximum number of bytes of the 'trailer' continuation that any branch or
    /// decision-path ended up consulting.
    fn try_build_probed(
        module: &FormatModule,
        branches: &[Format],
        next: Rc<Next<'_>>,
        next_usage: &mut NextUsage,
    ) -> Result<MatchTree, MatchTreeError> {
        let mut nexts = HashSet::new();
        for (i, f) in branches.iter().enumerate() {
            nexts.insert((i, Rc::new(Next::Cat(MaybeTyped::Untyped(f), next.clone()))));
        }
        let offset = 0;
        let trailer_offset = None;
        MatchTreeLevel::try_grow(
            module,
            nexts,
            MATCH_TREE_MAX_DEPTH,
            next_usage,
            offset,
            trailer_offset,
        )
    }
}
