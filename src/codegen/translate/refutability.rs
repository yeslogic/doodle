use crate::codegen::*;

#[derive(Clone, Copy, Debug, PartialOrd, PartialEq, Ord, Eq, Default)]
pub(crate) enum Refutability {
    Refutable,
    #[default]
    Indeterminate,
    Irrefutable,
}

impl Refutability {
    fn and(self, other: Self) -> Self {
        Ord::min(self, other)
    }

    fn or(self, other: Self) -> Self {
        Ord::max(self, other)
    }
}

/// Determines the 'refutability' of a set of match-branches `cases`,
/// when matching against a value of the given `head_type`.
///
/// If it is determined that the match-set is exhaustive over the given `head_type`, returns `Refutability::Irrefutable`.
/// This is typically the case when `cases` contains a wildcard or unconditional bindin-pattern, or when `head_type` has
/// a small enumerable set of possible shapes each of which are matched irrefutably.
///
/// If it is determined that at least one value of `head_type` satisfies no pattern-match, returns `Refutability::Refutable`.
///
/// If neither determination can be made before reaching prohibitive complexity limits, returns `Refutability::Indeterminate`.
///
/// # Notes
///
/// `cases` is typed as `&[(TypedPattern, A)]` to allow this function to be called over the original
/// list of branches in a match-construction, and the `A` values are left out of the analysis; the
/// overall branch-set may be formatted using `std::fmt::Debug` in certain edge-cases, hence the
/// requirement that `A` be `Debug`. Furthermore, to allow this function to recurse into itself
/// after modifying the pattern-set, `A` is also provisionally required to be `Clone`, though this
/// is not a hard requirement and merely exists to preserve identifying information for the aforementioned
/// debug-panics.
pub(crate) fn refutability_check<A: std::fmt::Debug + Clone>(
    head_type: &GenType,
    cases: &[(TypedPattern<GenType>, A)],
) -> Refutability {
    if contains_irrefutable_pattern(cases) {
        return Refutability::Irrefutable;
    }
    match head_type {
        GenType::Inline(rt) => match rt {
            RustType::Atom(at) => match at {
                AtomType::TypeRef(lt) => match lt {
                    LocalType::LocalDef(ix, lbl, _) => unreachable!(
                        "inline LocalDef ({ix}, {lbl}) cannot be resolved without external context, use GenType::Def instead"
                    ),
                    LocalType::External(t) => unreachable!(
                        "external type '{t}' cannot be resolved without further information"
                    ),
                },
                AtomType::Signed(pxt) => match pxt {
                    // NOTE[epic=embedded-num] - Int can't cover negative values yet, so these are all refutable
                    MachineSint::I8 | MachineSint::I16 | MachineSint::I32 | MachineSint::I64 => {
                        Refutability::Refutable
                    }
                },
                AtomType::Prim(pt) => match pt {
                    PrimType::Unit => {
                        if cases.is_empty() {
                            Refutability::Refutable
                        } else {
                            Refutability::Irrefutable
                        }
                    }
                    PrimType::Unsigned(uint_t) => {
                        let coverage =
                            util::IntCoverage::from_iter(cases.iter().map(|(pat, _)| pat));
                        if coverage.covers_all(0..=uint_t.upper_bound()) {
                            Refutability::Irrefutable
                        } else {
                            Refutability::Refutable
                        }
                    }
                    // we cannot exhaustively cover char values because they can only be matched one-at-a-time (unlike integers) and there are too many cases
                    PrimType::Char => Refutability::Indeterminate,
                    PrimType::Bool => {
                        // mask for inclusion with indices 0: false, 1: true
                        let mut cover_mask = [false, false];
                        for (pat, _) in cases {
                            match pat {
                                TypedPattern::Bool(b) => {
                                    let ix = if *b { 1 } else { 0 };
                                    cover_mask[ix] = true;
                                }
                                _ => {
                                    continue;
                                }
                            }
                        }
                        if cover_mask[0] && cover_mask[1] {
                            Refutability::Irrefutable
                        } else {
                            Refutability::Refutable
                        }
                    }
                    // any match on usize is only exhaustive with a catch-all, which we have precluded above
                    PrimType::Usize => Refutability::Refutable,
                },
                AtomType::Comp(ct) => match ct {
                    CompType::Vec(_) | CompType::RawSlice(_) => Refutability::Refutable, // Vec can have any length, so no match can be exhaustive without catchalls
                    CompType::RecBox(_t) => {
                        unreachable!("Box is not a sensible scrutinee for match-expressions");
                    }
                    CompType::PhantomData(..) => {
                        unreachable!("PhantomData is not a sensible scrutinee");
                        // Refutability::Irrefutable
                    }
                    CompType::Option(t) => {
                        let none_covered = cases
                            .iter()
                            .any(|(pat, _)| matches!(pat, TypedPattern::Option(_, None)));
                        if !none_covered {
                            return Refutability::Refutable;
                        }

                        let some_cases: Vec<(TypedPattern<GenType>, A)> = cases
                            .iter()
                            .filter_map(|(pat, rhs)| match pat {
                                TypedPattern::Option(_, Some(x)) => {
                                    Some(((**x).clone(), rhs.clone()))
                                }
                                _ => None,
                            })
                            .collect();
                        let rust_type = (**t).clone();
                        refutability_check(&GenType::Inline(rust_type), &some_cases)
                    }
                    CompType::Result(_, _) => {
                        unreachable!("unexpected result in pattern head-type")
                    }
                    CompType::Borrow(_, _, t) => {
                        refutability_check(&GenType::Inline((**t).clone()), cases)
                    }
                },
            },
            RustType::AnonTuple(ts) => {
                // we have already checked in contains_irrefutable_pattern that there is no (_x0, ..., _xN) pattern
                if ts.is_empty() && !cases.is_empty() {
                    Refutability::Irrefutable
                } else {
                    Refutability::Indeterminate
                }
            }
            RustType::Verbatim(_, _) => {
                unreachable!("verbatim types not expected in generated match-expressions")
            }
            RustType::ReadArray(..) => {
                unreachable!("ReadArray not expected in generated match-expressions")
            }
            RustType::ViewObject(..) => {
                unreachable!("ViewObject not expected in generated match-expressions")
            }
        },
        GenType::Def(_, def) => {
            match &def.def {
                RustTypeDef::Enum(vars) => {
                    // NOTE - we encounter badness when attempting to check full-variant coverage using subtyped partial unions
                    // NOTE - we can only check for every possible value being covered for every possible variant
                    let mut variant_coverage: StableMap<Label, Refutability, BTree> = vars
                        .iter()
                        .map(|x| (x.get_label().clone(), Refutability::Refutable))
                        .collect();
                    for (pat, _) in cases {
                        match pat {
                            TypedPattern::Variant(_, vname, inner_pat) => {
                                let entry = variant_coverage.entry(vname.clone());

                                if is_pattern_irrefutable(inner_pat) {
                                    entry.and_modify(|prior| {
                                        *prior = prior.or(Refutability::Irrefutable);
                                    });
                                } else {
                                    entry.and_modify(|prior| {
                                        *prior = prior.or(Refutability::Indeterminate);
                                    });
                                }
                            }
                            _ => {
                                continue;
                            }
                        }
                    }
                    variant_coverage
                        .values()
                        .cloned()
                        .reduce(Refutability::and)
                        .unwrap()
                }
                RustTypeDef::Struct(st) => {
                    unreachable!(
                        "there are no patterns that match simple structures in place: {st:?}, {cases:#?}"
                    );
                }
            }
        }
    }
}

