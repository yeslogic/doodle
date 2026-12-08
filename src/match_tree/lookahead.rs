use super::*;

/// Global (per FormatModule) cache structure recording 'depends-on-next' judgements for each level.
///
/// [`Compiler`](crate::decoder::Compiler) and [`GTCompiler`](crate::codegen::GTCompiler) use
/// `(level, next)` keying to store the converted `Decoder`/`TypedDecoder` for the format at a given level, for
/// each meaningfully distinct continuation that can appear after it in the format call-graph.
/// For any level whose format is continuation-agnostic, [`Next::Empty`] is always used, and thus
/// only one decoder is stored for that level. Otherwise, `(level, next)` is stored for each
/// distinct `next` (post-truncation) that is seen to follow a call to the format at `level`
/// within the format call-graph.
///
/// # Notes
///
/// A level depends on its continuation if some `MatchTree` built while compiling it can consult
/// that continuation (see [`MatchTree::reaches_probe`]), directly or within a level it calls
/// with a continuation that extends its own. This follows how both compilers thread
/// continuations through each `Format`; where they differ (`Maybe`, whose inner format codegen
/// compiles against the outer continuation and the interpreter against `Next::Empty`), the
/// answer covers both.
///
/// Recursive levels are resolved as a least fixpoint, a cycle at a time (see [`LevelAnalytics`]):
/// a level reached again while its own answer is being worked out is first assumed independent,
/// and a lookahead it is reached again for is first assumed to be 0. A `true` dependence answer is
/// always final, whatever the assumptions it was worked out under.
#[derive(Default)]
pub(crate) struct NextDependence<'a> {
    /// Analysis-cache for 'depends-on-next' as a raw boolean
    depends: LevelAnalytics,
    /// Analysis-cache for lookahead byte-depth
    lookahead: LevelAnalytics<(usize, Rc<Next<'a>>), usize>,
    /// Makes [`Self::call_continuation`] cut each continuation at [`MATCH_TREE_MAX_DEPTH`] bytes,
    /// as the compilers did before cutting to what a level consults, so that tests can compare
    /// the two.
    #[cfg(test)]
    cut_at_max_depth: bool,
}

/// Helper-struct for consolidating the design of 'depends-on-next' and 'lookahead byte-depth' caching
///
/// # Recursion
///
/// Values are worked out as a least fixpoint, over a cycle of keys at a time. A key reached again
/// while its own analysis is in progress is answered with an estimate (initially the `assumption`
/// passed to [`Self::enter`]), and a value worked out from an estimate is provisional: it is kept,
/// and reused, only while the outermost key it relied on (the head of its cycle) is still open.
/// When the head's analysis ends, it is run again if any estimate in the cycle turned out
/// different from the value it stood for, now starting from those values; otherwise the head's
/// value and the cycle's provisional values are all final. Each pass analyses each key of the
/// cycle at most once.
///
/// This relies on the analysis being monotone (a larger estimate never yields a smaller value)
/// for the passes to settle. The number of passes is capped regardless, see [`MAX_FIXPOINT_PASSES`].
struct LevelAnalytics<K = usize, V = bool> {
    /// Lookup table of finished judgments mapping level-based `K` to the analysis-value `V`
    finished: HashMap<K, V>,
    /// Keys currently being analysed (outermost first)
    frontier: Vec<FrontierEntry<K, V>>,
    /// Index of the earliest element in `frontier` whose estimate (or provisional value) the
    /// innermost key's analysis has relied on so far
    lowest_assumed: Option<usize>,
    /// Number of provisional values recorded so far, used to tell which heads received any
    /// while a given key was open (see [`FrontierEntry::last_stored`])
    stored: u64,
}

