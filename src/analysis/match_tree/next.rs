use super::*;

#[derive(PartialEq, Eq, Hash, Debug)]
pub enum MaybeTyped<'a, U: ?Sized, T: ?Sized> {
    Untyped(&'a U),
    Typed(&'a T),
}

impl<'a, U: ?Sized + 'a, T: ?Sized + 'a> Clone for MaybeTyped<'a, U, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, U: ?Sized + 'a, T: ?Sized + 'a> Copy for MaybeTyped<'a, U, T> {}

pub(crate) type MTFormatRef<'a> = MaybeTyped<'a, Format, TypedFormat<GenType>>;
pub(crate) type MTFormatSlice<'a> = MaybeTyped<'a, [Format], [TypedFormat<GenType>]>;

/// Incremental decomposition of a Format into a partially consumed head
/// sub-format, and a possibly-empty tail of remaining sub-formats.
///
/// All variants other than [`Next::Empty`] and [`Next::Union`] implicitly have a tail-recursive
/// element, which is invariably the final positional argument for that variant. In the case of
/// [`Next::Union`], the recursive descent is symmetric and may be balanced arbitrarily.
#[derive(PartialEq, Eq, Hash, Debug)]
pub(crate) enum Next<'a> {
    Empty,
    Union(Rc<Next<'a>>, Rc<Next<'a>>),
    Cat(MTFormatRef<'a>, Rc<Next<'a>>),
    Sequence(MTFormatSlice<'a>, Rc<Next<'a>>),
    Repeat(MTFormatRef<'a>, Rc<Next<'a>>),
    RepeatCount(usize, MTFormatRef<'a>, Rc<Next<'a>>),
    RepeatMax(usize, MTFormatRef<'a>, Rc<Next<'a>>), // dual to [RepeatCount] for 0..=N repeats
    RepeatBetween(usize, usize, MTFormatRef<'a>, Rc<Next<'a>>), // extension of RepeatMax/RepeatCount for N..=M repeats
    Slice(usize, Rc<Next<'a>>, Rc<Next<'a>>),
    Peek(Rc<Next<'a>>, Rc<Next<'a>>),
    PeekNot(Rc<Next<'a>>, Rc<Next<'a>>),
    /// Stands in for an unknown continuation while working out whether a format's compiled
    /// decoder depends on its continuation (see [`NextDependence`]). Behaves exactly like
    /// [`Next::Empty`] for lookahead, but records in the [`CycleGuard`] that it was consulted.
    /// Never part of a continuation that a decoder is compiled against.
    Probe,
}

impl Next<'_> {
    /// Obtains a unique identifier for `next` based on its `Rc` pointer-address, to use as a discriminator
    /// when tracking particular continuations for [`CycleGuard`].
    pub(crate) fn as_ptr_addr(next: &Rc<Next<'_>>) -> NextPtrAddr {
        Rc::as_ptr(next) as *const () as usize
    }
}

