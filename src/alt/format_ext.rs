use super::*;

#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
#[serde(tag = "tag", content = "data")]
pub enum GroundFormat {
    /// Reference to a top-level item
    ItemVar(usize, Vec<Expr>, Vec<ViewExpr>), // FIXME - do the exprs here need type(+) info?
    /// A format that never matches, with an optional message (see [`Format::FailWith`])
    Fail(FailMsg),
    /// Matches if the end of the input has been reached
    EndOfInput,
    /// Skips bytes if necessary to align the current offset to a multiple of N
    Align(NonZeroUsize),
    /// Matches a byte in the given byte set
    Byte(ByteSet),
    /// Apply a dynamic format from a named variable in the scope
    Apply(Label),
    /// Current byte-offset relative to start-of-buffer (as a U64(?))
    Pos,
    /// Skip the remainder of the stream, up until the end of input or the last available byte within a Slice
    SkipRemainder,
    /// Compute a value
    Compute(Box<Expr>),
    /// Apply a ViewFormat(Ext) to a specified view-level expression
    WithView(ViewExpr, ViewFormatExt),
}

/// Descent-patterns for Formats that hold a single `Box<Format>`
#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
pub enum MonoKind {
    Variant(Label),
    Repeat,
    Repeat1,
    RepeatCount(Box<Expr>),
    RepeatBetween(RepeatRange),
    RepeatUntilLast(Box<Expr>),
    RepeatUntilSeq(Box<Expr>),
    AccumUntil(Box<Expr>, Box<Expr>, Box<Expr>, TypeHintExt),
    ForEach(Box<Expr>, Label),
    Maybe(Box<Expr>),
    Peek,
    PeekNot,
    SkipTo,
    Slice(Box<Expr>),
    Bits,
    WithRelativeOffset(Box<Expr>, Box<Expr>),
    Map(Box<Expr>),
    Where(Condition),
    Let(Label, Box<Expr>),
    LetView(Label),
    Dynamic(Label, DynFormat),
    DecodeBytes(Box<Expr>),
    ParseFromView(ViewExpr),
    Hint(StyleHint),
    Phantom,
    #[cfg(feature = "format_enforce")]
    Enforce,
    Permit(Box<Expr>),
}

/// Descent-patterns for Formats that hold `Vec<Format>`
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub enum PolyKind {
    Union,
    UnionNondet,
    Tuple,
    Sequence,
}

/// Descent-patterns for Formats that hold `Vec<(Pattern, Format)>`
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub enum PatKind {
    Match(Box<Expr>),
}

/// Descent-patterns for Formats that hold an `Option<Box<Format>>`
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub enum OptKind {
    LiftedOption,
}

/// Descent-patterns for `Formats` that hold two `Box<Format>`s
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub enum DuoKind {
    MonadSeq,
    LetFormat(Label),
}

#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
#[serde(tag = "tag", content = "data")]
pub enum EpiFormat<B = Box<FormatExt>, V = Vec<FormatExt>, P = Vec<(Pattern, FormatExt)>> {
    Mono(MonoKind, B),
    Duo(DuoKind, B, B),
    Poly(PolyKind, V),
    Pat(PatKind, P),
    Opt(OptKind, Option<B>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "tag", content = "data")]
pub enum MetaFormat {
    EngineSpecific {
        base_model: Box<FormatExt>,
        alt_model: Box<FormatExt>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "tag", content = "data")]
pub enum ViewFormatExt {
    /// Captures a byte-slice of a View, given an expression for the byte-length of the slice
    CaptureBytes(Box<Expr>),
    /// Captures a scoped ReadArray of the given unit, given an expression for element-count (*NOT* byte-length)
    ReadArray(Box<Expr>, FixedReadKind),
    /// Constructs a View-object in the value layer
    ReifyView,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "tag", content = "data")]
pub enum FormatExt {
    Ground(GroundFormat),
    Epi(EpiFormat),
    Meta(MetaFormat),
}

impl FormatExt {
    pub fn ground(f: GroundFormat) -> FormatExt {
        FormatExt::Ground(f)
    }

    pub fn epi(f: EpiFormat) -> FormatExt {
        FormatExt::Epi(f)
    }

    pub fn meta(f: MetaFormat) -> FormatExt {
        FormatExt::Meta(f)
    }

    pub fn is_ground(&self) -> bool {
        matches!(self, FormatExt::Ground(_))
    }

    pub fn is_epi(&self) -> bool {
        matches!(self, FormatExt::Epi(_))
    }

    pub fn is_meta(&self) -> bool {
        matches!(self, FormatExt::Meta(_))
    }

    pub fn contains_meta(&self) -> bool {
        match self {
            FormatExt::Ground(_) => false,
            FormatExt::Epi(f) => f.contains_meta(),
            FormatExt::Meta(_) => true,
        }
    }