/// A key whose analysis is in progress, with the state of any cycle it heads.
struct FrontierEntry<K, V> {
    key: K,
    /// The value this key is answered with if it is reached again while open
    estimate: V,
    /// Whether this key has been answered with `estimate` during the current pass
    was_assumed: bool,
    /// Values worked out during the current pass that rely on this key's estimate, and on no
    /// estimate further out
    provisional: HashMap<K, V>,
    /// Estimates for keys of this cycle, other than this one, carried from one pass to the next
    estimates: HashMap<K, V>,
    /// Whether some estimate in this cycle differed from the value it stood for, so that the
    /// current pass must be followed by another
    changed: bool,
    /// Number of completed passes over this key's cycle
    passes: usize,
    /// The value of [`LevelAnalytics::stored`] after the most recent provisional value recorded
    /// under this key
    last_stored: u64,
}

/// Maximum number of passes [`LevelAnalytics`] runs over a cycle before answering its `top`
/// value for the cycle's head (see [`LevelAnalytics::exit`]). Lookahead values range over
/// `0..=MATCH_TREE_MAX_DEPTH`, so a monotone analysis settles well within this; reaching the cap
/// fails a debug assertion, as it suggests the analysis is not monotone.
const MAX_FIXPOINT_PASSES: usize = 2 * MATCH_TREE_MAX_DEPTH;

impl<K, V> std::default::Default for LevelAnalytics<K, V> {
    fn default() -> Self {
        Self {
            finished: Default::default(),
            frontier: Default::default(),
            lowest_assumed: Default::default(),
            stored: 0,
        }
    }
}

/// The state [`LevelAnalytics::enter`] sets aside for a key whose analysis it has opened, to be
/// passed to the matching [`LevelAnalytics::exit`].
struct AnalysisFrame {
    /// The key's position in `frontier`. Assumptions at lower positions concern keys further out
    /// than this one, and so outlive its analysis.
    depth: usize,
    /// The value of `lowest_assumed` before this key's analysis began, for `exit` to restore.
    outer_assumed: Option<usize>,
    /// The value of [`LevelAnalytics::stored`] when this key's analysis began
    opened_at: u64,
}

/// The result of [`LevelAnalytics::enter`].
enum AnalysisEntry<V> {
    /// No analysis is needed: this is the key's finished value, its provisional value, or the
    /// estimate for a key whose analysis is already in progress.
    Answered(V),
    /// The key's analysis has begun. The caller works out its value, then passes this frame and
    /// the value to [`LevelAnalytics::exit`].
    Opened(AnalysisFrame),
}

/// The result of [`LevelAnalytics::exit`].
enum AnalysisExit<V> {
    /// The key's analysis is over, with this value.
    Done(V),
    /// The key heads a cycle that needs another pass: the caller works out its value again and
    /// passes it to [`LevelAnalytics::exit`] with this frame.
    Again(AnalysisFrame),
}

impl<K: Eq + std::hash::Hash + Clone, V: Copy + PartialEq> LevelAnalytics<K, V> {
    /// Begins the analysis of `key`, unless it has an answer already.
    ///
    /// A key that is reached again while its own analysis is in progress is answered with its
    /// estimate, `assumption` unless an earlier pass over its cycle gave a value. Answering with
    /// an estimate or a provisional value is noted in `lowest_assumed`, since any value worked
    /// out from it may not hold once the analysis of the key it depends on finishes.
    ///
    /// Analysis is split into this method and [`Self::exit`], rather than a single method taking
    /// a closure, because working out a value needs mutable access to the [`NextDependence`] that
    /// owns this `LevelAnalytics`.
    fn enter(&mut self, key: K, assumption: V) -> AnalysisEntry<V> {
        if let Some(ret) = self.finished.get(&key) {
            return AnalysisEntry::Answered(*ret);
        }
        if let Some(pos) = self.frontier.iter().position(|e| e.key == key) {
            let entry = &mut self.frontier[pos];
            entry.was_assumed = true;
            self.lowest_assumed = min_opt(self.lowest_assumed, Some(pos));
            return AnalysisEntry::Answered(entry.estimate);
        }
        let mut estimate = assumption;
        for (pos, entry) in self.frontier.iter().enumerate() {
            if let Some(ret) = entry.provisional.get(&key) {
                self.lowest_assumed = min_opt(self.lowest_assumed, Some(pos));
                return AnalysisEntry::Answered(*ret);
            }
            if let Some(est) = entry.estimates.get(&key) {
                estimate = *est;
            }
        }
        let depth = self.frontier.len();
        self.frontier.push(FrontierEntry {
            key,
            estimate,
            was_assumed: false,
            provisional: HashMap::new(),
            estimates: HashMap::new(),
            changed: false,
            passes: 0,
            last_stored: 0,
        });
        let outer_assumed = self.lowest_assumed.take();
        AnalysisEntry::Opened(AnalysisFrame {
            depth,
            outer_assumed,
            opened_at: self.stored,
        })
    }