impl<'a> Next<'a> {
    /// Smart constructor for [`Next::Cat`]. When `content` is transparent to lookahead (it neither
    /// consumes bytes nor constrains what may follow, e.g. a trailing `Format::Compute`), wrapping
    /// it around `next` adds no real information but *does* add a structurally distinct `Next`
    /// layer - which, for a self-referential reference compiled under it, can miss `decoder_map`'s
    /// `(level, next)` cache and queue a doomed duplicate compile (see `doc/RECURSION.md`'s
    /// mechanism 4). Returns `next` directly in that case, and `Next::Empty` when `content` accepts
    /// without consulting `next` at all (see [`LookaheadEffect`]).
    ///
    /// Merely matching zero bytes is not enough: a zero-width `Peek`/`PeekNot`/`Fail` still
    /// constrains the lookahead of whatever precedes it.
    pub(crate) fn cat(content: MTFormatRef<'a>, next: Rc<Next<'a>>) -> Rc<Next<'a>> {
        let effect = match content {
            MaybeTyped::Untyped(f) => f.lookahead_effect(),
            MaybeTyped::Typed(f) => f.lookahead_effect(),
        };
        match effect {
            LookaheadEffect::Transparent => next,
            LookaheadEffect::Terminal => Rc::new(Next::Empty),
            LookaheadEffect::Opaque => Rc::new(Next::Cat(content, next)),
        }
    }

    /// Smart constructor for [`Next::Sequence`]: analogous to [`Self::cat`], but for a `Tuple`/
    /// `Sequence`'s trailing field-suffix as a whole, whose effect is that of its first element
    /// that isn't transparent; an empty or all-transparent suffix is transparent (the previously
    /// special-cased `remaining == []` case falls out of this for free).
    pub(crate) fn sequence(content: MTFormatSlice<'a>, next: Rc<Next<'a>>) -> Rc<Next<'a>> {
        let effect = match content {
            MaybeTyped::Untyped(fs) => {
                LookaheadEffect::of_sequence(fs.iter().map(Format::lookahead_effect))
            }
            MaybeTyped::Typed(fs) => {
                LookaheadEffect::of_sequence(fs.iter().map(TypedFormat::lookahead_effect))
            }
        };
        match effect {
            LookaheadEffect::Transparent => next,
            LookaheadEffect::Terminal => Rc::new(Next::Empty),
            LookaheadEffect::Opaque => Rc::new(Next::Sequence(content, next)),
        }
    }

    /// Returns `next` with whatever follows its first `budget` bytes (by minimum match length)
    /// replaced by [`Next::Empty`].
    ///
    /// A `MatchTree` never looks more than [`MATCH_TREE_MAX_DEPTH`] bytes past its decision
    /// point, and a level's decision points all precede the continuation it is compiled against,
    /// so truncating that continuation at that many bytes cannot change the compiled decoder; nor
    /// can truncating it at fewer bytes than the level consults of it (see
    /// [`NextDependence::lookahead_budget`]). It does bound the continuations a recursive level is compiled against, each of which would
    /// otherwise be a new `(level, next)` decoder-cache key, with no end to the keys when every
    /// level of nesting extends the continuation.
    pub(crate) fn truncated(
        next: &Rc<Next<'a>>,
        module: &FormatModule,
        budget: usize,
    ) -> Rc<Next<'a>> {
        Self::truncate(next, module, budget).unwrap_or_else(|| next.clone())
    }

    /// Low-level helper for [`Self::truncated`]: returns `None` if nothing needs truncating.
    fn truncate(next: &Rc<Next<'a>>, module: &FormatModule, budget: usize) -> Option<Rc<Next<'a>>> {
        let min_len = |f: MTFormatRef<'a>| match f {
            MaybeTyped::Untyped(f) => f.match_bounds(module).min,
            MaybeTyped::Typed(f) => f.match_bounds().min,
        };
        if budget == 0 {
            return match next.as_ref() {
                Next::Empty => None,
                _ => Some(Rc::new(Next::Empty)),
            };
        }
        match next.as_ref() {
            Next::Empty | Next::Probe => None,
            // never part of a continuation that a level is compiled against
            Next::Slice(..) | Next::Peek(..) | Next::PeekNot(..) => None,
            Next::Union(n1, n2) => {
                let t1 = Self::truncate(n1, module, budget);
                let t2 = Self::truncate(n2, module, budget);
                if t1.is_none() && t2.is_none() {
                    return None;
                }
                Some(Rc::new(Next::Union(
                    t1.unwrap_or_else(|| n1.clone()),
                    t2.unwrap_or_else(|| n2.clone()),
                )))
            }
            Next::Cat(f, n) => {
                let rest = Self::truncate(n, module, budget.saturating_sub(min_len(*f)))?;
                Some(Rc::new(Next::Cat(*f, rest)))
            }
            Next::Sequence(fs, n) => {
                let mut used = 0;
                match fs {
                    MaybeTyped::Untyped(fs) => {
                        for f in fs.iter() {
                            used += f.match_bounds(module).min;
                            if used >= budget {
                                break;
                            }
                        }
                    }
                    MaybeTyped::Typed(fs) => {
                        for f in fs.iter() {
                            used += f.match_bounds().min;
                            if used >= budget {
                                break;
                            }
                        }
                    }
                }
                let rest = Self::truncate(n, module, budget.saturating_sub(used))?;
                Some(Rc::new(Next::Sequence(*fs, rest)))
            }
            Next::Repeat(a, n) => {
                let rest = Self::truncate(n, module, budget)?;
                Some(Rc::new(Next::Repeat(*a, rest)))
            }
            Next::RepeatMax(k, a, n) => {
                let rest = Self::truncate(n, module, budget)?;
                Some(Rc::new(Next::RepeatMax(*k, *a, rest)))
            }
            Next::RepeatCount(k, a, n) => {
                let used = k.saturating_mul(min_len(*a));
                let rest = Self::truncate(n, module, budget.saturating_sub(used))?;
                Some(Rc::new(Next::RepeatCount(*k, *a, rest)))
            }
            Next::RepeatBetween(lo, hi, a, n) => {
                let used = lo.saturating_mul(min_len(*a));
                let rest = Self::truncate(n, module, budget.saturating_sub(used))?;
                Some(Rc::new(Next::RepeatBetween(*lo, *hi, *a, rest)))
            }
        }
    }
}