    pub(crate) fn __chain_record<Name: IntoLabel>(
        mut captured: Vec<(Label, Expr)>,
        remaining: &mut Vec<(Option<(Name, bool)>, FormatExt)>,
    ) -> FormatExt {
        if remaining.is_empty() {
            if captured.is_empty() {
                // NOTE - avoid constructing 'empty records' by returning a unit
                FormatExt::Ground(GroundFormat::Compute(Box::new(Expr::UNIT)))
            } else {
                FormatExt::Ground(GroundFormat::Compute(Box::new(Expr::Record(captured))))
            }
        } else {
            let this = remaining.pop().unwrap();
            let (label, format_ext) = this;
            match label {
                None => FormatExt::Epi(EpiFormat::Duo(
                    DuoKind::MonadSeq,
                    Box::new(format_ext),
                    Box::new(FormatExt::__chain_record(captured, remaining)),
                )),
                Some((name, is_persist)) => {
                    let name: Label = name.into();
                    if is_persist {
                        captured.push((name.clone(), Expr::Var(name.clone())));
                    }
                    FormatExt::Epi(EpiFormat::Duo(
                        DuoKind::LetFormat(name),
                        Box::new(format_ext),
                        Box::new(FormatExt::__chain_record(captured, remaining)),
                    ))
                }
            }
        }
    }
}

impl EpiFormat {
    pub fn contains_meta(&self) -> bool {
        match self {
            EpiFormat::Mono(_, b) => b.contains_meta(),
            EpiFormat::Duo(_, b0, b1) => b0.contains_meta() || b1.contains_meta(),
            EpiFormat::Poly(_, v) => v.iter().any(FormatExt::contains_meta),
            EpiFormat::Pat(_, p) => p.iter().any(|(_, f)| f.contains_meta()),
            EpiFormat::Opt(_, opt_f) => opt_f.as_ref().is_some_and(|f| f.contains_meta()),
        }
    }
}

mod __impls {
    use super::*;
    use crate::{TypeHint, ViewFormat};

    impl From<GroundFormat> for FormatExt {
        fn from(f: GroundFormat) -> Self {
            FormatExt::Ground(f)
        }
    }

    impl From<EpiFormat> for FormatExt {
        fn from(f: EpiFormat) -> Self {
            FormatExt::Epi(f)
        }
    }

    impl From<MetaFormat> for FormatExt {
        fn from(f: MetaFormat) -> Self {
            FormatExt::Meta(f)
        }
    }

