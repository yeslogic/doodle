use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::iter::repeat_n;
use std::rc::Rc;

use anyhow::{Result as AResult, anyhow};
use serde::Serialize;

use crate::valuetype::BaseNumType;
use crate::*;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct FormatRef(pub(crate) usize);

impl FormatRef {
    pub fn get_level(&self) -> usize {
        self.0
    }

    pub fn call(&self) -> Format {
        Format::ItemVar(self.0, Vec::new(), Vec::new())
    }

    // REVIEW - do we need it to be `Vec` or is `impl IntoIterator<Item = Expr>` better?
    pub fn call_args(&self, args: Vec<Expr>) -> Format {
        Format::ItemVar(self.0, args, Vec::new())
    }

    pub fn call_views(&self, views: Vec<ViewExpr>) -> Format {
        Format::ItemVar(self.0, Vec::new(), views)
    }

    pub fn call_args_views(&self, args: Vec<Expr>, views: Vec<ViewExpr>) -> Format {
        Format::ItemVar(self.0, args, views)
    }

    pub fn call_view(&self, view: ViewExpr) -> Format {
        Format::ItemVar(self.0, vec![], vec![view])
    }
}

#[derive(Debug, Serialize)]
pub struct FormatModule {
    pub(crate) names: Vec<Label>,
    pub(crate) args: Vec<Vec<(Label, ValueType)>>,
    pub(crate) views: IxHeap<Vec<Label>>,
    pub(crate) formats: Vec<Format>,
    pub(crate) format_types: Vec<ValueType>,
    /// Levels registered as members of a recursive batch (see [`Self::define_batch_recvar`]),
    /// the only levels that can take part in a cycle of references.
    #[serde(skip)]
    pub(crate) recursive_levels: BTreeSet<usize>,
}

impl FormatModule {
    pub fn new() -> FormatModule {
        FormatModule {
            names: Vec::new(),
            args: Vec::new(),
            views: IxHeap::new(),
            formats: Vec::new(),
            format_types: Vec::new(),
            recursive_levels: BTreeSet::new(),
        }
    }

    /// Whether `level` was registered as a member of a recursive batch, by
    /// [`Self::define_batch_recvar`] or [`Self::define_batch_with`].
    ///
    /// Only such levels can be referenced before their definition, so every cycle of references
    /// between levels passes through them; the interpreter bounds how deeply calls to them may
    /// nest (see [`Program::set_recursion_limit`](crate::decoder::Program::set_recursion_limit)).
    pub fn is_recursive_level(&self, level: usize) -> bool {
        self.recursive_levels.contains(&level)
    }

    pub fn define_format(&mut self, name: impl IntoLabel, format: Format) -> FormatRef {
        self.define_format_args(name, vec![], format)
    }

    pub fn define_format_args(
        &mut self,
        name: impl IntoLabel,
        args: Vec<(Label, ValueType)>,
        format: Format,
    ) -> FormatRef {
        self.define_format_args_views(name, args, vec![], format)
    }

    pub fn define_format_views(
        &mut self,
        name: impl IntoLabel,
        views: Vec<Label>,
        format: Format,
    ) -> FormatRef {
        self.define_format_args_views(name, vec![], views, format)
    }

    pub fn define_format_args_views(
        &mut self,
        name: impl IntoLabel,
        args: Vec<(Label, ValueType)>,
        views: Vec<Label>,
        format: Format,
    ) -> FormatRef {
        let mut scope = TypeScope::with_rec_types(&self.format_types);
        for (arg_name, arg_type) in &args {
            scope.push(arg_name.clone(), arg_type.clone());
        }
        for view_name in &views {
            scope.push_view(view_name.clone());
        }
        let format_type = match self.infer_format_type(&scope, &format) {
            Ok(t) => t,
            Err(msg) => panic!("{msg}"),
        };
        let level = self.names.len();
        self.names.push(name.into());
        self.args.push(args);
        self.views.push(views);
        self.formats.push(format);
        self.format_types.push(format_type);
        FormatRef(level)
    }

    /// Registers a self-referential ("phantom-recursive") format under `name`.
    ///
    /// This is the no-args, no-views convenience form of [`Self::define_format_phantom_rec_args_views`].
    pub fn define_format_phantom_rec(
        &mut self,
        name: impl IntoLabel,
        outer: impl FnOnce(Format) -> Format,
        inner: impl FnOnce(FormatRef) -> Format,
    ) -> FormatRef {
        self.define_format_phantom_rec_args(name, vec![], outer, inner)
    }

    /// Registers a self-referential ("phantom-recursive") format under `name`, with arguments but no views.
    ///
    /// See [`Self::define_format_phantom_rec_args_views`] for the full behavior.
    pub fn define_format_phantom_rec_args(
        &mut self,
        name: impl IntoLabel,
        args: Vec<(Label, ValueType)>,
        outer: impl FnOnce(Format) -> Format,
        inner: impl FnOnce(FormatRef) -> Format,
    ) -> FormatRef {
        self.define_format_phantom_rec_args_views(name, args, vec![], outer, inner)
    }