    /// Ends a pass over the innermost open key, whose result is `value`, where `frame` is the one
    /// [`Self::enter`] (or a previous `exit`) returned for that key.
    ///
    /// - If `value` relied on an estimate for a key further out in `frontier`, it is provisional,
    ///   and is kept under the outermost such key, together with any provisional values this key
    ///   held.
    /// - Otherwise, if this key heads a cycle that needs another pass, `Again` is returned, and
    ///   the caller works out the key's value afresh. After [`MAX_FIXPOINT_PASSES`] passes,
    ///   `top` is recorded instead.
    /// - Otherwise, `value` is recorded in `finished`, together with the cycle's provisional
    ///   values.
    ///
    /// `is_final` means that `value` holds no matter what any estimate turns out to be, so it is
    /// recorded regardless, and the assumptions it was computed under are not passed on to the
    /// keys further out.
    fn exit(&mut self, frame: AnalysisFrame, value: V, is_final: bool, top: V) -> AnalysisExit<V> {
        let depth = frame.depth;
        debug_assert_eq!(depth + 1, self.frontier.len());
        let Some(entry) = self.frontier.last() else {
            unreachable!("exit called on empty frontier")
        };
        let estimate_missed = entry.was_assumed && entry.estimate != value;
        let assumed_further_out = self.lowest_assumed.filter(|&pos| pos < depth);

        if estimate_missed {
            // values recorded under keys further out while this key was open may have relied on
            // its estimate
            for outer in &mut self.frontier[..depth] {
                if outer.last_stored > frame.opened_at {
                    outer.changed = true;
                }
            }
        }

        let entry = self.frontier.last_mut().unwrap();
        if !is_final && assumed_further_out.is_none() && (estimate_missed || entry.changed) {
            entry.passes += 1;
            if entry.passes < MAX_FIXPOINT_PASSES {
                entry.estimate = value;
                entry.was_assumed = false;
                entry.changed = false;
                entry.provisional.clear();
                self.lowest_assumed = None;
                return AnalysisExit::Again(frame);
            }
            debug_assert!(
                false,
                "fixpoint did not settle within {MAX_FIXPOINT_PASSES} passes; the analysis may not be monotone"
            );
            let entry = self.frontier.pop().unwrap();
            self.finished.insert(entry.key, top);
            self.lowest_assumed = frame.outer_assumed;
            return AnalysisExit::Done(top);
        }

        let entry = self.frontier.pop().unwrap();
        match assumed_further_out.filter(|_| !is_final) {
            Some(head) => {
                self.stored += 1;
                let stored = self.stored;
                let outer = &mut self.frontier[head];
                outer.provisional.extend(entry.provisional);
                outer.estimates.extend(entry.estimates);
                outer.changed |= entry.changed;
                if entry.was_assumed {
                    outer.estimates.insert(entry.key.clone(), value);
                }
                outer.provisional.insert(entry.key, value);
                outer.last_stored = stored;
                self.lowest_assumed = min_opt(Some(head), frame.outer_assumed);
            }
            None => {
                if !is_final || !estimate_missed {
                    self.finished.extend(entry.provisional);
                }
                self.finished.insert(entry.key, value);
                self.lowest_assumed = frame.outer_assumed;
            }
        }
        AnalysisExit::Done(value)
    }
}