    impl From<Format> for FormatExt {
        fn from(value: Format) -> Self {
            match value {
                Format::ItemVar(level, exprs, views) => {
                    FormatExt::Ground(GroundFormat::ItemVar(level, exprs, views))
                }
                Format::RecVar(_) => unreachable!(
                    "Format::RecVar is rewritten to ItemVar at batch registration; never appears in a stored Format"
                ),
                Format::FailWith(msg) => FormatExt::Ground(GroundFormat::Fail(msg)),
                Format::EndOfInput => FormatExt::Ground(GroundFormat::EndOfInput),
                Format::Align(n) => FormatExt::Ground(GroundFormat::Align(n)),
                Format::Byte(byte_set) => FormatExt::Ground(GroundFormat::Byte(byte_set)),
                Format::Variant(name, format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::Variant(name),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::Union(formats) => FormatExt::Epi(EpiFormat::Poly(
                    PolyKind::Union,
                    formats.into_iter().map(FormatExt::from).collect(),
                )),
                Format::UnionNondet(formats) => FormatExt::Epi(EpiFormat::Poly(
                    PolyKind::UnionNondet,
                    formats.into_iter().map(FormatExt::from).collect(),
                )),
                Format::Tuple(formats) => FormatExt::Epi(EpiFormat::Poly(
                    PolyKind::Tuple,
                    formats.into_iter().map(FormatExt::from).collect(),
                )),
                Format::Sequence(formats) => FormatExt::Epi(EpiFormat::Poly(
                    PolyKind::Sequence,
                    formats.into_iter().map(FormatExt::from).collect(),
                )),
                Format::Repeat(format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::Repeat,
                    Box::new(FormatExt::from(*format)),
                )),
                Format::Repeat1(format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::Repeat1,
                    Box::new(FormatExt::from(*format)),
                )),
                Format::RepeatCount(expr, format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::RepeatCount(expr),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::RepeatBetween(range, format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::RepeatBetween(range),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::RepeatUntilLast(expr, format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::RepeatUntilLast(expr),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::RepeatUntilSeq(expr, format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::RepeatUntilSeq(expr),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::AccumUntil(expr, expr1, expr2, type_hint, format) => {
                    FormatExt::Epi(EpiFormat::Mono(
                        MonoKind::AccumUntil(expr, expr1, expr2, type_hint.into()),
                        Box::new(FormatExt::from(*format)),
                    ))
                }
                Format::ForEach(expr, name, format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::ForEach(expr, name),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::Maybe(expr, format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::Maybe(expr),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::Peek(format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::Peek,
                    Box::new(FormatExt::from(*format)),
                )),
                Format::PeekNot(format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::PeekNot,
                    Box::new(FormatExt::from(*format)),
                )),
                Format::SkipTo(format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::SkipTo,
                    Box::new(FormatExt::from(*format)),
                )),
                Format::Slice(expr, format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::Slice(expr),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::Bits(format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::Bits,
                    Box::new(FormatExt::from(*format)),
                )),
                Format::WithRelativeOffset(expr, expr1, format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::WithRelativeOffset(expr, expr1),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::Map(format, expr) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::Map(expr),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::Where(format, cond) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::Where(cond),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::Compute(expr) => FormatExt::Ground(GroundFormat::Compute(expr)),
                Format::Let(name, expr, format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::Let(name, expr),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::LetView(name, format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::LetView(name),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::Match(expr, items) => FormatExt::Epi(EpiFormat::Pat(
                    PatKind::Match(expr),
                    items
                        .into_iter()
                        .map(|(p, f)| (p, FormatExt::from(f)))
                        .collect(),
                )),
                Format::Dynamic(name, dyn_format, format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::Dynamic(name, dyn_format),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::Apply(name) => FormatExt::Ground(GroundFormat::Apply(name)),
                Format::Pos => FormatExt::Ground(GroundFormat::Pos),
                Format::SkipRemainder => FormatExt::Ground(GroundFormat::SkipRemainder),
                Format::DecodeBytes(expr, format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::DecodeBytes(expr),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::ParseFromView(v_expr, format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::ParseFromView(v_expr),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::LetFormat(format, name, format1) => FormatExt::Epi(EpiFormat::Duo(
                    DuoKind::LetFormat(name),
                    Box::new(FormatExt::from(*format)),
                    Box::new(FormatExt::from(*format1)),
                )),
                Format::MonadSeq(format, format1) => FormatExt::Epi(EpiFormat::Duo(
                    DuoKind::MonadSeq,
                    Box::new(FormatExt::from(*format)),
                    Box::new(FormatExt::from(*format1)),
                )),
                Format::Hint(style_hint, format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::Hint(style_hint),
                    Box::new(FormatExt::from(*format)),
                )),
                Format::LiftedOption(Some(format)) => FormatExt::Epi(EpiFormat::Opt(
                    OptKind::LiftedOption,
                    Some(Box::new(FormatExt::from(*format))),
                )),
                Format::LiftedOption(None) => {
                    FormatExt::Epi(EpiFormat::Opt(OptKind::LiftedOption, None))
                }
                Format::WithView(name, view_format) => {
                    let view_format_ext = ViewFormatExt::from(view_format);
                    FormatExt::Ground(GroundFormat::WithView(name, view_format_ext))
                }
                Format::Phantom(inner) => {
                    let inner = Box::new(FormatExt::from(*inner));
                    FormatExt::Epi(EpiFormat::Mono(MonoKind::Phantom, inner))
                }
                #[cfg(feature = "format_enforce")]
                Format::Enforce(format) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::Enforce,
                    Box::new(FormatExt::from(*format)),
                )),
                Format::Permit(format, expr) => FormatExt::Epi(EpiFormat::Mono(
                    MonoKind::Permit(expr),
                    Box::new(FormatExt::from(*format)),
                )),
            }
        }
    }

    impl From<ViewFormat> for ViewFormatExt {
        fn from(value: ViewFormat) -> Self {
            match value {
                ViewFormat::CaptureBytes(len) => ViewFormatExt::CaptureBytes(len),
                ViewFormat::ReadArray(len, kind) => ViewFormatExt::ReadArray(len, kind),
                ViewFormat::ReifyView => ViewFormatExt::ReifyView,
            }
        }
    }

    impl From<ViewFormatExt> for ViewFormat {
        fn from(value: ViewFormatExt) -> Self {
            match value {
                ViewFormatExt::ReifyView => ViewFormat::ReifyView,
                ViewFormatExt::CaptureBytes(len) => ViewFormat::CaptureBytes(len),
                ViewFormatExt::ReadArray(len, kind) => ViewFormat::ReadArray(len, kind),
            }
        }
    }

    impl From<GroundFormat> for Format {
        fn from(f: GroundFormat) -> Self {
            match f {
                GroundFormat::Fail(msg) => Format::FailWith(msg),
                GroundFormat::Pos => Format::Pos,
                GroundFormat::EndOfInput => Format::EndOfInput,
                GroundFormat::SkipRemainder => Format::SkipRemainder,
                GroundFormat::Align(n) => Format::Align(n),
                GroundFormat::Byte(bs) => Format::Byte(bs),
                GroundFormat::Apply(lbl) => Format::Apply(lbl),
                GroundFormat::ItemVar(level, exprs, views) => Format::ItemVar(level, exprs, views),
                GroundFormat::Compute(expr) => Format::Compute(expr),
                GroundFormat::WithView(v_expr, vfx) => Format::WithView(v_expr, vfx.into()),
            }
        }
    }

    impl From<(MonoKind, Box<Format>)> for Format {
        fn from(value: (MonoKind, Box<Format>)) -> Self {
            let (kind, inner) = value;
            match kind {
                MonoKind::Variant(lab) => Format::Variant(lab, inner),
                MonoKind::Repeat => Format::Repeat(inner),
                MonoKind::Repeat1 => Format::Repeat1(inner),
                MonoKind::RepeatCount(expr) => Format::RepeatCount(expr, inner),
                MonoKind::RepeatBetween(range) => Format::RepeatBetween(range, inner),
                MonoKind::RepeatUntilLast(expr) => Format::RepeatUntilLast(expr, inner),
                MonoKind::RepeatUntilSeq(expr) => Format::RepeatUntilSeq(expr, inner),
                MonoKind::AccumUntil(expr, expr1, expr2, type_hint) => {
                    // FIXME - we have to hardcode this based on the current design
                    let type_hint = TypeHint::from(
                        type_hint.as_ref().clone().reify(&FormatCompiler::default()),
                    );
                    Format::AccumUntil(expr, expr1, expr2, type_hint, inner)
                }
                MonoKind::ForEach(expr, lab) => Format::ForEach(expr, lab, inner),
                MonoKind::Maybe(expr) => Format::Maybe(expr, inner),
                MonoKind::Peek => Format::Peek(inner),
                MonoKind::PeekNot => Format::PeekNot(inner),
                MonoKind::SkipTo => Format::SkipTo(inner),
                MonoKind::Slice(expr) => Format::Slice(expr, inner),
                MonoKind::Bits => Format::Bits(inner),
                MonoKind::WithRelativeOffset(expr, expr1) => {
                    Format::WithRelativeOffset(expr, expr1, inner)
                }
                MonoKind::Map(expr) => Format::Map(inner, expr),
                MonoKind::Where(expr) => Format::Where(inner, expr),
                MonoKind::Let(lab, expr) => Format::Let(lab, expr, inner),
                MonoKind::Dynamic(lab, dyn_format) => Format::Dynamic(lab, dyn_format, inner),
                MonoKind::DecodeBytes(expr) => Format::DecodeBytes(expr, inner),
                MonoKind::ParseFromView(v_expr) => Format::ParseFromView(v_expr, inner),
                MonoKind::Hint(style_hint) => Format::Hint(style_hint, inner),
                MonoKind::LetView(ident) => Format::LetView(ident, inner),
                MonoKind::Phantom => Format::Phantom(inner),
                #[cfg(feature = "format_enforce")]
                MonoKind::Enforce => Format::Enforce(inner),
                MonoKind::Permit(expr) => Format::Permit(inner, expr),
            }
        }
    }

    impl From<(DuoKind, Box<Format>, Box<Format>)> for Format {
        fn from(value: (DuoKind, Box<Format>, Box<Format>)) -> Self {
            let (kind, f0, f1) = value;
            match kind {
                DuoKind::MonadSeq => Format::MonadSeq(f0, f1),
                DuoKind::LetFormat(lab) => Format::LetFormat(f0, lab, f1),
            }
        }
    }

    impl From<(PolyKind, Vec<Format>)> for Format {
        fn from(value: (PolyKind, Vec<Format>)) -> Self {
            let (kind, fs) = value;
            match kind {
                PolyKind::Union => Format::Union(fs),
                PolyKind::UnionNondet => Format::UnionNondet(fs),
                PolyKind::Tuple => Format::Tuple(fs),
                PolyKind::Sequence => Format::Sequence(fs),
            }
        }
    }

    impl From<(OptKind, Option<Box<Format>>)> for Format {
        fn from(value: (OptKind, Option<Box<Format>>)) -> Self {
            let (kind, f) = value;
            match kind {
                OptKind::LiftedOption => Format::LiftedOption(f),
            }
        }
    }

    impl From<(PatKind, Vec<(Pattern, Format)>)> for Format {
        fn from(value: (PatKind, Vec<(Pattern, Format)>)) -> Self {
            let (kind, fs) = value;
            match kind {
                PatKind::Match(expr) => Format::Match(expr, fs),
            }
        }
    }
}
