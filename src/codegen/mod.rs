use crate::format::FailMsg;
use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::BTreeSet,
    hash::{Hash, Hasher},
    rc::Rc,
};

use trace::get_and_increment_seed;

use crate::{
    Arith, BaseType, CommonOp, DynFormat, Expr, FixedReadKind, Format, FormatModule, FormatRef,
    IntRel, IntoLabel, KeySearch, Label, MatchTree, Pattern, RepeatRange, StyleHint, UnaryOp,
    ViewExpr, ViewFormat,
    bounds::Bounds,
    byte_set::ByteSet,
    codegen::typed_format::TypedFixedReadKind,
    decoder::extract_pair,
    numeric::elaborator::{TypedBinOp, TypedCast, TypedUnaryOp},
    parser::error::TraceHash,
    typecheck::{TypeChecker, UType, UVar, WHNFSolution},
    validation::{Severity, TypedCondition},
    valuetype::{BaseNumType, SeqBorrowHint, ValueType},
};
use intmap::IntMap;

use crate::numeric::{
    core::Expr as NumExpr,
    elaborator::{IntType as NumIntType, TypedExpr as TypedNumExpr},
};

pub(crate) mod catalog;

mod ixlabel;
use ixlabel::IxLabel;

pub(crate) mod model;
use model::traits::TraitObject;
mod name;
use name::{Derivation, NameAtom, PathLabel};
mod path_names;
use path_names::NameGen;

pub(crate) mod rust_ast;
pub use rust_ast::ToFragment;
use rust_ast::{
    analysis::{
        CopyEligible,
        heap_optimize::{HeapOptimize, HeapStrategy},
    },
    rebind::Rebindable,
    resolve::Resolvable,
    *,
};

mod tests;

mod trace;

mod typed_decoder;
pub(crate) use typed_decoder::{GTCompiler, GTDecoder, TypedDecoder};

pub(crate) mod typed_format;
use typed_format::{
    GenType, LevelCell, TypedDynFormat, TypedExpr, TypedFormat, TypedPattern, TypedViewExpr,
    TypedViewFormat,
};

mod util;
use util::{BTree, MapLike, StableMap};

mod case_logic;
pub use case_logic::*;
mod elaborator;
pub use elaborator::*;
mod embed;
use embed::*;
mod gen_ast;
use gen_ast::*;
mod lambda;
pub(crate) use lambda::*;
mod lift;
pub use lift::*;
mod refutability;
use refutability::*;

pub(crate) type Typed<T> = (T, GenType);

/// Produces a probabilistically unique TraceHash based on the value of a thread-local counter-state
/// (and post-increments the counter).
///
/// In order to produce output values that are more lexically distinct than the initially small
/// seed-values, performs a hashing operation over the raw seed.
fn get_trace(_salt: &impl std::hash::Hash) -> TraceHash {
    let mut hasher = std::hash::DefaultHasher::new();
    let seed = get_and_increment_seed();

    // Because the seed will always be unique, salting is unnecessary in the current model
    // In a context where we want the seed to remain small, we might re-use it with different
    // locally-distinct salt values

    // _salt.hash(&mut hasher);
    seed.hash(&mut hasher);

    hasher.finish()
}