    /// Registers a self-referential ("phantom-recursive") format under `name`, with views but no arguments.
    ///
    /// See [`Self::define_format_phantom_rec_args_views`] for the full behavior.
    pub fn define_format_phantom_rec_views(
        &mut self,
        name: impl IntoLabel,
        views: Vec<Label>,
        outer: impl FnOnce(Format) -> Format,
        inner: impl FnOnce(FormatRef) -> Format,
    ) -> FormatRef {
        self.define_format_phantom_rec_args_views(name, vec![], views, outer, inner)
    }

    /// Registers a self-referential ("phantom-recursive") format under `name`.
    ///
    /// Ordinary [`Self::define_format_args_views`] cannot define a format that refers to its own
    /// [`FormatRef`], because the level a format will occupy is only known (and only valid to look
    /// up) once registration has completed, whereas type-checking the format happens beforehand.
    /// This method allows exactly one, deliberately constrained form of self-reference: a reference
    /// to the format's own (about-to-be-assigned) level that occurs *only* underneath a
    /// [`Format::Phantom`] wrapper.
    ///
    /// `inner` is given a [`FormatRef`] for the level this call will register, and must produce the
    /// `Format` that ends up wrapped in `Format::Phantom`; it may invoke that `FormatRef` (via
    /// [`FormatRef::call`] or its sibling methods) any number of times. `outer` then receives the
    /// resulting `Format::Phantom(..)` node and weaves it into the format to be registered, e.g. by
    /// embedding (and, since `Format` is `Clone`, possibly duplicating) it into one or more
    /// branches of a record or alternation.
    ///
    /// The recursion is safe to register because every processing pathway that descends into a
    /// `Format` for purposes other than naming/typing treats `Format::Phantom`'s contents as opaque
    /// (no bytes are read on its account), so confining the self-reference there guarantees it can
    /// never be the cause of unbounded data-driven recursion. It does *not*, on its own, guarantee
    /// that every later stage that walks into `Phantom` for type- or name-resolution purposes
    /// already tolerates a self-reference found there; some such stages may need adjustment of
    /// their own before a format defined this way can be successfully elaborated/compiled/generated.
    ///
    /// # Panics
    ///
    /// Panics if the constructed format fails to type-check.
    pub fn define_format_phantom_rec_args_views(
        &mut self,
        name: impl IntoLabel,
        args: Vec<(Label, ValueType)>,
        views: Vec<Label>,
        outer: impl FnOnce(Format) -> Format,
        inner: impl FnOnce(FormatRef) -> Format,
    ) -> FormatRef {
        let level = self.names.len();
        let self_ref = FormatRef(level);

        // Reserve the slot before `inner`/`outer` run, so that the self-reference they embed
        // (which can only ever be reached through the `Phantom` wrapper applied below) resolves
        // to a real registration rather than indexing past the end of the module's tables.
        //
        // `args`/`views` are real and final already (the caller supplies them up front), but the
        // format and its inferred type are necessarily provisional at this point - the placeholder
        // type `ValueType::Any` is never actually inspected: the only thing that consults
        // `format_types[level]` before it is overwritten below is the `ItemVar` case of
        // `infer_format_type`, when it reaches the self-reference, and the enclosing
        // `Format::Phantom` arm only wraps that result in `ValueType::PhantomData` without
        // examining its shape.
        self.names.push(name.into());
        self.args.push(args.clone());
        self.views.push(views.clone());
        self.formats.push(Format::EMPTY);
        self.format_types.push(ValueType::Any);

        let phantom_param = inner(self_ref);
        let format = outer(Format::Phantom(Box::new(phantom_param)));

        let mut scope = TypeScope::with_rec_types(&self.format_types);
        for (arg_name, arg_type) in &args {
            scope.push(arg_name.clone(), arg_type.clone());
        }
        for view_name in &views {
            scope.push_view(view_name.clone());
        }
        let format_type = match self.infer_format_type(&scope, &format) {
            Ok(t) => t,
            Err(msg) => panic!("{msg}"),
        };

        self.formats[level] = format;
        self.format_types[level] = format_type;

        self_ref
    }

    /// Registers a batch of mutually-referencing formats under the given names.
    ///
    /// Here, as in the method name, "batch" means "batch of recursive formats".
    ///
    /// Unlike [`Self::define_format_phantom_rec_args_views`] (which permits exactly one format to
    /// reference only its own, [`Format::Phantom`]-confined level), this reserves
    /// `formats.len()` levels up front, then rewrites every [`Format::RecVar`] in each supplied
    /// body to the real, absolute [`Format::ItemVar`] for its batch position (`RecVar(0)` is the
    /// first name in `formats`, `RecVar(1)` the second, and so on; "self" for a singly-recursive
    /// member is just `RecVar` of its own batch position). Every occurrence is rewritten before
    /// the format is ever installed into the module, so no other pass over `Format` ever
    /// encounters a `RecVar` - see that variant's own doc comment.
    ///
    /// No `args`/`views` support (matching the shape of a plain [`Self::define_format`] call per
    /// batch member); add a `_views`/`_args`-suffixed sibling if a real recursive format ever
    /// needs them.
    ///
    /// # Panics
    ///
    /// Panics if any constructed format fails to type-check, or if any batch member has no
    /// reachable, non-recursive base case (see `check_batch_has_base_case`) - e.g. `F := 'a' F`,
    /// unconditionally self-referential with no non-recursive alternative anywhere on its cycle,
    /// which can never complete on finite input.
    pub fn define_batch_recvar<L: IntoLabel>(
        &mut self,
        formats: Vec<(L, Format)>,
    ) -> Vec<FormatRef> {
        let n = formats.len();
        let mut names = Vec::with_capacity(n);
        let mut bodies = Vec::with_capacity(n);
        for (name, format) in formats {
            names.push(name.into());
            bodies.push(format);
        }

        let start = self.reserve_batch_levels(names.into_iter().map(|name| (name, Vec::new())));
        for (ix, format) in bodies.into_iter().enumerate() {
            self.formats[start + ix] = format.substitute_rec_var(start, n);
        }
        self.check_batch_has_base_case(start, n);
        self.infer_batch_types(start, n);

        (start..start + n).map(FormatRef).collect()
    }

