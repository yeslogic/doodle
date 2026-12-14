use super::*;

/// A string literal is printed raw with enough `#`s that its text cannot end it early (such
/// as a `FailWith` message containing `"#`), and with one `#` otherwise.
#[test]
fn str_lit_hashes_outnumber_quote_hash_runs() {
    let print = |s: &str| RustExpr::str_lit(s.to_owned()).to_fragment().to_string();
    assert_eq!(print("plain {x}"), r##"r#"plain {x}"#"##);
    assert_eq!(
        print("# not after a quote"),
        r##"r#"# not after a quote"#"##
    );
    assert_eq!(
        print(r##"expected "#" marker"##),
        r###"r##"expected "#" marker"##"###
    );
    assert_eq!(
        print(r###"a "## b "# c ""###),
        r####"r###"a "## b "# c ""###"####
    );
}

/// Built-in lifetimes must not shadow a named lifetime occurring later in the same type,
/// as only the latter needs to be declared by an enclosing type or function.
#[test]
fn lt_param_skips_builtin_lifetimes() {
    let view = RustType::ViewObject(lt("input"));
    let expect_input = |ty: RustType| {
        assert_eq!(
            ty.lt_param().map(|id| id.name().as_ref()),
            Some("input"),
            "{ty:?}"
        )
    };

    // `&'static View<'input>`
    expect_input(RustType::borrow_of(
        Some(RustLt::Static),
        Mut::Immutable,
        view.clone(),
    ));
    // `&'_ View<'input>`
    expect_input(RustType::borrow_of(
        Some(RustLt::Wild),
        Mut::Immutable,
        view.clone(),
    ));
    // `(View<'static>, View<'input>)`
    expect_input(RustType::AnonTuple(vec![
        RustType::ViewObject(RustLt::Static),
        view.clone(),
    ]));

    // `&'static View<'_>` has no declarable lifetime
    let none = RustType::borrow_of(
        Some(RustLt::Static),
        Mut::Immutable,
        RustType::ViewObject(RustLt::Wild),
    );
    assert!(none.lt_param().is_none());
}

fn expect_fragment(value: &impl ToFragment, expected: &str) {
    assert_eq!(&format!("{}", value.to_fragment()), expected)
}

fn expect_fragment_top(value: &impl ToFragmentExt, expected: &str) {
    assert_eq!(
        &format!("{}", value.to_fragment_precedence(Precedence::TOP)),
        expected
    )
}

fn pair_pattern() -> RustPattern {
    RustPattern::TupleLiteral(vec![
        RustPattern::CatchAll(Some(Label::from("a"))),
        RustPattern::CatchAll(Some(Label::from("b"))),
    ])
}

fn unreachable_stmt() -> Option<Box<RustStmt>> {
    Some(Box::new(RustStmt::Expr(
        RustExpr::macro_fn("unreachable").call_with([]),
    )))
}

#[test]
fn let_pattern_without_else() {
    let stmt = RustStmt::LetPattern(pair_pattern(), RustExpr::local("v"), None);
    expect_fragment(&stmt, "let (a, b) = v;");
}

#[test]
fn let_pattern_with_else() {
    let stmt = RustStmt::LetPattern(pair_pattern(), RustExpr::local("v"), unreachable_stmt());
    expect_fragment(&stmt, "let (a, b) = v else { unreachable!(); };");
}

#[test]
fn let_pattern_with_else_parenthesizes_block_value() {
    let value = RustExpr::BlockScope(
        vec![RustStmt::assign("t", RustExpr::local("v"))],
        Box::new(RustExpr::local("t")),
    );
    let stmt = RustStmt::LetPattern(pair_pattern(), value, unreachable_stmt());
    let rendered = format!("{}", stmt.to_fragment());
    assert!(
        rendered.starts_with("let (a, b) = ({")
            && rendered.ends_with("}) else { unreachable!(); };"),
        "block-valued let-else scrutinee not parenthesized: {rendered}"
    );
}

#[test]
fn sample_type() {
    let rt = RustType::vec_of(RustType::anon_tuple([
        RustType::imported("Label"),
        RustType::imported("TypeRef"),
    ]));
    expect_fragment(&rt, "Vec<(Label, TypeRef)>");
}

#[test]
fn sample_expr() {
    let re = RustExpr::local("this").call_method_with(
        "append",
        [RustExpr::BorrowMut(Box::new(RustExpr::local("other")))],
    );
    expect_fragment_top(&re, "this.append(&mut other)")
}

/// Prints the body of `fn f(x: <type of x after `selective_borrow`>)` after resolution, where `x`
/// is elaborated as having type `elaborated`.
fn print_resolved(elaborated: &RustType, body: impl FnOnce(RustExpr) -> Vec<RustStmt>) -> String {
    use resolve::{Resolvable, ResolveScope};

    let param = RustType::selective_borrow(None, Mut::Immutable, elaborated.clone());
    let owned_x = RustExpr::local("x").owned(elaborated.clone());
    let sig = FnSig::new(vec![("x".into(), param)], None);
    let mut f = RustFn::new("f", None, sig, body(owned_x));
    f.resolve(&ResolveScope::new(&analysis::SourceContext::from(&[][..])));
    f.to_fragment().to_string()
}

/// A `Vec<T>` parameter is passed as `&[T]`, which is copied rather than cloned.
#[test]
fn slice_param_is_not_cloned() {
    let vec_u8 = RustType::vec_of(PrimType::U8.into());
    let src = print_resolved(&vec_u8, |x| vec![RustStmt::assign("y", x)]);
    assert!(src.contains("x: &[u8]"), "{src}");
    assert!(src.contains("let y = x;"), "{src}");
}

/// Borrowed parameters other than slices still need to be cloned.
#[test]
fn borrowed_non_slice_param_is_cloned() {
    let opt_vec = CompType::Option(Box::new(RustType::vec_of(PrimType::U8.into()))).into();
    let src = print_resolved(&opt_vec, |x| vec![RustStmt::assign("y", x)]);
    assert!(src.contains("x: &Option<Vec<u8>>"), "{src}");
    assert!(src.contains("let y = x.clone();"), "{src}");
}

/// A local variable that shadows a slice parameter is an actual `Vec<T>`, and is cloned.
#[test]
fn shadowed_slice_param_is_cloned() {
    let vec_u8 = RustType::vec_of(PrimType::U8.into());

    // in later statements, but not in the binding itself
    let src = print_resolved(&vec_u8, |x| {
        vec![
            RustStmt::assign("x", RustExpr::local("g").call_with([x.clone()])),
            RustStmt::assign("y", x),
        ]
    });
    assert!(src.contains("let x = g(x);"), "{src}");
    assert!(src.contains("let y = x.clone();"), "{src}");

    // in the tail of a block, but not after it
    let src = print_resolved(&vec_u8, |x| {
        let bind = RustStmt::assign("x", RustExpr::local("g").call());
        vec![
            RustStmt::assign("y", RustExpr::BlockScope(vec![bind], Box::new(x.clone()))),
            RustStmt::assign("z", x),
        ]
    });
    assert!(src.contains("x.clone()\n}"), "{src}");
    assert!(src.contains("let z = x;"), "{src}");

    // in the body of a loop, but not in its iterator
    let src = print_resolved(&vec_u8, |x| {
        let body = vec![RustStmt::assign("y", x.clone())];
        vec![RustStmt::Expr(RustExpr::Control(Box::new(
            RustControl::ForIter("x".into(), Box::new(x), body),
        )))]
    });
    assert!(src.contains("for x in x {"), "{src}");
    assert!(src.contains("let y = x.clone();"), "{src}");

    // in the body of a closure
    let src = print_resolved(&vec_u8, |x| {
        let closure = RustClosure::new_transform("x", None, x);
        vec![RustStmt::assign("y", RustExpr::Closure(closure))]
    });
    assert!(src.contains("|x| x.clone()"), "{src}");

    // in a match-arm whose pattern binds it
    let src = print_resolved(&vec_u8, |x| {
        let arm = |lhs: &'static str, rhs: RustExpr| {
            (
                MatchCaseLHS::Pattern(RustPattern::CatchAll(Some(lhs.into()))),
                vec![RustStmt::Return(ReturnKind::Implicit, rhs)],
            )
        };
        let cases = vec![arm("x", x.clone()), arm("w", x.clone())];
        vec![RustStmt::Expr(RustExpr::Control(Box::new(
            RustControl::Match(Box::new(x), RustMatchBody::Irrefutable(cases)),
        )))]
    });
    assert!(src.contains("match x {"), "{src}");
    assert_eq!(src.matches("x.clone()").count(), 1, "{src}");
}