// ANCHOR[epic=main-fn] - `generate_code` function
/// Generates Rust code for a given `top_format` that is treated as the entry-point into a
/// format-module `module`. Any formats within `module` that are inaccessible via exploration
/// of `top_format` may be omitted from the resulting code-output.
pub fn generate_code(module: &FormatModule, top_format: &Format) -> impl ToFragment + use<> {
    let mut items = Vec::new();

    let Generator {
        sourcemap,
        mut elaborator,
    } = Generator::compile(module, top_format);
    let mut table = elaborator.codegen.name_gen.manifest_renaming_table();
    // Set of identifiers we have picked as bespoke names for decoder functions based on the type they are parsing (rather than sequentially enumerated)
    let mut fn_renames = BTreeSet::<Label>::new();
    let type_context = &elaborator.codegen.defined_types[..];
    let src_context = rust_ast::analysis::SourceContext::from(type_context);
    let mut type_decls = Vec::from_iter(elaborator.codegen.defined_types.iter().map(|type_decl| {
        elaborator
            .codegen
            .name_gen
            .rev_map
            .get_key_value(type_decl)
            .unwrap()
    }));
    type_decls.sort_by_key(|(_, (ix, _))| ix);
    // a committed reservation aliased to an identical decl (see `NameGen::commit_reservation`)
    // leaves a duplicate slot in `defined_types` that resolves to the same `rev_map` entry
    type_decls.dedup_by_key(|(_, (ix, _))| *ix);
    const HEAP_STRATEGY: HeapStrategy =
        HeapStrategy::new().variant_cutoff(128)
        // .absolute_cutoff(128)
        ;
    let catalog = catalog::make_index(&type_decls, &sourcemap.decoder_skels);

    let type_parse_info = model::traits::object_api::TypeParseInfo {
        catalog: &catalog,
        decoders: &sourcemap.decoder_skels,
    };

    let fixed_format_info = model::traits::smallsorts::FixedFormatInfo {
        module,
        targets: &elaborator.codegen.fixed_format_defs,
        t_formats: &elaborator.t_formats,
        defined_types: type_context,
    };
    // Tracks which `defined_types` indices already have a `ReadUnchecked` impl emitted, so that a
    // `SpineElem::Indirect` target reachable from more than one array (directly, or recursively
    // through a `Record` field -- see `ReadUnchecked::generate_impls_for`) only gets one impl in
    // the final output.
    let mut read_unchecked_emitted = BTreeSet::<usize>::new();

    // SECTION - type-declaration generation loop
    for (type_decl, (ix, path)) in type_decls.into_iter() {
        let name = elaborator
            .codegen
            .name_gen
            .ctxt
            .find_name_for(path)
            .expect("no name found");
        let traits = if type_decl.def.copy_hint(&src_context) {
            // Derive `Copy` if we can statically infer the definition to be compatible with `Copy`
            // TODO - it might be possible to track which LocalDef items have already been marked Copy, but even that isn't perfect if the def follows its first reference
            TraitSet::DebugCopy
        } else {
            TraitSet::DebugClone
        };
        let it = RustItem::pub_decl_with_traits(
            RustDecl::TypeDef(name.clone(), type_decl.clone()),
            traits,
        );
        let comments = {
            let mut tmp = Vec::new();
            let sz_comment = format!(
                "expected size: {}",
                rust_ast::analysis::MemSize::size_hint(type_decl, &src_context)
            );
            tmp.push(sz_comment);
            let outcome = HeapOptimize::heap_hint(type_decl, HEAP_STRATEGY, &src_context);
            if !outcome.0.is_noop() {
                let heap_comment = format!("heap outcome ({HEAP_STRATEGY:?}): {outcome:?}");
                tmp.push(heap_comment);
            }
            let trait_comment = match catalog.get(*ix) {
                None => unreachable!("missing key in catalog: {ix}"),
                Some(dec_ixs) => match dec_ixs.len() {
                    0 => format!("trait-orphaned: no decoder functions provided"),
                    1 => {
                        // TODO - decide on a better scheme but this should work for testing purposes
                        items.extend(RustItem::from_decls(RustDecl::trait_blocks(
                            model::traits::object_api::CommonObject::generate_impls(
                                Box::new(RustType::Atom(AtomType::TypeRef(LocalType::LocalDef(
                                    *ix,
                                    name.clone(),
                                    type_decl.lt_param().map(|lt| {
                                        Box::new(UseParams::from_lt(RustLt::Named(lt.clone())))
                                    }),
                                )))),
                                type_parse_info,
                            ),
                        )));
                        format!(
                            "trait-ready: unique decoder function (d#{})",
                            dec_ixs.as_ref()[0]
                        )
                    }
                    n => format!(
                        "trait-unready: multiple ({n}) decoders exist (d#{:?})",
                        dec_ixs
                    ),
                },
            };
            tmp.push(trait_comment);
            if let Some(format_ref) = elaborator.codegen.fixed_format_defs.get(*ix) {
                let decls = model::traits::impl_standalone_read_unchecked(
                    Box::new(RustType::Atom(AtomType::TypeRef(LocalType::LocalDef(
                        *ix,
                        name.clone(),
                        type_decl
                            .lt_param()
                            .map(|lt| Box::new(UseParams::from_lt(RustLt::Named(lt.clone())))),
                    )))),
                    fixed_format_info,
                );
                // `decls` may include impls for other types reached via a nested
                // `SpineElem::Indirect` (see `ReadUnchecked::generate_impls_for`); dedupe by the
                // `defined_types` index each impl is `on_type`'d for, since the same dependency
                // may be reached from more than one array (directly, or through more than one
                // `Record` field) across separate iterations of this loop.
                let mut n_emitted = 0usize;
                for decl in decls {
                    let target_ix = match &decl {
                        RustDecl::TraitImpl(imp) => imp.on_type.as_decl_index(),
                        _ => None,
                    };
                    if target_ix.is_none_or(|t_ix| read_unchecked_emitted.insert(t_ix)) {
                        items.push(RustItem::from_decl(decl));
                        n_emitted += 1;
                    }
                }
                tmp.push(format!(
                    "fixed-format: emits {n_emitted} `ReadUnchecked` impl(s) (format level {})",
                    format_ref.get_level()
                ));
            }
            tmp
        };
        items.push(it.with_comment(comments));
    }
    // !SECTION

    // SECTION - decoder-function generation loop
    for (ix, ref mut decoder_fn) in sourcemap.decoder_skels.into_iter().enumerate() {
        decoder_fn.rebind(&table);
        if let Some(name) = &decoder_fn.adhoc_name {
            let replacement_name = Label::from(format!(
                "Decoder_{}",
                rust_ast::ident::sanitize_label(name, false)
            ));
            // If the ideal name already exists, prevent it from being reused
            if fn_renames.contains(&replacement_name) {
                let _ = decoder_fn.adhoc_name.take();
            } else {
                fn_renames.insert(replacement_name.clone());
                table.insert(decoder_fname(decoder_fn.ixlabel), replacement_name);
            }
        };
        let func = decoder_fn.to_ast(ProdCtxt::default());
        items.push(RustItem::from_decl(RustDecl::Function(func)).with_comment([format!("d#{ix}")]));
    }
    // !SECTION

    let mut content = RustProgram::from_iter(items);
    content.add_import(RustImport {
        path: vec!["doodle".into(), "prelude".into()],
        uses: RustImportItems::Wildcard,
    });
    // content.add_import(RustImport {
    //     path: vec!["doodle".into(), "alt".into(), "prelude".into()],
    //     uses: RustImportItems::Wildcard,
    // });
    content.add_import(RustImport {
        path: vec!["doodle".into()],
        uses: RustImportItems::Singleton(Label::Borrowed("try_sub")),
    });
    for attr_string in [
        "unused_imports",
        "non_camel_case_types",
        "non_snake_case",
        "dead_code",
        // `ReadUnchecked::read_unchecked` impls (see `model::traits::smallsorts`) call other
        // `unsafe fn`s (e.g. `U16Be::read_unchecked`) without wrapping each call in its own
        // `unsafe {}` block, relying on pre-2024-edition semantics where an `unsafe fn` body is
        // itself an implicit unsafe block -- same as `smallsorts` (edition 2021) itself does.
        "unsafe_op_in_unsafe_fn",
    ]
    .into_iter()
    {
        content.add_module_attr(ModuleAttr::Allow(AllowAttr::from(Label::from(attr_string))));
    }
    content.add_module_attr(ModuleAttr::RustFmtSkip);
    content.add_submodule(RustSubmodule::new("codegen_tests"));
    content.add_submodule(RustSubmodule::new_pub("api_helper"));
    content.rebind(&table);
    content.resolve(&src_context);
    content
}