    /// Registers a batch of `N` co-referential formats specified via delayed-construction closures.
    ///
    /// Here, as in the method name, "batch" means "batch of recursive formats".
    ///
    /// Reserves all `N` levels up front, exactly like [`Self::define_batch_recvar`], but hands
    /// each member-builder (a reference to) the resulting `[FormatRef; N]`, rather than requiring the
    /// caller to pre-build a whole `Format` tree using raw `RecVar` indices. Since [`FormatRef`] is
    /// `Copy` (unlike [`Format`]), a builder can call `.call()`/`.call_args()`/etc. on any of `refs`
    /// as many times as it needs. This avoids cluttering the signature of a standalone factory-function
    /// with additional slots holding `Format`/`usize` arguments to avoid hard-coding fragile `RecVar`
    /// indices into the structure of the ensuing `Format`.
    ///
    /// This is presently a thin, additive convenience layer over the same underlying level/`ItemVar`
    /// machinery `define_batch_recvar` uses (a format-builder's returned `Format` should never contain a
    /// `RecVar`, so no substitution pass is needed) - it does not remove or replace
    /// `Format::RecVar`/`define_batch_recvar`, which remain the lower-level, `Vec`-based entry
    /// point.
    ///
    /// # Usage Notes
    ///
    /// Each batch-member (`Box<dyn FnOnce`) is only provided the array of `FormatRef`
    /// and must one-shot a Format definition without the ability to register sub-formats
    /// along the way. As a workaround, the nature of the boxed-closure still allows
    /// for auxiliary registrations scoped to a batch-member, to be registered in the preamble of
    /// a factory-function taking `&mut FormatModule`; the lcocally-bound `FormatRef`s defined in
    /// this way can then be `move`d into the body of the (boxed) closure that said factory function returns.
    ///
    /// ```ignore
    /// fn batch_member_0(module: &mut FormatModule) -> Box<dyn FnOnce(&[FormatRef; <N>]) -> Format> {
    ///     let subformat = module.define_format(..);
    ///     Box::new(move |batch_array| { ... subformat.call() })
    /// }
    ///
    /// fn my_batch(module: &mut FormatModule) -> [FormatRef; <N>] {
    ///     let member0 = batch_member_0(module);
    ///     module.define_batch_with([(<name>, member0)])
    /// }
    /// ```
    ///
    /// This also ensures that non-recursive sub-formats of each batch-member end up
    /// occupying earlier levels than the entire batch, preserving the logical invariant
    /// that an `ItemVar` level can only exceed the level of the format it is installed in
    /// if it is part of a recursive batch-definition.
    ///
    /// # Notes
    ///
    /// The level that will be occupied by the batch member at index `i` is `start + i`, where `start` is
    /// the number of formats already registered in `module` at the time when this method was called.
    /// After reserving levels for the entire batch, each member is invoked, processed, and installed in order;
    /// in particular, the same order-dependent type-inference behavior documented on [`Self::define_batch_recvar`]
    /// applies here for this method as well: a member referencing an *earlier* sibling sees that sibling's real,
    /// already-solved type, while one referencing itself or a *later* sibling sees the still-provisional placeholder.
    ///
    /// Builders are boxed (`Box<dyn FnOnce(..) -> Format>`) rather than a single generic `F`,
    /// because distinct batch members typically close over distinct free variables (e.g. one member
    /// needing a couple of sibling `FormatRef`s a neighboring member doesn't) - which makes them
    /// distinct concrete closure types that a single monomorphic `[F; N]` could not hold together.
    ///
    /// # Panics
    ///
    /// Panics if any constructed format fails to type-check, or if any batch member has no
    /// reachable, non-recursive base case - see [`Self::define_batch_recvar`]'s own `# Panics`
    /// section.
    ///
    /// Additionally, this method will panic if any builder that produces `Format::RecVar`. This method
    /// is specifically designed as an alternate path to avoid reliance on `RecVar`, so there is no legitimate
    /// reason why `Format::RecVar` would ever appear in the output of an invoked builder.
    pub fn define_batch_with<L: IntoLabel, const N: usize>(
        &mut self,
        names: [L; N],
        formats: [Box<dyn FnOnce(&[FormatRef; N]) -> Format>; N],
    ) -> [FormatRef; N] {
        self.define_batch_with_args(names.map(|name| (name, Vec::new())), formats)
    }