/// Returns `true` if the given pattern is irrefutable, i.e. it is satisfied by every possible value of a given type
///
/// Determined inductively from a base-case of atomic irrefutable patterns `TypedPattern::Binding` and `TypedPattern::WildCard`;
/// a pattern whose head-normal form is invariant for its type is also irrefutable if every sub-pattern within its head-normal form
/// is irrefutale by this same token.
///
/// E.g. `(_, _, _)` is irrefutable because the tuple-shape is implicitly invariant for the type it matches, whereas `[_]` is easily refuted
/// by sequences of length not equal to one.
fn is_pattern_irrefutable(pat: &TypedPattern<GenType>) -> bool {
    match pat {
        TypedPattern::Binding(..) | TypedPattern::Wildcard(..) => true,
        TypedPattern::Tuple(_, elts) => elts.iter().all(is_pattern_irrefutable),
        TypedPattern::Seq(..) => false, // there is no exhaustive pattern-set for sequences as they can have any length...
        TypedPattern::Variant(gt, lab, inner) => {
            // a variant pattern is irrefutable if there are no other variants and the inner expression is also irrefutable
            is_pattern_irrefutable(inner)
                && (match gt {
                    GenType::Def(_, def) => match &def.def {
                        RustTypeDef::Enum(vars) => vars.len() == 1 && vars[0].get_label() == lab,
                        _ => unreachable!("variant pattern will never match struct-typed value"),
                    },
                    GenType::Inline(RustType::Atom(AtomType::TypeRef(LocalType::LocalDef(..)))) => {
                        false
                    } // we cannot identify mono-variants at this layer
                    _ => unreachable!("variant pattern cannot match non-LocalDef type"),
                })
        }
        TypedPattern::Int(
            GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::Unsigned(uint)))),
            Bounds { min: 0, max },
        ) => {
            // compared in `u64`, as registration's `bounds_cover_base` does: on a 32-bit target,
            // `u64::MAX as usize` would truncate to `u32::MAX`
            let type_max = match uint {
                MachineUint::U8 => u8::MAX as u64,
                MachineUint::U16 => u16::MAX as u64,
                MachineUint::U32 => u32::MAX as u64,
                MachineUint::U64 => u64::MAX,
            };
            max.is_none_or(|v| v as u64 == type_max)
        }
        _ => false, // all the other cases are prim-types that cover only one of N > 1 possible values
    }
}

