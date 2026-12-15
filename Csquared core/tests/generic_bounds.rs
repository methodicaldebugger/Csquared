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
fn generic_trait_bound_arguments_are_preserved_as_type_expressions() {
    let program = parse(
        "fn consume<T: Iterator<Option<Item>> + Convert<string>>(value: T) -> T:\n    return value\n\nmain:\n    print(1)\n",
    )
    .expect("generic trait bounds should parse");
    let metadata = function_metadata(&program, "consume");
    assert_eq!(metadata[0].bounds.len(), 2);
    assert_eq!(metadata[0].bounds[0].trait_name, "Iterator");
    assert_eq!(
        metadata[0].bounds[0].arguments,
        vec![fusion::type_expr::TypeExpr::generic(
            "Option",
            vec![fusion::type_expr::TypeExpr::named("Item")]
        )]
    );
    assert_eq!(metadata[0].bounds[1].trait_name, "Convert");
    assert_eq!(
        metadata[0].bounds[1].arguments,
        vec![fusion::type_expr::TypeExpr::named("string")]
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
fn generic_trait_declaration_parameters_are_preserved_in_ast_and_hir() {
    let program = parse(
        "trait Convert<T, U: Printable>:\n    fn convert(value: T) -> U\n\nmain:\n    print(1)\n",
    )
    .expect("generic trait declaration should parse");

    let (trait_parameters, trait_metadata) = program
        .statements
        .iter()
        .find_map(|statement| match statement {
            Statement::Trait {
                name,
                generic_parameters,
                generic_parameter_metadata,
                ..
            } if name == "Convert" => Some((generic_parameters, generic_parameter_metadata)),
            _ => None,
        })
        .expect("Convert trait should be present");

    assert_eq!(trait_parameters, &vec!["T".to_string(), "U".to_string()]);
    assert_eq!(trait_metadata.len(), 2);
    assert_eq!(trait_metadata[0].index, 0);
    assert_eq!(trait_metadata[1].index, 1);
    assert_eq!(bound_names(&trait_metadata[1]), vec!["Printable"]);

    let hir = fusion::hir_lower::HirLowerer::new()
        .lower_program(&program)
        .expect("HIR lowering should preserve generic trait metadata");
    let lowered = hir
        .statements
        .iter()
        .find_map(|statement| match statement {
            HirStatement::Trait {
                name,
                generic_parameters,
                generic_parameter_metadata,
                ..
            } if name == "Convert" => Some((generic_parameters, generic_parameter_metadata)),
            _ => None,
        })
        .expect("Convert trait should be present in HIR");
    assert_eq!(lowered.0, trait_parameters);
    assert_eq!(lowered.1, trait_metadata);
}

#[test]
fn duplicate_generic_trait_parameters_are_rejected() {
    let error = parse(
        "trait Convert<T, T>:\n    fn convert(value: T) -> T\n\nmain:\n    print(1)\n",
    )
    .expect_err("duplicate trait type parameters must be rejected");
    assert!(
        error.contains("Duplicate type parameter 'T'"),
        "unexpected diagnostic: {error}"
    );
}


#[test]
fn generic_trait_impl_arguments_are_preserved_in_ast_and_hir() {
    let source = "trait Convert<T>:\n    fn convert(self: Self, value: T) -> T\n\n\
                 struct Boxed:\n    value: string\n\n\
                 impl<T> Convert<Option<T>> for Boxed:\n    fn convert(self: Boxed, value: Option<T>) -> Option<T>:\n        return value\n\n\
                 main:\n    print(1)\n";
    let program = parse(source).expect("generic trait impl header should parse");

    let implementation = program.statements.iter().find_map(|statement| match statement {
        Statement::Impl {
            trait_name: Some(name),
            trait_arguments,
            generic_parameters,
            ..
        } if name == "Convert" => Some((trait_arguments, generic_parameters)),
        _ => None,
    }).expect("expected Convert implementation");

    assert_eq!(implementation.1, &vec!["T".to_string()]);
    assert_eq!(implementation.0.len(), 1);
    assert_eq!(implementation.0[0].to_string(), "Option<T>");

    let hir = fusion::hir_lower::HirLowerer::new()
        .lower_program(&program)
        .expect("HIR lowering should preserve generic trait arguments");
    let hir_impl = hir.statements.iter().find_map(|statement| match statement {
        HirStatement::Impl {
            trait_name: Some(name),
            trait_arguments,
            ..
        } if name == "Convert" => Some(trait_arguments),
        _ => None,
    }).expect("expected lowered Convert implementation");
    assert_eq!(hir_impl.len(), 1);
    assert_eq!(hir_impl[0].as_type_expr().to_string(), "Option<T>");
}

#[test]
fn generic_trait_impl_checks_trait_argument_arity() {
    let program = parse(
        "trait Convert<T>:\n    fn convert(value: T) -> T\n\n\
         struct Boxed:\n    value: string\n\n\
         impl Convert for Boxed:\n    fn convert(value: string) -> string:\n        return value\n\n\
         main:\n    print(1)\n",
    )
    .expect("the incomplete trait application is syntactically valid");
    let error = fusion::type_checker::TypeChecker::new()
        .check(&program)
        .expect_err("a generic trait implementation must supply its type arguments");
    assert!(
        error.to_string().contains("expects 1 type argument(s), but implementation supplies 0"),
        "unexpected diagnostic: {error}"
    );
}

#[test]
fn generic_trait_impl_parameter_may_be_used_in_trait_arguments() {
    let program = parse(
        "trait Convert<T>:\n    fn convert(value: T) -> T\n\n\
         struct Boxed:\n    value: string\n\n\
         impl<T> Convert<T> for Boxed:\n    fn convert(value: T) -> T:\n        return value\n\n\
         main:\n    print(1)\n",
    )
    .expect("generic trait implementation should parse");
    fusion::type_checker::TypeChecker::new()
        .check(&program)
        .expect("an impl parameter used in the trait arguments should be accepted");
}

#[test]
fn generic_trait_impls_with_overlapping_argument_patterns_are_rejected() {
    let program = parse(
        "trait Convert<T>:\n    fn convert(value: T) -> T\n\n\
         struct Boxed:\n    value: string\n\n\
         impl<U> Convert<U> for Boxed:\n    fn convert(value: U) -> U:\n        return value\n\n\
         impl Convert<string> for Boxed:\n    fn convert(value: string) -> string:\n        return value\n\n\
         main:\n    print(1)\n",
    )
    .expect("overlapping implementations should parse before semantic validation");
    let error = fusion::type_checker::TypeChecker::new()
        .check(&program)
        .expect_err("a blanket trait implementation overlaps a concrete application");
    assert!(
        error.to_string().contains("Overlapping implementations of trait 'Convert'"),
        "unexpected diagnostic: {error}"
    );
}

#[test]
fn generic_trait_impl_substitutes_trait_argument_into_method_parameters() {
    let program = parse(
        "trait Convert<T>:\n    fn convert(value: T) -> T\n\n\
         struct Boxed:\n    value: string\n\n\
         impl Convert<string> for Boxed:\n    fn convert(value: string) -> string:\n        return value\n\n\
         main:\n    print(1)\n",
    )
    .expect("generic trait implementation should parse");
    fusion::type_checker::TypeChecker::new()
        .check(&program)
        .expect("trait type parameter should substitute into the implementation signature");
}

#[test]
fn generic_trait_impl_rejects_mismatched_method_parameter_after_substitution() {
    let program = parse(
        "trait Convert<T>:\n    fn convert(value: T) -> T\n\n\
         struct Boxed:\n    value: string\n\n\
         impl Convert<string> for Boxed:\n    fn convert(value: num) -> string:\n        return \"wrong\"\n\n\
         main:\n    print(1)\n",
    )
    .expect("generic trait implementation should parse");
    let error = fusion::type_checker::TypeChecker::new()
        .check(&program)
        .expect_err("implementation parameter must match the substituted trait signature");
    assert!(
        error.to_string().contains("after generic substitution"),
        "unexpected diagnostic: {error}"
    );
}

#[test]
fn generic_trait_impl_rejects_mismatched_return_after_substitution() {
    let program = parse(
        "trait Convert<T>:\n    fn convert(value: T) -> T\n\n\
         struct Boxed:\n    value: string\n\n\
         impl Convert<string> for Boxed:\n    fn convert(value: string) -> num:\n        return 1\n\n\
         main:\n    print(1)\n",
    )
    .expect("generic trait implementation should parse");
    let error = fusion::type_checker::TypeChecker::new()
        .check(&program)
        .expect_err("implementation return must match the substituted trait signature");
    assert!(
        error.to_string().contains("after generic substitution"),
        "unexpected diagnostic: {error}"
    );
}


#[test]
fn generic_trait_bound_checks_argument_arity() {
    let program = parse(
        "trait Convert<T>:\n    fn convert(value: T) -> T\n\n\
         fn consume<U: Convert>(value: U) -> num:\n    return 1\n\n\
         main:\n    print(1)\n",
    )
    .expect("the generic bound syntax should parse");
    let error = fusion::type_checker::TypeChecker::new()
        .check(&program)
        .expect_err("a generic trait bound must supply the declared trait arguments");
    assert!(
        error.to_string().contains("Trait 'Convert' expects 1 generic argument(s)"),
        "unexpected diagnostic: {error}"
    );
}

#[test]
fn generic_trait_bound_accepts_correct_argument_arity() {
    let program = parse(
        "trait Convert<T>:\n    fn convert(value: T) -> T\n\n\
         fn consume<U: Convert<string>>(value: U) -> num:\n    return 1\n\n\
         main:\n    print(1)\n",
    )
    .expect("the generic bound syntax should parse");
    fusion::type_checker::TypeChecker::new()
        .check(&program)
        .expect("a bound with the declared trait argument count should type-check");
}