    /// Registers a batch of `N` co-referential formats, any of which may take arguments.
    ///
    /// Behaves exactly like [`Self::define_batch_with`], except that each member is given a
    /// parameter list alongside its name, in the same form [`Self::define_format_args`] takes. A
    /// member with no parameters passes an empty `Vec`. Every member's parameters are recorded
    /// when its level is reserved, before any builder runs, so a builder can already call itself
    /// or any sibling with `.call_args(..)`, and the arguments of each such call are checked
    /// against the callee's declared parameter types at registration.
    ///
    /// Arguments do not affect [`Self::check_batch_has_base_case`], which only looks at the
    /// structure of each body: recursion that ends because of an argument value must still have a
    /// non-recursive alternative on its cycle (e.g. a `Match` arm on that argument), and recursion
    /// whose only exit is a `Where` on an argument is rejected.
    ///
    /// # Panics
    ///
    /// As [`Self::define_batch_with`].
    pub fn define_batch_with_args<L: IntoLabel, const N: usize>(
        &mut self,
        signatures: [(L, Vec<(Label, ValueType)>); N],
        formats: [Box<dyn FnOnce(&[FormatRef; N]) -> Format>; N],
    ) -> [FormatRef; N] {
        let start = self.reserve_batch_levels(
            signatures
                .into_iter()
                .map(|(name, args)| (name.into(), args)),
        );
        let refs: [FormatRef; N] = std::array::from_fn(|ix| FormatRef(start + ix));

        for (ix, build) in formats.into_iter().enumerate() {
            // NOTE - we run a vacuous substitution pass with a batch length of 0, which will reject (via panic) any `RecVar` a builder returns
            let body = build(&refs).substitute_rec_var(start, 0);
            self.formats[start + ix] = body;
        }
        // NOTE - even without the vacuous substitution-pass above, this will still panic on RecVar, but the error will be less diagnostically useful
        self.check_batch_has_base_case(start, N);
        self.infer_batch_types(start, N);

        refs
    }

    /// Reserves one level per `(name, args)` signature, contiguously from the module's current
    /// length, each with its real parameter list but a placeholder (`Format::EMPTY`/`ValueType::Any`)
    /// body - so that a self- or forward-reference to any reserved level (including one still
    /// awaiting its real body) resolves to a real, if still type-provisional, slot rather than
    /// indexing out of bounds, and is checked against the right number and types of arguments.
    /// Shared by [`Self::define_batch_recvar`] and [`Self::define_batch_with_args`]; returns the
    /// starting level.
    fn reserve_batch_levels(
        &mut self,
        signatures: impl IntoIterator<Item = (Label, Vec<(Label, ValueType)>)>,
    ) -> usize {
        let start = self.names.len();
        for (name, args) in signatures {
            self.recursive_levels.insert(self.names.len());
            self.names.push(name);
            self.args.push(args);
            self.views.push(Vec::new());
            self.formats.push(Format::EMPTY);
            self.format_types.push(ValueType::Any);
        }
        start
    }

    /// Rejects a just-installed recursive batch if any of its `n` members (starting at `start`) has
    /// no reachable, non-recursive base case - i.e. every derivation through its body eventually
    /// depends on re-entering a level that's still open (see [`Format::has_reachable_base_case`]).
    /// `F := 'a' F`, with no non-recursive alternative anywhere on its cycle, is the canonical
    /// example: it makes byte progress on every step (so the [`MatchTree`] cycle guard treats it as
    /// fine, and it isn't left-recursive), yet can never actually complete on any finite input - a
    /// decoder for it would only ever stop because the input ran out, after recursing once per
    /// remaining byte.
    ///
    /// This check does not bound recursion depth: a format with a reachable base case still
    /// recurses as deeply as its input nests (e.g. BSON documents within documents). The
    /// interpreter bounds that depth at decode time (see
    /// [`Program::set_recursion_limit`](crate::decoder::Program::set_recursion_limit)); generated
    /// code does not. The check is also syntactic: a `Fail` alternative counts as a base case.
    ///
    /// This is a distinct, narrower check than genuine left recursion (`bad := bad | 'Z'`, still
    /// only caught later, at `MatchTree`-build time - see [`Self::define_batch_recvar`]'s own
    /// doc comment): a format can have a perfectly reachable base case and still be left-recursive
    /// (progress is not reachability), and a format can make byte progress on every single step and
    /// still have no base case at all (reachability is not progress). Neither check subsumes the
    /// other, so both remain necessary.
    ///
    /// Panics naming every offending member, mirroring the type-check panic just below it - a
    /// malformed recursive batch is a genuine grammar defect, not a recoverable `Result`, exactly
    /// like an ill-typed one.
    fn check_batch_has_base_case(&self, start: usize, n: usize) {
        let bad_names: Vec<&str> = (start..start + n)
            .filter(|&ix| !self.formats[ix].has_reachable_base_case(self))
            .map(|ix| self.names[ix].as_ref())
            .collect();
        if !bad_names.is_empty() {
            panic!(
                "recursive format batch has no reachable base case for: {} - every derivation \
                 requires revisiting a still-open recursive reference; add a non-recursive \
                 alternative (e.g. a `Union` branch, or `Repeat`'s implicit zero-length case) \
                 somewhere on the cycle",
                bad_names.join(", ")
            );
        }
    }