#[derive(Clone, Debug)]
pub struct SourceMap<ExprT> {
    pub(crate) decoder_skels: Vec<DecoderFn<ExprT>>,
}

impl<TypeRep> SourceMap<TypeRep> {
    pub const fn new() -> SourceMap<TypeRep> {
        SourceMap {
            decoder_skels: Vec::new(),
        }
    }
}

pub struct Generator<'a> {
    pub(crate) elaborator: Elaborator<'a>,
    pub(crate) sourcemap: SourceMap<GTExpr>,
}

impl<'a> Generator<'a> {
    pub fn compile(module: &'a FormatModule, top_format: &Format) -> Self {
        let tc = TypeChecker::infer_module(module, top_format)
            .unwrap_or_else(|err| panic!("Failed to infer module-wide type annotations: {err}"));
        let mut cgen = Self {
            elaborator: Elaborator::new(module, tc, CodeGen::new()),
            sourcemap: SourceMap::new(),
        };
        let elab = &mut cgen.elaborator;

        let (top, extra) = elab.elaborate_module(module, top_format);
        let prog =
            GTCompiler::compile_program(module, &top, &extra).expect("failed to compile program");
        for (ix, (dec_ext, t)) in prog.decoders.iter().enumerate() {
            let dec_fn = {
                let dec = dec_ext.get_dec();
                let args = dec_ext.get_args();
                let dec_gt = dec.get_type();
                let adhoc_name =
                    dec_gt.and_then(|t| t.try_as_adhoc().map(|(_, name, _)| name.clone()));
                let cl = elab.codegen.translate(dec);
                DecoderFn {
                    adhoc_name,
                    ixlabel: IxLabel::from(ix),
                    logic: cl,
                    extra_args: args.clone(),
                    ret_type: t.to_rust_type(),
                }
            };
            cgen.sourcemap.decoder_skels.push(dec_fn);
        }

        cgen
    }
}

type GTFormat = TypedFormat<GenType>;
type GTExpr = TypedExpr<GenType>;
type GTPattern = TypedPattern<GenType>;

type GTDynFormat = TypedDynFormat<GenType>;
type GTFixedReadKind = TypedFixedReadKind<GenType>;