fn min_opt<T: Ord>(x: Option<T>, y: Option<T>) -> Option<T> {
    match (x, y) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// The lengths, in bytes, that [`NextDependence::lookahead_budget`] cuts a continuation to in
/// turn, measuring what a level reads of each cut, until a cut keeps everything the level reads.
/// If none does, the continuation is cut at [`MATCH_TREE_MAX_DEPTH`] bytes, which always suffices.
const LOOKAHEAD_BUDGETS: [usize; 7] = [1, 2, 4, 8, 16, 32, 64];

impl<'a> NextDependence<'a> {
    pub(crate) fn level_depends_on_next(&mut self, module: &FormatModule, level: usize) -> bool {
        let mut frame = match self.depends.enter(level, false) {
            AnalysisEntry::Answered(known) => return known,
            AnalysisEntry::Opened(frame) => frame,
        };
        loop {
            let depends =
                self.format_depends_on_next(module, module.get_format(level), Rc::new(Next::Probe));
            let is_final = depends;
            match self.depends.exit(frame, depends, is_final, true) {
                AnalysisExit::Done(depends) => return depends,
                AnalysisExit::Again(again) => frame = again,
            }
        }
    }

    /// How many leading bytes of `next` compiling `level` against it consults, through any
    /// `MatchTree` built in the level's body or in the levels it calls; or
    /// [`MATCH_TREE_MAX_DEPTH`] if that can't be bounded more tightly.
    ///
    /// Each length in [`LOOKAHEAD_BUDGETS`] is tried in turn: `next` is cut to that length (see
    /// [`Next::truncated`]), and what `level` reads of the cut continuation is measured (see
    /// [`Self::lookahead_for_key`]). The first measurement no larger than its cut is returned. It
    /// is exact, not just a bound: the cut agrees with `next` on its first that-many bytes, and on
    /// whether it can end before them, so every `MatchTree` that reads no further than that is
    /// the same for both.
    ///
    /// The result can be smaller than the cut it was measured against, and can be 0 for a level
    /// that depends on its continuation in general (see [`Self::level_depends_on_next`]) but
    /// never reaches this one.
    pub(crate) fn lookahead_budget(
        &mut self,
        module: &'a FormatModule,
        level: usize,
        next: &Rc<Next<'a>>,
    ) -> usize {
        if matches!(**next, Next::Empty) {
            return 0;
        }
        for budget in LOOKAHEAD_BUDGETS {
            let key = Next::truncated(next, module, budget);
            let nbytes = self.lookahead_for_key(module, level, key);
            if nbytes <= budget {
                return nbytes;
            }
        }
        return MATCH_TREE_MAX_DEPTH;
    }

    /// The continuation to compile a call to `level` against, given the continuation `next` of
    /// the call: [`Next::Empty`] if `level` does not depend on its continuation, and otherwise
    /// `next` cut to the bytes of it that `level` consults (see [`Self::lookahead_budget`]).
    ///
    /// Continuations that agree on those bytes then share a `(level, next)` decoder-cache key.
    /// Within a level compiled against a cut continuation, a nested call's continuation can cut
    /// to a different key than it would have without the outer cut, since the nested call's own
    /// search may have looked past the bytes it ends up consulting. The two keys still compile to
    /// equivalent decoders, because the nested call consults only bytes on which they agree, and
    /// `merge_identical_decoders` folds the duplicates together.
    pub(crate) fn call_continuation(
        &mut self,
        module: &'a FormatModule,
        level: usize,
        next: &Rc<Next<'a>>,
    ) -> Rc<Next<'a>> {
        if !self.level_depends_on_next(module, level) {
            Rc::new(Next::Empty)
        } else if self.cuts_at_max_depth() {
            Next::truncated(next, module, MATCH_TREE_MAX_DEPTH)
        } else {
            let nbytes = self.lookahead_budget(module, level, next);
            Next::truncated(next, module, nbytes)
        }
    }

    /// A `NextDependence` whose [`Self::call_continuation`] cuts each continuation it keeps at
    /// [`MATCH_TREE_MAX_DEPTH`] bytes instead of at what the level consults.
    #[cfg(test)]
    pub(crate) fn cutting_at_max_depth() -> Self {
        Self {
            cut_at_max_depth: true,
            ..Self::default()
        }
    }

    #[cfg(test)]
    fn cuts_at_max_depth(&self) -> bool {
        self.cut_at_max_depth
    }

    #[cfg(not(test))]
    fn cuts_at_max_depth(&self) -> bool {
        false
    }

    fn lookahead_for_key(
        &mut self,
        module: &'a FormatModule,
        level: usize,
        key: Rc<Next<'a>>,
    ) -> usize {
        let mut frame = match self.lookahead.enter((level, key.clone()), 0) {
            AnalysisEntry::Answered(known) => return known,
            AnalysisEntry::Opened(frame) => frame,
        };
        loop {
            #[cfg(test)]
            lookahead_analyses::record(level, &key);
            let nbytes = self.format_lookahead(module, module.get_format(level), key.clone(), &key);
            match self
                .lookahead
                .exit(frame, nbytes, false, MATCH_TREE_MAX_DEPTH)
            {
                AnalysisExit::Done(nbytes) => return nbytes,
                AnalysisExit::Again(again) => frame = again,
            }
        }
    }

    /// Whether compiling `format` against `next` can consult a [`Next::Probe`] within `next`.
    fn format_depends_on_next<'m>(
        &mut self,
        module: &'m FormatModule,
        format: &'m Format,
        next: Rc<Next<'m>>,
    ) -> bool {
        if matches!(next.as_ref(), Next::Empty) {
            return false;
        }
        match format {
            Format::ItemVar(level, _, _) => self.level_depends_on_next(module, *level),
            Format::RecVar(_) => unreachable!(
                "Format::RecVar is rewritten to ItemVar at batch registration; never appears in a stored Format"
            ),
            // compiled without a continuation, or against `Next::Empty`
            Format::Phantom(_)
            | Format::FailWith(_)
            | Format::Pos
            | Format::EndOfInput
            | Format::Align(_)
            | Format::Byte(_)
            | Format::SkipRemainder
            | Format::Compute(_)
            | Format::Apply(_)
            | Format::WithView(..)
            | Format::DecodeBytes(..)
            | Format::ParseFromView(..)
            | Format::Peek(_)
            | Format::PeekNot(_)
            | Format::Slice(..)
            | Format::Bits(_)
            | Format::WithRelativeOffset(..)
            | Format::LiftedOption(None) => false,
            Format::Variant(_, a)
            | Format::LetView(_, a)
            | Format::Map(a, _)
            | Format::Where(a, _)
            | Format::Permit(a, _)
            | Format::Let(_, _, a)
            | Format::Dynamic(_, _, a)
            | Format::Hint(_, a)
            | Format::LiftedOption(Some(a))
            // compiled against `next`, as a `UnionNondet` branch is
            | Format::SkipTo(a)
            | Format::Maybe(_, a) => self.format_depends_on_next(module, a, next),
            #[cfg(feature = "format_enforce")]
            Format::Enforce(a) => self.format_depends_on_next(module, a, next),
            Format::Union(branches) => {
                branches
                    .iter()
                    .any(|f| self.format_depends_on_next(module, f, next.clone()))
                    || MatchTree::reaches_probe(module, branches, next)
            }
            Format::UnionNondet(branches) => branches
                .iter()
                .any(|f| self.format_depends_on_next(module, f, next.clone())),
            Format::Match(_, branches) => branches
                .iter()
                .any(|(_, f)| self.format_depends_on_next(module, f, next.clone())),
            Format::Tuple(fields) | Format::Sequence(fields) => {
                let mut rest = fields.iter();
                while let Some(f) = rest.next() {
                    let field_next =
                        Next::sequence(MaybeTyped::Untyped(rest.as_slice()), next.clone());
                    if self.format_depends_on_next(module, f, field_next) {
                        return true;
                    }
                }
                false
            }
            Format::Repeat(a) | Format::Repeat1(a) => {
                if a.is_nullable(module) {
                    // fails to compile whatever the continuation
                    return true;
                }
                let inner_next = Rc::new(Next::Repeat(MaybeTyped::Untyped(a), next.clone()));
                let fa = Format::Tuple(vec![(**a).clone(), Format::Repeat(a.clone())]);
                self.format_depends_on_next(module, a, inner_next)
                    || MatchTree::reaches_probe(module, &[fa, Format::EMPTY], next)
            }
            Format::RepeatCount(_, a)
            | Format::RepeatUntilLast(_, a)
            | Format::RepeatUntilSeq(_, a)
            | Format::ForEach(_, _, a)
            | Format::AccumUntil(_, _, _, _, a) => {
                let inner_next = Rc::new(Next::Repeat(MaybeTyped::Untyped(a), next));
                self.format_depends_on_next(module, a, inner_next)
            }
            Format::RepeatBetween(range, a) => {
                let (min, max) = (range.min(), range.max());
                let inner_next = Rc::new(Next::RepeatBetween(
                    min.saturating_sub(1),
                    max.saturating_sub(1),
                    MaybeTyped::Untyped(a),
                    next.clone(),
                ));
                let branches: Vec<Format> = (0..=max)
                    .map(|count| Format::RepeatCount(Box::new(Expr::U32(count as u32)), a.clone()))
                    .collect();
                self.format_depends_on_next(module, a, inner_next)
                    || MatchTree::reaches_probe(module, &branches, next)
            }
            Format::LetFormat(first, _, second) | Format::MonadSeq(first, second) => {
                let first_next = Next::cat(MaybeTyped::Untyped(second), next.clone());
                self.format_depends_on_next(module, first, first_next)
                    || self.format_depends_on_next(module, second, next)
            }
        }
    }

    pub(crate) fn format_lookahead(
        &mut self,
        module: &'a FormatModule,
        format: &'a Format,
        next: Rc<Next<'a>>,
        trailer: &Rc<Next<'a>>,
    ) -> usize {
        if matches!(next.as_ref(), Next::Empty) {
            return 0;
        }
        match format {
            // A call counts what the callee consults of its own continuation, which ends in
            // `trailer`, as consulted from `trailer` itself. That over-approximates whenever
            // anything precedes `trailer` in the callee's continuation.
            Format::ItemVar(level, _, _) => {
                if self.level_depends_on_next(module, *level) {
                    self.lookahead_budget(module, *level, &next)
                } else {
                    0
                }
            }
            Format::RecVar(_) => unreachable!(
                "Format::RecVar is rewritten to ItemVar at batch registration; never appears in a stored Format"
            ),
            // compiled without a continuation, or against `Next::Empty`
            Format::Phantom(_)
            | Format::FailWith(_)
            | Format::Pos
            | Format::EndOfInput
            | Format::Align(_)
            | Format::Byte(_)
            | Format::SkipRemainder
            | Format::Compute(_)
            | Format::Apply(_)
            | Format::WithView(..)
            | Format::DecodeBytes(..)
            | Format::ParseFromView(..)
            | Format::Peek(_)
            | Format::PeekNot(_)
            | Format::Slice(..)
            | Format::Bits(_)
            | Format::WithRelativeOffset(..)
            | Format::LiftedOption(None) => 0,
            Format::Variant(_, a)
            | Format::LetView(_, a)
            | Format::Map(a, _)
            | Format::Where(a, _)
            | Format::Permit(a, _)
            | Format::Let(_, _, a)
            | Format::Dynamic(_, _, a)
            | Format::Hint(_, a)
            | Format::LiftedOption(Some(a))
            // compiled against `next`, as a `UnionNondet` branch is
            | Format::SkipTo(a)
            | Format::Maybe(_, a) => self.format_lookahead(module, a, next, trailer),
            #[cfg(feature = "format_enforce")]
            Format::Enforce(a) => self.format_lookahead(module, a, next, trailer),
            Format::Union(branches) => Ord::max(
                branches
                    .iter()
                    .map(|f| self.format_lookahead(module, f, next.clone(), trailer))
                    .max()
                    .unwrap_or(0),
                MatchTree::lookahead_into(module, branches, next, trailer),
            ),
            Format::UnionNondet(branches) => branches
                .iter()
                .map(|f| self.format_lookahead(module, f, next.clone(), trailer))
                .max()
                .unwrap_or(0),
            Format::Match(_, branches) => branches
                .iter()
                .map(|(_, f)| self.format_lookahead(module, f, next.clone(), trailer))
                .max()
                .unwrap_or(0),
            Format::Tuple(fields) | Format::Sequence(fields) => {
                let mut res = 0;
                let mut rest = fields.iter();
                while let Some(f) = rest.next() {
                    let field_next =
                        Next::sequence(MaybeTyped::Untyped(rest.as_slice()), next.clone());
                    res = Ord::max(res, self.format_lookahead(module, f, field_next, trailer))
                }
                res
            }
            Format::Repeat(a) | Format::Repeat1(a) => {
                if a.is_nullable(module) {
                    // fails to compile whatever the continuation
                    return MATCH_TREE_MAX_DEPTH;
                }
                let inner_next = Rc::new(Next::Repeat(MaybeTyped::Untyped(a), next.clone()));
                let fa = Format::Tuple(vec![(**a).clone(), Format::Repeat(a.clone())]);
                Ord::max(
                    self.format_lookahead(module, a, inner_next, trailer),
                    MatchTree::lookahead_into(module, &[fa, Format::EMPTY], next, trailer),
                )
            }
            Format::RepeatCount(_, a)
            | Format::RepeatUntilLast(_, a)
            | Format::RepeatUntilSeq(_, a)
            | Format::ForEach(_, _, a)
            | Format::AccumUntil(_, _, _, _, a) => {
                let inner_next = Rc::new(Next::Repeat(MaybeTyped::Untyped(a), next));
                self.format_lookahead(module, a, inner_next, trailer)
            }
            Format::RepeatBetween(range, a) => {
                let (min, max) = (range.min(), range.max());
                let inner_next = Rc::new(Next::RepeatBetween(
                    min.saturating_sub(1),
                    max.saturating_sub(1),
                    MaybeTyped::Untyped(a),
                    next.clone(),
                ));
                let branches: Vec<Format> = (0..=max)
                    .map(|count| Format::RepeatCount(Box::new(Expr::U32(count as u32)), a.clone()))
                    .collect();
                Ord::max(
                    self.format_lookahead(module, a, inner_next, trailer),
                    MatchTree::lookahead_into(module, &branches, next, trailer),
                )
            }
            Format::LetFormat(first, _, second) | Format::MonadSeq(first, second) => {
                let first_next = Next::cat(MaybeTyped::Untyped(second), next.clone());
                Ord::max(
                    self.format_lookahead(module, first, first_next, trailer),
                    self.format_lookahead(module, second, next, trailer),
                )
            }
        }
    }
}

/// A per-thread log of the lookahead analyses [`NextDependence::lookahead_for_key`] runs, for
/// tests that bound how often an analysis is repeated.
#[cfg(test)]
pub(crate) mod lookahead_analyses {
    use super::Next;
    use std::cell::RefCell;
    use std::hash::{Hash, Hasher};

    thread_local! {
        static LOG: RefCell<Vec<(usize, u64)>> = const { RefCell::new(Vec::new()) };
    }

    /// Notes that the analysis of `level` against `key` has begun.
    pub(super) fn record(level: usize, key: &Next<'_>) {
        let mut hasher = std::hash::DefaultHasher::new();
        key.hash(&mut hasher);
        LOG.with(|log| log.borrow_mut().push((level, hasher.finish())));
    }

    /// Clears the log, runs `f`, and returns `f`'s result with the number of analyses run and
    /// the number of distinct `(level, key)` pairs among them.
    pub(crate) fn count<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
        LOG.with(|log| log.borrow_mut().clear());
        let ret = f();
        LOG.with(|log| {
            let log = log.borrow();
            let distinct = log.iter().collect::<std::collections::HashSet<_>>().len();
            (ret, log.len(), distinct)
        })
    }
}