    /// Solves and installs the real type for each of `n` levels starting at `start`.
    ///
    /// Each member is first inferred in ascending order by registration's own inference, with
    /// the same checks as any other registration. `infer_format_type`'s `Format::ItemVar` arm
    /// reads `format_types[level]` directly rather than recursing into the level's body, so a
    /// member referencing an *earlier* sibling sees that sibling's type from this pass, while one
    /// referencing a *later* sibling (or itself) sees the `ValueType::Any` placeholder, which
    /// `ValueType::unify` accepts unconditionally. An ill-typed use of such a reference (e.g.
    /// comparing a recursive field against a `u8`) therefore passes this pass.
    ///
    /// The batch is then solved by [`TypeChecker::solve_batch_types`](typecheck::TypeChecker::solve_batch_types), whose equirecursive
    /// inference sees through the cycle and rejects such a use. Its solution, in which a reference
    /// back to a batch level is [`ValueType::Rec`] instead of a placeholder, is what gets installed,
    /// so a later registration that reaches into a member's recursive field sees its real type.
    /// Shared by [`Self::define_batch_recvar`] and [`Self::define_batch_with`].
    fn infer_batch_types(&mut self, start: usize, n: usize) {
        for ix in start..start + n {
            let mut scope = TypeScope::with_rec_types(&self.format_types);
            for (arg_name, arg_type) in &self.args[ix] {
                scope.push(arg_name.clone(), arg_type.clone());
            }
            let format_type = match self.infer_format_type(&scope, &self.formats[ix]) {
                Ok(t) => t,
                Err(msg) => panic!("Failed to solve type for {}: {msg}", self.names[ix]),
            };
            self.format_types[ix] = format_type;
        }
        match typecheck::TypeChecker::solve_batch_types(self, start..start + n) {
            Ok(types) => {
                for (ix, format_type) in (start..start + n).zip(types) {
                    self.format_types[ix] = format_type;
                }
            }
            Err(err) => panic!(
                "recursive format batch failed to type-check ({}): {err}",
                self.names[start..start + n].join(", ")
            ),
        }
        // The first pass above passes every check on a call to a member it had not reached yet
        // (typed `Any`; see "`Any` in registration"). `solve_batch_types` covers the type checks
        // among those, but not a `Destructure`'s irrefutability, so the first pass is repeated
        // now that every member's type is known.
        for ix in start..start + n {
            let mut scope = TypeScope::with_rec_types(&self.format_types);
            for (arg_name, arg_type) in &self.args[ix] {
                scope.push(arg_name.clone(), arg_type.clone());
            }
            if let Err(msg) = self.infer_format_type(&scope, &self.formats[ix]) {
                panic!("Failed to solve type for {}: {msg}", self.names[ix]);
            }
        }
    }

    pub fn get_name(&self, level: usize) -> &str {
        &self.names[level]
    }

