//! Phase C1.2a: trait bounds and `where` clauses are parsed into generic-parameter metadata.
//! Bounds are recorded only; resolving and enforcing them is a later step.

use fusion::ast::{GenericParameter, GenericParameterOrigin, Program, Statement};
use fusion::hir::HirStatement;
use fusion::lexer::{BlockMode, Lexer};
use fusion::parser::Parser;

fn parse(source: &str) -> Result<Program, String> {
    let tokens = Lexer::new(source, BlockMode::Unknown)
        .tokenize()
        .map_err(|error| format!("lexer: {}", error))?;
    Parser::new(tokens)
        .parse()
        .map_err(|error| format!("parser: {}", error))
}

fn bound_names(parameter: &GenericParameter) -> Vec<&str> {
    parameter
        .bounds
        .iter()
        .map(|bound| bound.trait_name.as_str())
        .collect()
}

fn function_metadata<'a>(program: &'a Program, wanted: &str) -> &'a [GenericParameter] {
    for statement in &program.statements {
        if let Statement::Function {
            name,
            generic_parameter_metadata,
            ..
        } = statement
        {
            if name == wanted {
                return generic_parameter_metadata;
            }
        }
    }
    panic!("function '{wanted}' not found");
}

#[test]
fn inline_bounds_are_recorded_in_order() {
    let program = parse(
        "fn show<T: Printable, U: Printable + Cloneable, V>(a: T, b: U, c: V) -> T:\n    return a\n\nmain:\n    print(1)\n",
    )
    .expect("source should parse");
    let metadata = function_metadata(&program, "show");
    assert_eq!(bound_names(&metadata[0]), vec!["Printable"]);
    assert_eq!(bound_names(&metadata[1]), vec!["Printable", "Cloneable"]);
    assert!(metadata[2].bounds.is_empty());
}

#[test]
fn where_clauses_add_bounds_without_duplicates() {
    let program = parse(
        "fn both<A: Printable, B>(a: A, b: B) -> A where A: Printable + Cloneable, B: Printable:\n    return a\n\nmain:\n    print(1)\n",
    )
    .expect("source should parse");
    let metadata = function_metadata(&program, "both");
    assert_eq!(bound_names(&metadata[0]), vec!["Printable", "Cloneable"]);
    assert_eq!(bound_names(&metadata[1]), vec!["Printable"]);
}

#[test]
fn struct_enum_and_impl_accept_bounds_and_where_clauses() {
    let program = parse(
        "struct Holder<T: Printable>:\n    value: T\n\n\
         struct Pair<A, B> where A: Printable, B: Cloneable:\n    first: A\n    second: B\n\n\
         enum Choice<L, R> where L: Printable:\n    Left(L)\n    Right(R)\n\n\
         impl<T> Holder<T> where T: Printable:\n    fn get(self: Holder<T>) -> T:\n        return self.value\n\n\
         main:\n    print(1)\n",
    )
    .expect("source should parse");

    let mut seen = 0;
    for statement in &program.statements {
        match statement {
            Statement::Struct {
                name,
                generic_parameter_metadata,
                ..
            } if name == "Holder" => {
                assert_eq!(bound_names(&generic_parameter_metadata[0]), vec!["Printable"]);
                seen += 1;
            }
            Statement::Struct {
                name,
                generic_parameter_metadata,
                ..
            } if name == "Pair" => {
                assert_eq!(bound_names(&generic_parameter_metadata[0]), vec!["Printable"]);
                assert_eq!(bound_names(&generic_parameter_metadata[1]), vec!["Cloneable"]);
                seen += 1;
            }
            Statement::Enum {
                generic_parameter_metadata,
                ..
            } => {
                assert_eq!(bound_names(&generic_parameter_metadata[0]), vec!["Printable"]);
                assert!(generic_parameter_metadata[1].bounds.is_empty());
                seen += 1;
            }
            Statement::Impl {
                generic_parameter_metadata,
                methods,
                ..
            } => {
                assert_eq!(bound_names(&generic_parameter_metadata[0]), vec!["Printable"]);
                // The method's inherited copy of `T` carries the impl's bound.
                let Statement::Function {
                    generic_parameter_metadata: method_metadata,
                    ..
                } = &methods[0]
                else {
                    panic!("expected a method");
                };
                assert_eq!(method_metadata[0].origin, GenericParameterOrigin::ImplInherited);
                assert_eq!(bound_names(&method_metadata[0]), vec!["Printable"]);
                seen += 1;
            }
            _ => {}
        }
    }
    assert_eq!(seen, 4);
}

