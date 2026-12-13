//! Phase C1.1: structured generic-parameter metadata on AST and HIR declarations.
//!
//! These tests parse without type checking, so they exercise only the declaration metadata.

use fusion::ast::{
    GenericParameter, GenericParameterKind, GenericParameterOrigin, Program, Statement,
};
use fusion::hir::HirStatement;
use fusion::lexer::{BlockMode, Lexer};
use fusion::parser::Parser;
use fusion::span::Span;

fn parse(source: &str) -> Result<Program, String> {
    let tokens = Lexer::new(source, BlockMode::Unknown)
        .tokenize()
        .map_err(|error| format!("lexer: {}", error))?;
    Parser::new(tokens)
        .parse()
        .map_err(|error| format!("parser: {}", error))
}

fn names(metadata: &[GenericParameter]) -> Vec<&str> {
    metadata.iter().map(|parameter| parameter.name.as_str()).collect()
}

const CONTAINER: &str = "struct Container<T>:
    value: T

impl<T> Container<T>:
    fn map_to<U>(self: Container<T>, other: U) -> U:
        return other

enum Maybe<A, B>:
    Left(A)
    Right(B)

fn pick<X, Y>(a: X, b: Y) -> X:
    return a

main:
    print(1)
";

#[test]
fn struct_enum_and_function_parameters_carry_name_spans_and_indices() {
    let program = parse(CONTAINER).expect("source should parse");
    let mut seen = 0;
    for statement in &program.statements {
        match statement {
            Statement::Struct {
                generic_parameters,
                generic_parameter_metadata,
                ..
            } => {
                assert_eq!(generic_parameters, &vec!["T".to_string()]);
                assert_eq!(names(generic_parameter_metadata), vec!["T"]);
                seen += 1;
            }
            Statement::Enum {
                generic_parameters,
                generic_parameter_metadata,
                ..
            } => {
                assert_eq!(generic_parameters, &vec!["A".to_string(), "B".to_string()]);
                assert_eq!(names(generic_parameter_metadata), vec!["A", "B"]);
                assert_eq!(generic_parameter_metadata[0].index, 0);
                assert_eq!(generic_parameter_metadata[1].index, 1);
                assert!(generic_parameter_metadata
                    .iter()
                    .all(|parameter| parameter.kind == GenericParameterKind::Type
                        && parameter.origin == GenericParameterOrigin::Declared
                        && parameter.is_own()));
                // Spans point at the parameter names, in source order.
                let first = generic_parameter_metadata[0].span;
                let second = generic_parameter_metadata[1].span;
                assert!(first.start < second.start);
                assert!(!first.is_empty() && !second.is_empty());
                seen += 1;
            }
            Statement::Function {
                name,
                generic_parameters,
                generic_parameter_metadata,
                ..
            } if name == "pick" => {
                assert_eq!(generic_parameters, &vec!["X".to_string(), "Y".to_string()]);
                assert_eq!(names(generic_parameter_metadata), vec!["X", "Y"]);
                seen += 1;
            }
            _ => {}
        }
    }
    assert_eq!(seen, 3);
}

#[test]
fn impl_methods_distinguish_own_parameters_from_inherited_ones() {
    let program = parse(CONTAINER).expect("source should parse");
    let Some(Statement::Impl {
        generic_parameter_metadata: impl_metadata,
        methods,
        ..
    }) = program
        .statements
        .iter()
        .find(|statement| matches!(statement, Statement::Impl { .. }))
    else {
        panic!("expected an impl");
    };
    assert_eq!(names(impl_metadata), vec!["T"]);
    assert_eq!(impl_metadata[0].origin, GenericParameterOrigin::Declared);

    let Statement::Function {
        generic_parameters,
        generic_parameter_metadata,
        ..
    } = &methods[0]
    else {
        panic!("expected a method");
    };
    // Own parameter first, then the impl's parameter appended by the parser.
    assert_eq!(generic_parameters, &vec!["U".to_string(), "T".to_string()]);
    assert_eq!(names(generic_parameter_metadata), vec!["U", "T"]);
    assert_eq!(generic_parameter_metadata[0].origin, GenericParameterOrigin::Declared);
    assert_eq!(generic_parameter_metadata[1].origin, GenericParameterOrigin::ImplInherited);
    assert_eq!(generic_parameter_metadata[1].index, 1);
    assert_eq!(generic_parameter_metadata[1].span, impl_metadata[0].span);
}

#[test]
fn legacy_impl_targets_record_inferred_parameters() {
    let program = parse(
        "struct Boxed<Item>:\n    value: Item\n\nimpl Boxed<Item>:\n    fn get(self: Boxed<Item>) -> Item:\n        return self.value\n\nmain:\n    print(1)\n",
    )
    .expect("source should parse");
    let Some(Statement::Impl {
        generic_parameter_metadata,
        ..
    }) = program
        .statements
        .iter()
        .find(|statement| matches!(statement, Statement::Impl { .. }))
    else {
        panic!("expected an impl");
    };
    assert_eq!(names(generic_parameter_metadata), vec!["Item"]);
    assert_eq!(
        generic_parameter_metadata[0].origin,
        GenericParameterOrigin::ImplTargetInferred
    );
}