    /// Iterates through every format defined in this module, constructing an invocation for each
    /// with an appropriate array of arguments with the expected `ValueType`s.
    pub fn iter_formats(&self) -> impl Iterator<Item = (usize, Format)> + '_ {
        (0..self.formats.len()).filter_map(|ix| {
            let mut x_args = Vec::with_capacity(self.args[ix].len());
            for (_, vt) in self.args[ix].iter() {
                x_args.push(mk_value_expr(vt)?);
            }
            match self.views[ix].len() {
                0 => Some((ix, Format::ItemVar(ix, x_args, Vec::new()))),
                n => {
                    let x_views = repeat_n(ViewExpr::var("dummy"), n).collect();
                    Some((
                        ix,
                        Format::LetView(
                            Label::Borrowed("dummy"),
                            Box::new(Format::ItemVar(ix, x_args, x_views)),
                        ),
                    ))
                }
            }
        })
    }

    pub(crate) fn get_args(&self, level: usize) -> &[(Label, ValueType)] {
        &self.args[level]
    }

    pub(crate) fn get_view_args(&self, level: usize) -> &[Label] {
        &self.views[level]
    }

    pub fn get_format(&self, level: usize) -> &Format {
        &self.formats[level]
    }

    pub fn get_format_type(&self, level: usize) -> &ValueType {
        &self.format_types[level]
    }

    pub(crate) fn infer_format_type(
        &self,
        scope: &TypeScope<'_>,
        f: &Format,
    ) -> AResult<ValueType> {
        match f {
            Format::ItemVar(level, arg_exprs, arg_views) => {
                let arg_names = self.get_args(*level);
                if arg_names.len() != arg_exprs.len() {
                    return Err(anyhow!(
                        "Expected {} arguments, found {}",
                        arg_names.len(),
                        arg_exprs.len()
                    ));
                }
                let view_names = self.get_view_args(*level);
                if view_names.len() != arg_views.len() {
                    return Err(anyhow!(
                        "Expected {} views, found {}",
                        view_names.len(),
                        arg_views.len(),
                    ));
                }
                for ((_name, arg_type), expr) in Iterator::zip(arg_names.iter(), arg_exprs.iter()) {
                    let t = expr.infer_type(scope)?;
                    let _t = scope.unify(arg_type, &t)?;
                }
                Ok(self.get_format_type(*level).clone())
            }
            // `define_batch_recvar` rewrites every `RecVar` before inferring types, so one
            // reaching here was passed to some other registration path (e.g. `define_format`, or
            // returned from a `define_batch_with` builder).
            Format::RecVar(ix) => Err(anyhow!(
                "Format::RecVar({ix}) is only valid in the body of a `define_batch_recvar` member \
                 (in a `define_batch_with` builder, use the provided `FormatRef`s instead)"
            )),
            Format::DecodeBytes(bytes, f) => {
                let bytes_type = bytes.infer_type(scope)?;
                match bytes_type {
                    ValueType::Seq(bt)
                        if matches!(*bt, ValueType::U8 | ValueType::Any | ValueType::Empty) =>
                    {
                        self.infer_format_type(scope, f)
                    }
                    ValueType::Any | ValueType::Empty => self.infer_format_type(scope, f),
                    other => Err(anyhow!(
                        "DecodeBytes first argument type should be Seq(U8), found {other:?} instead"
                    )),
                }
            }
            Format::ParseFromView(view, f) => {
                view.check_type(scope)?;
                self.infer_format_type(scope, f)
            }
            Format::FailWith(_) => Ok(ValueType::Empty),
            Format::SkipRemainder | Format::EndOfInput => Ok(ValueType::Tuple(vec![])),
            Format::Align(_n) => Ok(ValueType::Tuple(vec![])),
            Format::Byte(_bs) => Ok(ValueType::U8),
            Format::Variant(label, f) => Ok(ValueType::Union(BTreeMap::from([(
                label.clone(),
                self.infer_format_type(scope, f)?,
            )]))),
            Format::Union(branches) | Format::UnionNondet(branches) => {
                let mut t = ValueType::Any;
                for f in branches {
                    t = scope.unify(&t, &self.infer_format_type(scope, f)?)?;
                }
                Ok(t)
            }
            Format::Tuple(fields) => {
                let mut ts = Vec::with_capacity(fields.len());
                for f in fields {
                    ts.push(self.infer_format_type(scope, f)?);
                }
                Ok(ValueType::Tuple(ts))
            }
            Format::Repeat(a) | Format::Repeat1(a) => {
                let t = self.infer_format_type(scope, a)?;
                Ok(ValueType::Seq(Box::new(t)))
            }
            Format::RepeatCount(count, a) => match count.infer_type(scope)? {
                t if unsigned_or_any(&t) => {
                    let t = self.infer_format_type(scope, a)?;
                    Ok(ValueType::Seq(Box::new(t)))
                }
                other => Err(anyhow!(
                    "RepeatCount first argument type should be unsigned or auto, found {other:?} instead"
                )),
            },
            Format::Sequence(formats) => {
                let mut elem_t = ValueType::Any;
                for f in formats {
                    elem_t = scope.unify(&elem_t, &self.infer_format_type(scope, f)?)?;
                }
                Ok(ValueType::Seq(Box::new(elem_t)))
            }
            Format::RepeatBetween(_range, a) => {
                let t = self.infer_format_type(scope, a)?;
                Ok(ValueType::Seq(Box::new(t)))
            }
            Format::RepeatUntilLast(lambda_elem, a) => match lambda_elem.as_ref() {
                Expr::Lambda(head, expr) => {
                    let t = self.infer_format_type(scope, a)?;
                    let mut child_scope = TypeScope::child(scope);
                    child_scope.push(head.clone(), t.clone());
                    let ret_type = expr.infer_type(&child_scope)?;
                    match ret_type {
                        ret if bool_or_any(&ret) => Ok(ValueType::Seq(Box::new(t))),
                        other => Err(anyhow!(
                            "RepeatUntilLast first argument (lambda) return type should be Bool, found {other:?} instead"
                        )),
                    }
                }
                other => Err(anyhow!(
                    "RepeatUntilLast first argument type should be lambda, found {other:?} instead"
                )),
            },
            Format::RepeatUntilSeq(lambda_seq, a) => match lambda_seq.as_ref() {
                Expr::Lambda(head, expr) => {
                    let t = self.infer_format_type(scope, a)?;
                    let mut child_scope = TypeScope::child(scope);
                    child_scope.push(head.clone(), ValueType::Seq(Box::new(t.clone())));
                    let ret_type = expr.infer_type(&child_scope)?;
                    match ret_type {
                        ret if bool_or_any(&ret) => Ok(ValueType::Seq(Box::new(t))),
                        other => Err(anyhow!(
                            "RepeatUntilSeq first argument (lambda) return type should be Bool, found {other:?} instead"
                        )),
                    }
                }
                other => Err(anyhow!(
                    "RepeatUntilSeq first argument type should be lambda, found {other:?} instead"
                )),
            },
            Format::AccumUntil(lambda_acc_seq, lambda_acc_val, init, vt, a) => {
                match lambda_acc_seq.as_ref() {
                    Expr::Lambda(head, expr) => {
                        let t = self.infer_format_type(scope, a)?;
                        // Check that the initial accumulator value's type unifies with the type-claim
                        let _acc_type = scope.unify(&init.infer_type(scope)?, vt.as_ref())?;
                        let mut child_scope = TypeScope::child(scope);
                        let t_seq = ValueType::Seq(Box::new(t.clone()));
                        let vt_acc_seq = ValueType::Tuple(vec![vt.as_ref().clone(), t_seq.clone()]);
                        child_scope.push(head.clone(), vt_acc_seq.clone());
                        let ret_type = expr.infer_type(&child_scope)?;
                        match ret_type {
                            ret if bool_or_any(&ret) => {
                                match lambda_acc_val.as_ref() {
                                    Expr::Lambda(head, expr) => {
                                        let mut child_scope = TypeScope::child(&child_scope);
                                        let vt_acc_elem =
                                            ValueType::Tuple(vec![vt.as_ref().clone(), t.clone()]);
                                        child_scope.push(head.clone(), vt_acc_elem);
                                        // we just need to check that these types unify, the value is unimportant
                                        let _ret_type = scope
                                            .unify(&expr.infer_type(&child_scope)?, vt.as_ref())?;
                                        Ok(vt_acc_seq)
                                    }
                                    other => Err(anyhow!(
                                        "AccumUntil second argument type should be lambda, found {other:?} instead"
                                    )),
                                }
                            }
                            other => Err(anyhow!(
                                "AccumUntil first argument (lambda) return type should be Bool, found {other:?} instead"
                            )),
                        }
                    }
                    other => Err(anyhow!(
                        "AccumUntil first argument type should be lambda, found {other:?} instead"
                    )),
                }
            }
            Format::Maybe(x, a) => match x.infer_type(scope)? {
                t if bool_or_any(&t) => {
                    let t = self.infer_format_type(scope, a)?;
                    Ok(ValueType::Option(Box::new(t)))
                }
                other => Err(anyhow!(
                    "Maybe-predicate is not a bool-type: {x:?} ~ {other:?}"
                )),
            },
            Format::Peek(a) => self.infer_format_type(scope, a),
            Format::PeekNot(_a) => Ok(ValueType::Tuple(vec![])),
            // (count, value), with `count` typed as `Format::Pos` is
            Format::SkipTo(a) => Ok(ValueType::Tuple(vec![
                ValueType::NumericHole,
                self.infer_format_type(scope, a)?,
            ])),
            Format::Slice(len, a) => match len.infer_type(scope)? {
                t if unsigned_or_any(&t) => self.infer_format_type(scope, a),
                other => Err(anyhow!(
                    "Slice length should be unsigned or auto, found {other:?} instead"
                )),
            },
            Format::Bits(a) => {
                if a.reaches_bits(self, &mut HashSet::new()) {
                    return Err(anyhow!(
                        "nested `Bits`: the body of a `Bits` can reach another `Bits` on the same stream \
                         (one under `ParseFromView` counts, whatever mode its view was taken in)"
                    ));
                }
                self.infer_format_type(scope, a)
            }
            Format::WithRelativeOffset(base_addr, offset, a) => {
                for (what, expr) in [("base address", base_addr), ("offset", offset)] {
                    let t = expr.infer_type(scope)?;
                    if !unsigned_or_any(&t) {
                        return Err(anyhow!(
                            "WithRelativeOffset {what} should be unsigned or auto, found {t:?} instead"
                        ));
                    }
                }
                self.infer_format_type(scope, a)
            }
            Format::Map(a, expr) => {
                let arg_type = self.infer_format_type(scope, a)?;
                match expr.as_ref() {
                    Expr::Lambda(name, body) => {
                        let mut child_scope = TypeScope::child(scope);
                        child_scope.push(name.clone(), arg_type);
                        body.infer_type(&child_scope)
                    }
                    other => Err(anyhow!("Map: expected lambda, found {other:?}")),
                }
            }
            Format::Where(a, expr) => {
                let arg_type = self.infer_format_type(scope, a)?;
                match expr.as_ref() {
                    Expr::Lambda(name, body) => {
                        let mut child_scope = TypeScope::child(scope);
                        child_scope.push(name.clone(), arg_type.clone());
                        let t = body.infer_type(&child_scope)?;
                        if !bool_or_any(&t) {
                            return Err(anyhow!("Where: expected bool lambda, found {t:?}"));
                        }
                        Ok(arg_type)
                    }
                    other => Err(anyhow!("Where: expected lambda, found {other:?}")),
                }
            }
            Format::Compute(expr) => expr.infer_type(scope),
            Format::Let(name, expr, format) => {
                let t = expr.infer_type(scope)?;
                let mut child_scope = TypeScope::child(scope);
                child_scope.push(name.clone(), t);
                self.infer_format_type(&child_scope, format)
            }
            Format::LetView(name, format) => {
                let mut child_scope = TypeScope::child(scope);
                child_scope.push_view(name.clone());
                self.infer_format_type(&child_scope, format)
            }
            Format::LetFormat(f0, name, f) => {
                let t0 = self.infer_format_type(scope, f0)?;
                let mut new_scope = TypeScope::child(scope);
                new_scope.push(name.clone(), t0);
                self.infer_format_type(&new_scope, f)
            }
            Format::MonadSeq(f0, f) => {
                // We want to check that the type of f0 is inferable, but it is used anywhere in the type of self
                self.infer_format_type(scope, f0)?;
                self.infer_format_type(scope, f)
            }
            Format::Hint(_hint, f) => self.infer_format_type(scope, f),
            #[cfg(feature = "format_enforce")]
            Format::Enforce(f) => self.infer_format_type(scope, f),
            Format::Permit(f, expr) => {
                let t0 = expr.infer_type(scope)?;
                let t = self.infer_format_type(scope, f)?;
                Ok(scope.unify(&t0, &t)?)
            }
            Format::Match(head, branches) => {
                if branches.is_empty() {
                    return Err(anyhow!("infer_format_type: empty Match"));
                }
                let head_type = Rc::new(head.infer_type(scope)?);
                let mut t = ValueType::Any;
                for (pattern, branch) in branches {
                    t = scope.unify(
                        &t,
                        &pattern.infer_format_branch_type(
                            scope,
                            head_type.clone(),
                            self,
                            branch,
                        )?,
                    )?;
                }
                Ok(t)
            }
            Format::Dynamic(name, dynformat, format) => {
                match dynformat {
                    DynFormat::Huffman(lengths_expr, opt_values_expr) => {
                        // a sequence of U8 or U16, where `Any` and `Empty` pass, here and as the
                        // element type
                        let check = |expr: &Expr| -> AResult<()> {
                            let t = expr.infer_type(scope)?;
                            match seq_elem_or_any(t.clone()) {
                                Some(
                                    ValueType::U8
                                    | ValueType::U16
                                    | ValueType::Any
                                    | ValueType::Empty,
                                ) => Ok(()),
                                Some(other) => {
                                    Err(anyhow!("Huffman: expected U8 or U16, found {other:?}"))
                                }
                                None => Err(anyhow!("Huffman: expected Seq, found {t:?}")),
                            }
                        };
                        check(lengths_expr)?;
                        if let Some(values_expr) = opt_values_expr {
                            check(values_expr)?;
                        }
                    }
                }
                let mut child_scope = TypeScope::child(scope);
                child_scope.push_format(name.clone(), ValueType::U16);
                self.infer_format_type(&child_scope, format)
            }
            Format::Apply(name) => match scope.get_type_by_name(name) {
                ValueKind::Format(t) => Ok(t.clone()),
                ValueKind::View => Err(anyhow!("Apply: expected format, found View")),
                ValueKind::Value(t) => Err(anyhow!("Apply: expected format, found {t:?}")),
            },
            Format::Pos => Ok(ValueType::NumericHole),
            Format::ForEach(expr, lbl, format) => {
                let expr_t = expr.infer_type(scope)?;
                let Some(elem_t) = seq_elem_or_any(expr_t.clone()) else {
                    return Err(anyhow!("ForEach: expected Seq, found {expr_t:?}"));
                };
                let mut child_scope = TypeScope::child(scope);
                child_scope.push(lbl.clone(), elem_t);
                let inner_t = self.infer_format_type(&child_scope, format)?;
                Ok(ValueType::Seq(Box::new(inner_t)))
            }
            Format::LiftedOption(opt_f) => {
                let inner_type = match opt_f {
                    None => ValueType::Any,
                    Some(inner_f) => self.infer_format_type(scope, inner_f)?,
                };
                Ok(ValueType::Option(Box::new(inner_type)))
            }
            Format::WithView(view, v_format) => match v_format {
                ViewFormat::CaptureBytes(len) => {
                    view.check_type(scope)?;
                    match len.infer_type(scope)? {
                        t if unsigned_or_any(&t) => {}
                        other => {
                            return Err(anyhow!(
                                "CaptureBytes@0: expected unsigned or auto, found {other:?}"
                            ));
                        }
                    }
                    // NOTE[epic=view-format] - in the current base-model design and implementation, CaptureBytes captures a `Seq<U8>`
                    Ok(ValueType::Seq(Box::new(ValueType::U8)))
                }
                ViewFormat::ReadArray(len, kind) => {
                    view.check_type(scope)?;
                    match len.infer_type(scope)? {
                        t if unsigned_or_any(&t) => {}
                        other => {
                            return Err(anyhow!(
                                "ReadArray@0: expected unsigned or auto, found {other:?}"
                            ));
                        }
                    }
                    // NOTE[epic=view-format] - in the current base-model design and implementation, ReadArray captures a `Seq<K>` where K is informed by `kind`
                    let ty = match kind {
                        FixedReadKind::Base(bk) => ValueType::from(BaseNumType::from(*bk)),
                        FixedReadKind::FixedFormat(format_ref) => {
                            let level = format_ref.get_level();
                            // As in `typecheck::infer_var_view_format`, a `FixedFormat`
                            // reference is only valid if the referenced format is fixed-size
                            // and composed entirely of primitive fields (see
                            // `fixed::analyze_fixed_shape`); this is a precondition on
                            // construction, not a recoverable error.
                            fixed::analyze_fixed_shape(self, *format_ref).unwrap_or_else(|e| {
                                panic!(
                                    "format `{}` is not eligible for FixedFormat ReadArray: {e}",
                                    self.get_name(level),
                                )
                            });
                            self.get_format_type(level).clone()
                        }
                    };
                    Ok(ValueType::Seq(Box::new(ty)))
                }
                ViewFormat::ReifyView => {
                    view.check_type(scope)?;
                    Ok(ValueType::ViewObj)
                }
            },
            Format::Phantom(inner) => {
                let inner_t = self.infer_format_type(scope, &**inner)?;
                Ok(ValueType::PhantomData(Box::new(inner_t)))
            }
        }
    }
}