#[test]
fn brace_style_where_clause_parses() {
    let program = parse(
        "fn keep<T>(value: T) -> T where T: Printable {\n    return value\n}\n\nmain {\n    print(1)\n}\n",
    )
    .expect("source should parse");
    assert_eq!(
        bound_names(&function_metadata(&program, "keep")[0]),
        vec!["Printable"]
    );
}

#[test]
fn where_clause_must_name_a_declared_parameter() {
    let error = parse(
        "fn bad<T>(value: T) -> T where U: Printable:\n    return value\n\nmain:\n    print(1)\n",
    )
    .expect_err("unknown parameter must be rejected");
    assert!(
        error.contains("unknown type parameter 'U'"),
        "unexpected diagnostic: {error}"
    );
}

#[test]
fn generic_trait_bounds_are_rejected_for_now() {
    let error = parse("fn bad<T: Iterator<Item>>(value: T) -> T:\n    return value\n\nmain:\n    print(1)\n")
        .expect_err("generic bounds are not supported yet");
    assert!(
        error.contains("Generic trait bounds are not supported yet"),
        "unexpected diagnostic: {error}"
    );
}

#[test]
fn hir_lowering_preserves_bounds() {
    let program = parse(
        "fn show<T: Printable + Cloneable>(value: T) -> T:\n    return value\n\nmain:\n    print(1)\n",
    )
    .expect("source should parse");
    let hir = fusion::hir_lower::HirLowerer::new()
        .lower_program(&program)
        .expect("HIR lowering should succeed");
    let mut found = false;
    for statement in &hir.statements {
        if let HirStatement::Function(function) = statement {
            if function.name == "show" {
                assert_eq!(
                    bound_names(&function.generic_parameter_metadata[0]),
                    vec!["Printable", "Cloneable"]
                );
                found = true;
            }
        }
    }
    assert!(found);
}

#[test]
fn programs_without_bounds_are_unaffected() {
    let program = parse("fn id<T>(value: T) -> T:\n    return value\n\nmain:\n    print(id(7))\n")
        .expect("source should parse");
    assert!(function_metadata(&program, "id")[0].bounds.is_empty());
}


#[test]
fn bounded_generic_body_can_call_a_bound_trait_method() {
    let program = parse(
        "trait Printable:\n    fn show() -> num\n\n\
         struct Thing:\n    value: num\n\n\
         impl Printable for Thing:\n    fn show() -> num:\n        return 1\n\n\
         fn render<T: Printable>(value: T) -> num:\n    return value.show()\n\n\
         main:\n    let thing = Thing { value: 1 }\n    print(render<Thing>(thing))\n",
    )
    .expect("bounded generic source should parse");
    fusion::type_checker::TypeChecker::new()
        .check(&program)
        .expect("a trait method declared by T's bound should be callable on T");
}

#[test]
fn standalone_compilation_enforces_generic_struct_bounds() {
    let source = "trait Printable:\n    fn show() -> num\n\nstruct Boxed<T: Printable>:\n    item: T\n\nstruct Plain:\n    value: num\n\nmain:\n    let plain = Plain { value: 3 }\n    let boxed = Boxed { item: plain }\n    print(1)\n";
    let error = fusion::compile_source(source).unwrap_err();
    assert!(
        error.contains("does not satisfy trait") && error.contains("Printable"),
        "unexpected diagnostic: {error}"
    );
}