#[test]
fn duplicate_generic_parameters_are_rejected_for_every_declaration_kind() {
    for source in [
        "fn bad<T, T>(x: T) -> T:\n    return x\n\nmain:\n    print(1)\n",
        "struct Bad<A, A>:\n    first: A\n\nmain:\n    print(1)\n",
        "enum Bad<A, A>:\n    One(A)\n\nmain:\n    print(1)\n",
    ] {
        let error = parse(source).expect_err("duplicate parameters must be rejected");
        assert!(
            error.contains("Duplicate type parameter"),
            "unexpected diagnostic: {error}"
        );
    }
}

#[test]
fn hir_lowering_preserves_metadata_for_every_declaration_kind() {
    let program = parse(CONTAINER).expect("source should parse");
    let hir = fusion::hir_lower::HirLowerer::new()
        .lower_program(&program)
        .expect("HIR lowering should succeed");

    let mut seen = 0;
    for statement in &hir.statements {
        match statement {
            HirStatement::Struct {
                generic_parameters,
                generic_parameter_metadata,
                ..
            }
            | HirStatement::Enum {
                generic_parameters,
                generic_parameter_metadata,
                ..
            } => {
                assert_eq!(generic_parameters.len(), generic_parameter_metadata.len());
                for (index, (name, parameter)) in generic_parameters
                    .iter()
                    .zip(generic_parameter_metadata)
                    .enumerate()
                {
                    assert_eq!(name, &parameter.name);
                    assert_eq!(parameter.index, index);
                }
                seen += 1;
            }
            HirStatement::Impl {
                generic_parameter_metadata,
                methods,
                ..
            } => {
                assert_eq!(names(generic_parameter_metadata), vec!["T"]);
                let method = &methods[0];
                assert_eq!(names(&method.generic_parameter_metadata), vec!["U", "T"]);
                assert_eq!(
                    method.generic_parameter_metadata[1].origin,
                    GenericParameterOrigin::ImplInherited
                );
                seen += 1;
            }
            HirStatement::Function(function) if function.name == "pick" => {
                assert_eq!(names(&function.generic_parameter_metadata), vec!["X", "Y"]);
                seen += 1;
            }
            _ => {}
        }
    }
    assert_eq!(seen, 4);
}

#[test]
fn from_names_repairs_missing_or_stale_metadata() {
    let fallback = Span::new(100, 120);
    let names = vec!["A".to_string(), "B".to_string()];

    // No recorded metadata: every parameter is synthesised at the fallback span.
    let synthesised = GenericParameter::from_names(&names, &[], fallback);
    assert_eq!(synthesised.len(), 2);
    assert!(synthesised
        .iter()
        .all(|parameter| parameter.origin == GenericParameterOrigin::Declared
            && parameter.span == fallback));

    // Stale metadata (wrong index, missing entry, extra entry) is re-synchronised by name.
    let recorded = vec![
        GenericParameter::type_parameter("B", 7, GenericParameterOrigin::ImplInherited, Span::new(5, 6)),
        GenericParameter::type_parameter("Gone", 0, GenericParameterOrigin::Declared, Span::new(1, 2)),
    ];
    let repaired = GenericParameter::from_names(&names, &recorded, fallback);
    assert_eq!(names_of(&repaired), vec!["A", "B"]);
    assert_eq!(repaired[0].origin, GenericParameterOrigin::Declared);
    assert_eq!(repaired[0].span, fallback);
    assert_eq!(repaired[1].origin, GenericParameterOrigin::ImplInherited);
    assert_eq!(repaired[1].span, Span::new(5, 6));
    assert_eq!(repaired[1].index, 1);
}

fn names_of(metadata: &[GenericParameter]) -> Vec<&str> {
    names(metadata)
}

#[test]
fn own_names_use_origin_and_fall_back_to_name_subtraction() {
    let names = vec!["U".to_string(), "T".to_string()];
    let impl_names = vec!["T".to_string()];

    // Recorded metadata decides: `T` is impl-inherited, `U` is the method's own.
    let program = parse(CONTAINER).expect("source should parse");
    let Some(Statement::Impl { methods, .. }) = program
        .statements
        .iter()
        .find(|statement| matches!(statement, Statement::Impl { .. }))
    else {
        panic!("expected an impl");
    };
    let Statement::Function {
        generic_parameters,
        generic_parameter_metadata,
        ..
    } = &methods[0]
    else {
        panic!("expected a method");
    };
    assert_eq!(
        GenericParameter::own_names(generic_parameters, generic_parameter_metadata, &impl_names),
        vec!["U".to_string()]
    );

    // No metadata (synthesised declaration): subtract the impl's names, as before.
    assert_eq!(
        GenericParameter::own_names(&names, &[], &impl_names),
        vec!["U".to_string()]
    );

    // A free function has no impl names, so every parameter is its own.
    assert_eq!(
        GenericParameter::own_names(&names, &[], &[]),
        names
    );
}
