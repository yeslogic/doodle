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
