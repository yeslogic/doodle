# Plan: deferred parsing (`Defer` / `Force`)

Status: design draft. Nothing here is implemented yet. It builds on `ReadStream` (#364 (B)), which is
already in place.

Convention: lines in ALLCAPS are decisions the user has confirmed. Everything else is a draft
proposal and may change; the open questions are collected at the end.

## Goal

DaeDaLus parses PDF objects lazily: the xref table gives each object's location, and an object is
parsed only when something resolves a reference to it. An object that nothing references is never
parsed, so damage to it cannot fail the parse.

Doodle has no in-grammar laziness. `experiments/doodle-pdf/src/pdf/host.rs` gets the same effect
with a host-driven second pass: `Host::resolve` compiles and runs `pdf.resolve_ref` (and
`pdf.obj_stream_entry`, `pdf.flate_decode`) on demand, passing the first pass's values back in as
`Expr` literals (`value_to_expr`). `Defer`/`Force` moves that pattern into the grammar: a
deferred parse is a value, and forcing it is a format.

## Semantics

### `Defer`

`Defer` produces a thunk: a parse of a named format, with given arguments, over a given view, to
be run later.

- It consumes no input, like `ParseFromView`.
- It evaluates the thunk's arguments and its view when the `Defer` runs, exactly as `parse_call`
  evaluates a call's arguments (`src/decoder.rs`). Only the parse itself is delayed.
- A called format sees only its arguments: `parse_call` binds them in a fresh scope rooted at
  `Scope::Empty`. A thunk therefore needs no snapshot of the surrounding scope. Its "context" is
  exactly its evaluated arguments.

`Defer(v, f, args, views)` is a delayed `ParseFromView(v, ItemVar(f, args, views))`.

### `Force`

`Force(e)`, where `e : Defer<T>`, runs the thunk's parse (or returns its memoized result) and
yields `T`. It consumes no input at the force site: the deferred parse runs over the thunk's own
view, wherever the `Force` happens to be.

A FAILED FORCE BEHAVES AS `Format::Fail` AT THE FORCE SITE, apart from side effects. Depending on
the bracketing, the outcome is one of:

1. ANOTHER BRANCH IS TRIED THAT DOES NOT FORCE THE SAME THUNK, e.g.
   `do { sz <- do { x <- defer v f; First { force x; compute 0 } }; $$ <- with_view vv $ capture_bytes sz }`.
2. THE PARSE FALLS BACK TO A BRANCH OUTSIDE THE SCOPE OF THE `Defer`, when no parallel branch
   avoids the `Force`, e.g.
   `First { do { x <- defer v f; sz <- force x; with_view vv $ capture_bytes sz }; with_view vv $ capture_bytes 0 }`.
3. THE WHOLE PARSE FAILS, outside any alternation (e.g. `doodle file --as-format` with a top
   format that isn't a union).

The examples are in DaeDaLus-style notation. DaeDaLus `First` is biased choice with backtracking,
which in doodle is `UnionNondet` (compiled to `Decoder::Parallel`). A plain `Union` compiles to
`Decoder::Branch(MatchTree, ..)`, which commits to the branch its lookahead chooses. A `Force`
failure in that branch then fails the union, as a `Fail` would. Grammars porting `First` around a
`Force` use `UnionNondet`.

### Memoization

A thunk's parse depends only on its captured arguments, its view, the immutable input and the
program, so forcing is idempotent and deterministic. Each thunk holds one shared memo, and every
copy of the thunk sees it.

A FAILED FORCE IS MEMOIZED, AND EVERY LATER FORCE OF THE SAME THUNK (E.G. ON A FALLBACK BRANCH)
FAILS IMMEDIATELY WITHOUT RUNNING THE PARSE, SINCE THE FAILURE IS GUARANTEED TO RECUR.

Two kinds of failure depend on where the thunk is forced from, not only on what it captured. They
are not memoized:

- **Recursion limit.** Depth is the thread-local `RECURSION_DEPTH`, counted by `RecursionGuard`
  (`src/decoder.rs`) across the whole call stack. A forced parse starts at the force site's depth,
  so a thunk can hit the limit when forced from deep inside a structure and succeed when forced
  from a shallow fallback. Proposal: a limit failure leaves the memo empty, and the next force
  retries. (The alternative, running each forced parse at a fresh depth, makes the result a
  property of the thunk, but then chains of forces are no longer bounded by the limit and need a
  separate guard.)
- **Cycles.** Each thunk has an in-progress flag, and forcing a thunk while it is already being
  forced is an error. If A forces B and B forces A, B's failure comes from the forcing order, not
  from B itself: forced later, after A has finished, B could succeed. Proposal: a cycle is a fatal
  error that no union can recover from, so a run that hits one memoizes nothing. For PDF this is
  enough: resolving a reference does not resolve the references nested inside the object, so a
  real cycle comes only from something like an indirect `/Length` that leads back to its own
  object, which is a malformed file. (The alternative is a flag on `DecodeError` marking failures
  that a cycle error caused, directly or not, and never memoizing those. That is exact, but every
  error-wrapping site has to carry the flag along.)

The thunk being forced never stores a cycle error in its own memo: only the outermost force of a
thunk writes its memo.

### Warnings

A successful parse also returns warnings (`WithErr`, unwrapped by `extract_warn` in
`Program::run`). The memo stores a successful force's warnings next to its value. Proposal: report
them at the first force only, matching how a single parse reports them.

### Acceptance

Deferral accepts strictly more than eager parsing: a thunk that is never forced never fails. That
is the point for PDF (unreferenced damaged objects), and tests state it explicitly.

## Representation by layer

### `Format`

```rust
Format::Defer(ViewExpr, usize, Vec<Expr>, Vec<ViewExpr>)  // view, level, args, view args
Format::Force(Box<Expr>)
```

The deferred body is restricted to a call of a named format, the same shape as
`Format::ItemVar(usize, Vec<Expr>, Vec<ViewExpr>)`. An arbitrary `Format` body would need the
compiler to find its free variables and snapshot them, and that body can always be lifted into a
named format first, so the general form adds nothing that matters for now.

### Types

`ValueType::Defer(Box<ValueType>)` is a distinct type, with no implicit coercion to or from `T`.
Registration and the `TypeChecker` type `Defer` like a call to its level, wrapped in `Defer`, and
`Force(e)` by requiring `e : Defer<T>` and producing `T`.

### Forcing is explicit

Only `Format::Force` forces. Expressions never force. `Expr` evaluation (`eval_generic` in
`src/decoder/eval.rs`) has only a scope: no program and no input. Forcing inside expressions would
mean adding both to every expression evaluation. It would also turn a decode failure into an
expression error and lose the backtracking behaviour above. `Force` runs inside `Decoder::parse`,
which already has both.

To an expression, a thunk is opaque. It can be bound, stored in records and sequences, and passed
as an argument, including into another thunk.

### `Decoder`

`Decoder::Defer` and `Decoder::Force` mirror the `Format` variants, in both `src/decoder.rs` and
`src/loc_decoder.rs`.

### `Value`

```rust
Value::Defer(Rc<Thunk>)

struct Thunk {
    level: usize,
    args: Vec<(Label, Value)>,
    view_args: Vec<(Label, ThunkView)>,
    view: ThunkView,
    forcing: Cell<bool>,
    result: OnceCell<Result<(Value, Warnings), Rc<DecodeError>>>,
}

struct ThunkView {
    start: usize,       // where the wrapped ctxt's input starts, relative to the root buffer
    end: usize,         // where the wrapped ctxt's input ends, relative to the root buffer
    offset: usize,      // the wrapped ctxt's offset: a byte offset, or the bit cursor in bit mode
    kind: BufferKind,
    mode: BinaryMode,   // Bytes, or Bits { trim }
}
```

`Force` rebuilds
`ReadStream { ctxt: ReadCtxt { input: &root[start..end], offset, kind }, mode, root }` (see
"Reaching the root at force time"). In byte mode `start` is always 0. `BinaryMode` is private to
`src/read.rs` today and would become `pub(crate)`.

- `OnceCell` rather than `RefCell`: `OnceCell::get` returns a `&Value` tied to the `Rc`, which
  fits doodle's borrowing accessors (`coerce_mapped_value` returns `Coerced<&Self>`). A `RefCell`
  would hand back a guard instead.
- `Value` derives `Clone, PartialEq, Eq, Hash, Debug, Serialize` (`src/decoder/value.rs`).
  `OnceCell` has no `Hash` or `Serialize`, so `Thunk` implements these by hand; `Value` keeps its
  derives. Proposal: equality and hashing compare `(level, args, view_args, view)`, not the memo.
  `Value::Numeric(Rc<TypedConst>)` is the existing precedent for `Rc` inside `Value`.
- View arguments are captured as `ThunkView`s, not `Value::View { offset }`. A reified view keeps
  only its offset (`parse_reify_view`), and that is not enough to rebuild a `ReadStream`.

`loc_decoder.rs` (`ParsedValue`) needs the same variant.

### Output

The tree and flat printers never force. A thunk prints as a marker, e.g.
`[lazy #id: <level name>@<offset>]`, plus its value if something has already forced it. A thunk is
forced or not depending on evaluation order, but the interpreter is deterministic, so output stays
reproducible. `#id` comes from a per-run counter, not a pointer address, so snapshots stay stable.

### Codegen and prelude

213 of the 586 structs in `generated/gencode.rs` already have an `'input` lifetime and hold
`View<'input>` or `&'input [u8]`. A generated thunk can do the same:

```rust
pub struct Lazy<'input, T> { /* Rc of: level-specific args, View<'input>, OnceCell<PResult<T>> */ }
impl<'input, T> Lazy<'input, T> {
    pub fn force(&self, p: &mut Parser<'input>) -> PResult<&T>;
}
```

`Lazy` lives in the prelude, with the memo shared through `Rc`, and hand-written `Clone`/`Debug`/
`PartialEq`/`Serialize`. Each `Defer` site generates code that builds the thunk from a closure over
its owned arguments, calling that level's decode function. The rules on buffers and memoization
below apply to it unchanged.

## Buffers and lifetimes

Both interpreters run on `ReadStream<'a>` (`src/read.rs`, #364 (B)): a `ReadCtxt` plus a
`BinaryMode`, which is `Bytes` or `Bits { trim: u8 }`. In bit mode, the wrapped ctxt's input is
re-sliced to start at the byte where `Bits` was entered, its `offset` is the bit cursor, and the
cursor's bound is `input.len() * 8 - trim`. `Program::run` and `run_with_loc` take a `ReadCtxt`
and wrap it with `ReadStream::from_ctxt`, and `View<'a>` (`src/scope.rs`) is `ReadStream<'a>`.

### Where buffers are created

The input to `Program::run::<'input>` lives for all of `'input`, longer than any local in a
`Decoder::parse` call. Every byte-mode stream derived from it keeps the root's start pointer and
counts its offset from there: `split_at` delegates to `ReadCtxt::split_at`, which only cuts off the
end. `enter_bits` moves the start forward to the current byte, and from then on bit-mode `split_at`
also only cuts off the end (recording `trim`). `Slice`, `ParseFromView`, `WithRelativeOffset`,
view `Offset` and `Bits` all derive their streams this way, so the wrapped ctxt's input is always a
subslice of the root, and any such view can be rebuilt from the root buffer, that subslice's
`(start, end)`, the offset and the mode.

Exactly one decoder creates a new buffer, in each interpreter:

| Decoder | Interpreter | `loc_decoder` | Buffer |
|---|---|---|---|
| `DecodeBytes` | `parse_decode_bytes`: `ReadStream::from_value(&bytes)` | same | local `Vec<u8>` |

`Bits` used to expand the input into a local `Vec` of 0/1 bytes. It now enters bit mode over the
outer buffer (`enter_bits` / `exit_bits`), so it creates no buffer.

A thunk over a `DecodeBytes` buffer would dangle once that decoder returned, for example
`LetFormat(DecodeBytes(e, LetView(ident, Defer(vvar(ident), f, ..))), binding, Force(binding))`.
A thunk over a view of the root buffer can never dangle.

### What PDF needs

Every grammar call `Host` makes runs from `ReadCtxt::new(self.input)`, the root buffer at offset 0.
Decoded bytes always cross as owned values (`Seq<u8>`), never as buffers: `pdf.obj_stream_entry`
takes the decoded `bytes` as an argument and does its own `decode_bytes`
(`experiments/doodle-pdf/src/pdf/decl.rs`). The in-grammar version therefore needs only:

- root-view thunks of `pdf.resolve_ref`, and
- thunks whose body runs its own `DecodeBytes` over a `Seq<u8>` argument. The decoded buffer
  exists only during the forced parse, and the result is an owned `Value`.

To inflate an object stream only once, its decompression can be a root-view thunk of its own,
passed as an argument to each entry's thunk. Each entry still copies the bytes, because
`parse_decode_bytes` turns `Seq<Value>` into a `Vec<u8>` on every run. That is a copy per entry,
not a re-inflate.

PDF never needs a thunk over a decoded buffer, so thunks are restricted to root-derived views.

### Reaching the root at force time

Proposal: add `root: &'a [u8]` to `ReadStream`, so it becomes `ReadStream { ctxt, mode, root }`.
`ReadCtxt` stays as it is.

- `ReadCtxt`'s fields are all `pub`, so a field there would change its public layout and break
  struct-literal construction downstream. `ReadStream` is internal to the interpreters.
- Every `parse_*` / `loc_parse_*` function already takes a `ReadStream`, so the field reaches
  every parse frame without a new parameter.
- `ReadStream::from_ctxt` sets `root = ctxt.input`. This is correct even for a ctxt that has
  already been split, because `split_at` keeps the start pointer. `split_at`, `seek_to`,
  `enter_bits` and the other methods carry `root` along unchanged, including `enter_bits`, which
  moves the ctxt's start but not the root's.
- `DecodeBytes` builds its stream from the outer stream, so that the new buffer inherits the outer
  `root`: e.g. `outer.decode_buffer(&bytes)` in place of today's `ReadStream::from_value(&bytes)`.
  A `&'input [u8]` coerces to the local lifetime, so no `unsafe` is needed.
- `Defer` checks that `view.ctxt.input` lies within `view.root`, comparing address ranges
  (`as_ptr_range`). Both buffers are alive at that moment, so the comparison is sound, and `start`
  is then the difference of the two start addresses. An equality check on the start pointers is
  not enough: it holds in byte mode, but a bit-mode ctxt starts at the byte where `Bits` was
  entered. A `DecodeBytes` buffer is a separate live allocation, so its range cannot lie within the
  root's. If the check fails, it is a decode error ("`Defer` over a non-root buffer").
- `Force` rebuilds the thunk's stream from the `root` of whatever stream it is handed, even one
  inside some other `DecodeBytes` (see `ThunkView` above).

The cost is 16 more bytes in a type that is passed through every parse frame: `ReadStream` would
grow from 40 bytes to 56, against `ReadCtxt`'s 32. That is worth measuring. Shrinking
`BinaryMode` from 24 bytes to one word removed about half of the instructions `ReadStream` added
on a byte-only font decode, because the stream is copied on every read. Codegen's `View<'a> { buffer, start_offset }` (`src/parser/view.rs`) can carry
the same field.

If thunks over decoded buffers are ever needed: a linked stack of live `DecodeBytes` buffers, each
with a fresh id taken from a counter (not a pointer, since freed addresses are reused), held as
another `ReadStream` field. A thunk records its buffer's id, and a `Force` whose id is no longer on
the stack fails.

### Bit-mode views

Because `View` is `ReadStream`, a view taken inside `Bits` keeps bit addresses, and a captured view
records its mode (see `ThunkView`).

The mode at a `Force` site has no effect on the forced parse. A byte-mode thunk forced inside a
`Bits` parse runs in byte mode over its own view, because `Force` takes only `root` from the stream
at the force site.

Open: whether `Defer` over a bit-mode view is allowed.

- Allowing it costs only the `start` and `mode` fields, and the rule stays uniform: only views
  inside `DecodeBytes` are rejected.
- Forbidding it keeps `ThunkView` byte-only (no `start` or `mode`), with the check
  `mode == Bytes && ctxt.input.as_ptr() == root.as_ptr()`.

PDF needs neither, so this is not a PDF requirement. Proposal: allow it, because the rebuild is
exact.

### Memoized failures and the `Fail` buffer

A memoized `Fail` keeps its `DecodeErrorKind::Fail` buffer for as long as the thunk lives.
`fail` / `loc_fail` take that buffer from `ReadStream::snapshot_buffer`, capped at 64 bytes from
the failure offset (in bit mode, the whole bytes covering up to 64 bits), so each memoized failure
holds at most 64 bytes, not a copy of the root buffer.

## Analyses

- **Lookahead (`MatchTree`):** `Defer` is an epsilon that produces a value, and lookahead never
  looks inside it. `Force` consumes nothing but can fail, like a `Where` condition, and lookahead
  cannot see through it. In a `Union`, two branches that differ only by a `Force` are reported as
  ambiguous; the grammar uses `UnionNondet` there.
- **Void judgement:** neither `Defer` nor `Force` is judged void.
- **Recursion:** `Defer` of a format's own level is not left recursion, since nothing is parsed at
  the `Defer`. `Force` goes through the same recursion-limit guard as `Decoder::Recursive`, so
  chains of forces are bounded. The `Seq` of visited references that `pdf.resolve_ref` takes can
  be replaced by the in-progress flag; its budget argument (256 in `Host::resolve`) can stay.

## Scope of the change

`Format::ParseFromView` is matched at about 25 sites: typecheck, registration (`src/lib.rs`,
`src/format.rs`), `src/alt.rs`, `src/helper.rs`, the tree and flat printers, codegen
(`src/codegen/mod.rs`, `typed_format.rs`) and the `doodle-formats` CLI. Expect about that many for
each of `Defer` and `Force`, plus both interpreters, the prelude's `Lazy`, and the `ReadStream`
`root` field.

## Open questions

1. **Explicit `Force`:** confirm that only `Format::Force` forces, and expressions never do.
2. **Restricted body:** confirm that `Defer` takes a level and arguments, not an arbitrary `Format`.
3. **Root buffer:** confirm a `ReadStream::root` field, and that thunks are restricted to
   root-derived views. Can bit-mode views be deferred (allowed, proposed)?
4. **Recursion-limit failures:** not memoized (proposed), or run each forced parse at a fresh
   depth with its own guard?
5. **Cycles:** a fatal error (proposed), or a flag on `DecodeError` that keeps cycle-caused
   failures out of the memo?
6. **Warnings:** reported at the first force only (proposed), or at every force?
7. **Output marker:** the exact form of `[lazy #id: ...]`, and whether a forced thunk prints its
   value or only the marker.
8. **Thunk equality:** structural `(level, args, view_args, view)` (proposed), or identity of the
   `Rc`?