/// Judges the refutability of the pattern of a `Destructure`, as [`is_pattern_irrefutable`] does,
/// except that a variant pattern over an inline `LocalDef` type, whose variant set is not
/// available at this layer, is `Indeterminate` rather than refutable.
pub(super) fn destructure_refutability(pat: &TypedPattern<GenType>) -> Refutability {
    match pat {
        TypedPattern::Binding(..) | TypedPattern::Wildcard(..) => Refutability::Irrefutable,
        TypedPattern::Tuple(_, elts) => elts
            .iter()
            .map(destructure_refutability)
            .fold(Refutability::Irrefutable, Refutability::and),
        TypedPattern::Variant(gt, lab, inner) => {
            let outer = match gt {
                GenType::Def(_, def) => match &def.def {
                    RustTypeDef::Enum(vars) if vars.len() == 1 && vars[0].get_label() == lab => {
                        Refutability::Irrefutable
                    }
                    _ => Refutability::Refutable,
                },
                GenType::Inline(RustType::Atom(AtomType::TypeRef(LocalType::LocalDef(..)))) => {
                    Refutability::Indeterminate
                }
                _ => Refutability::Refutable,
            };
            outer.and(destructure_refutability(inner))
        }
        other if is_pattern_irrefutable(other) => Refutability::Irrefutable,
        _ => Refutability::Refutable,
    }
}

/// Returns `true` if any pattern-lhs among the match-cases `head_cases` is irrefutable,
/// i.e. it cannot fail to match for any value.
///
/// Only true of
fn contains_irrefutable_pattern<A>(head_cases: &[(TypedPattern<GenType>, A)]) -> bool {
    for (pat, _) in head_cases {
        if is_pattern_irrefutable(pat) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod destructure_refutability_tests {
    use super::*;

    fn u8_type() -> GenType {
        GenType::Inline(RustType::Atom(AtomType::Prim(PrimType::Unsigned(
            MachineUint::U8,
        ))))
    }

    fn inline_local_def() -> GenType {
        GenType::Inline(RustType::Atom(AtomType::TypeRef(LocalType::LocalDef(
            0,
            Label::from("Foo"),
            None,
        ))))
    }

    #[test]
    fn tuple_of_bindings_is_irrefutable() {
        let pat = TypedPattern::Tuple(
            GenType::Inline(RustType::AnonTuple(vec![])),
            vec![
                TypedPattern::Binding(u8_type(), Label::from("x")),
                TypedPattern::Wildcard(u8_type()),
            ],
        );
        assert_eq!(destructure_refutability(&pat), Refutability::Irrefutable);
    }

    #[test]
    fn inline_local_def_variant_is_indeterminate() {
        let pat = TypedPattern::Variant(
            inline_local_def(),
            Label::from("A"),
            Box::new(TypedPattern::Binding(u8_type(), Label::from("x"))),
        );
        assert_eq!(destructure_refutability(&pat), Refutability::Indeterminate);
    }

    #[test]
    fn literal_under_inline_local_def_variant_is_refutable() {
        let pat = TypedPattern::Variant(
            inline_local_def(),
            Label::from("A"),
            Box::new(TypedPattern::U8(2)),
        );
        assert_eq!(destructure_refutability(&pat), Refutability::Refutable);
    }

    #[test]
    fn seq_is_refutable() {
        let pat = TypedPattern::Seq(
            u8_type(),
            vec![TypedPattern::Binding(u8_type(), Label::from("x"))],
        );
        assert_eq!(destructure_refutability(&pat), Refutability::Refutable);
    }
}
