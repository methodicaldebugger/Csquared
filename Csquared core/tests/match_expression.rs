//! `match` as an expression: `let x = match v:` / `return match v:`.

fn run(source: &str) -> Vec<String> {
    let program = fusion::compile_source(source).expect("program should compile");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    interpreter.output().to_vec()
}

#[test]
fn match_expression_with_literal_and_wildcard_arms() {
    let output = run(
        "fn name(n: num) -> string:
    let word = match n:
        1 => \"one\"
        2 => \"two\"
        _ => \"many\"
    return word

main:
    print(name(1))
    print(name(2))
    print(name(9))
",
    );
    assert_eq!(output, vec!["one", "two", "many"]);
}

#[test]
fn match_expression_can_be_returned_and_binds_enum_payloads() {
    let output = run(
        "enum Shape:
    Circle(num)
    Square(num)
    Empty

fn area(shape: Shape) -> num:
    return match shape:
        Shape::Circle(r) => r * 3
        Shape::Square(w) => w * w
        Shape::Empty => 0

main:
    print(area(Shape::Circle(2)))
    print(area(Shape::Square(3)))
    print(area(Shape::Empty))
",
    );
    assert_eq!(output, vec!["6", "9", "0"]);
}

#[test]
fn match_expression_on_options_with_guards() {
    let output = run(
        "fn size(o: Option<num>) -> string:
    return match o:
        Some(x) if x > 5 => \"big\"
        Some(x) => \"small\"
        None => \"none\"

main:
    print(size(Some(9)))
    print(size(Some(1)))
    print(size(None))
",
    );
    assert_eq!(output, vec!["big", "small", "none"]);
}

#[test]
fn match_expression_in_an_assignment() {
    let output = run(
        "main:
    let n = 2
    let doubled = 0
    doubled = match n:
        2 => 20
        _ => 0
    print(doubled)
",
    );
    assert_eq!(output, vec!["20"]);
}

#[test]
fn only_the_chosen_arm_is_evaluated() {
    let output = run(
        "fn note(label: string) -> num:
    print(label)
    return 1

fn pick(n: num) -> num:
    return match n:
        1 => note(\"one\")
        _ => note(\"other\")

main:
    print(pick(1))
",
    );
    assert_eq!(output, vec!["one", "1"]);
}

#[test]
fn match_expressions_can_be_nested() {
    let output = run(
        "fn nested(a: num, b: num) -> string:
    return match a:
        1 => match b:
            1 => \"one-one\"
            _ => \"one-other\"
        _ => \"other\"

main:
    print(nested(1, 1))
    print(nested(1, 2))
    print(nested(2, 1))
",
    );
    assert_eq!(output, vec!["one-one", "one-other", "other"]);
}

#[test]
fn arm_values_can_use_the_question_mark() {
    let output = run(
        "fn parse(text: string) -> Result<num, string>:
    if text == \"bad\":
        return Err(\"bad input\")
    return Ok(7)

fn choose(n: num, text: string) -> Result<num, string>:
    let value = match n:
        1 => parse(text)?
        _ => 0
    return Ok(value + 1)

main:
    print(choose(1, \"x\").unwrap())
    print(choose(1, \"bad\").unwrap_err())
    print(choose(2, \"bad\").unwrap())
",
    );
    assert_eq!(output, vec!["8", "bad input", "1"]);
}

#[test]
fn brace_style_match_expressions() {
    let output = run(
        "fn pick(n: num) -> num {
    return match n { 1 => 10, 2 => 20, _ => 0 }
}

main {
    print(pick(2))
    print(pick(5))
}
",
    );
    assert_eq!(output, vec!["20", "0"]);
}

#[test]
fn non_exhaustive_match_expressions_are_rejected() {
    let source = "enum Shape:
    Circle(num)
    Square(num)

fn area(shape: Shape) -> num:
    return match shape:
        Shape::Circle(r) => r

main:
    print(1)
";
    assert!(fusion::compile_source(source).is_err());
}

#[test]
fn match_expression_in_a_conditional_operand_is_rejected() {
    let error = fusion::compile_source(
        "fn bad(flag: bool) -> bool {
    return flag && match flag { true => true, _ => false }
}

main {
    print(1)
}
",
    )
    .expect_err("a match expression in the right operand of && cannot be hoisted");
    assert!(error.contains("match expression"), "{error}");
}

// ------------------------------------------------------------- typed results

#[test]
fn a_match_expression_has_the_type_of_its_arms() {
    // The result is a number, so it satisfies a `num` declaration...
    let output = run(
        "fn size(n: num) -> num:
    let value: num = match n:
        1 => 10
        _ => 20
    return value

main:
    print(size(1))
    print(size(2))
",
    );
    assert_eq!(output, vec!["10", "20"]);

    // ...and a string result does not.
    let error = fusion::compile_source(
        "fn bad(n: num) -> num:
    let value: num = match n:
        1 => \"one\"
        _ => \"many\"
    return value

main:
    print(1)
",
    )
    .expect_err("a string result cannot initialise a num");
    assert!(error.to_lowercase().contains("mismatch") || error.contains("string"), "{error}");
}

#[test]
fn arms_with_different_types_are_rejected() {
    let error = fusion::compile_source(
        "fn bad(n: num) -> string:
    let value = match n:
        1 => \"one\"
        _ => 2
    return \"x\"

main:
    print(1)
",
    )
    .expect_err("arms of different types must be rejected");
    assert!(error.contains("arms of a match expression"), "{error}");
}

#[test]
fn unknown_and_optional_arm_types_unify() {
    let output = run(
        "fn pick(n: num) -> Option<num>:
    let result: Option<num> = match n:
        1 => Some(5)
        _ => None
    return result

fn parse(text: string) -> Result<num, string>:
    return Ok(7)

fn load(n: num) -> Result<num, string>:
    let value: num = match n:
        1 => parse(\"x\")?
        _ => 0
    return Ok(value)

main:
    print(pick(1).unwrap())
    print(pick(2).is_none())
    print(load(1).unwrap())
    print(load(2).unwrap())
",
    );
    assert_eq!(output, vec!["5", "true", "7", "0"]);
}

#[test]
fn the_result_type_flows_into_later_checks() {
    // `word` is a string, so a numeric operation on it is now caught.
    let error = fusion::compile_source(
        "fn bad(n: num) -> num:
    let word = match n:
        1 => \"one\"
        _ => \"two\"
    return word * 2

main:
    print(1)
",
    )
    .expect_err("a string cannot be multiplied");
    assert!(!error.is_empty());
}
