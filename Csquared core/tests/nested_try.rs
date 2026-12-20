//! `?` inside nested expressions, with evaluation order preserved.

fn run(source: &str) -> Vec<String> {
    let program = fusion::compile_source(source).expect("program should compile");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    interpreter.output().to_vec()
}

const PRELUDE: &str = "fn parse_num(text: string) -> Result<num, string>:
    if text == \"bad\":
        return Err(\"bad input\")
    return Ok(7)

fn note(label: string) -> num:
    print(label)
    return 1

";

fn with_prelude(body: &str) -> String {
    format!("{PRELUDE}{body}")
}

#[test]
fn question_mark_works_nested_in_binary_operators_and_arguments() {
    let output = run(&with_prelude(
        "fn sum(a: string, b: string) -> Result<num, string>:
    return Ok(parse_num(a)? + parse_num(b)?)

fn scaled(a: string) -> Result<num, string>:
    let doubled = parse_num(a)? * 2 + 1
    return Ok(doubled)

fn collect(a: string, b: string) -> Result<num, string>:
    let values = [parse_num(a)?, parse_num(b)?]
    return Ok(values.length())

main:
    print(sum(\"x\", \"y\").unwrap())
    print(sum(\"x\", \"bad\").unwrap_err())
    print(scaled(\"x\").unwrap())
    print(collect(\"x\", \"y\").unwrap())
    print(collect(\"bad\", \"y\").is_err())
",
    ));
    assert_eq!(output, vec!["14", "bad input", "15", "2", "true"]);
}

#[test]
fn evaluation_order_is_preserved_around_a_question_mark() {
    // `note(\"first\")` runs before the `?` operand, `note(\"last\")` after it, and the error
    // path never reaches `note(\"last\")`.
    let output = run(&with_prelude(
        "fn ordered(text: string) -> Result<num, string>:
    return Ok(note(\"first\") + parse_num(text)? + note(\"last\"))

main:
    print(ordered(\"x\").unwrap())
    print(ordered(\"bad\").is_err())
",
    ));
    assert_eq!(output, vec!["first", "last", "9", "first", "true"]);
}

#[test]
fn question_mark_works_in_if_conditions() {
    let output = run(&with_prelude(
        "fn classify(a: string) -> Result<string, string>:
    if parse_num(a)? == 7:
        return Ok(\"seven\")
    return Ok(\"other\")

main:
    print(classify(\"x\").unwrap())
    print(classify(\"bad\").is_err())
",
    ));
    assert_eq!(output, vec!["seven", "true"]);
}

#[test]
fn bare_question_mark_statements_still_propagate() {
    let output = run(&with_prelude(
        "fn only_check(a: string) -> Result<num, string>:
    parse_num(a)?
    return Ok(0)

main:
    print(only_check(\"x\").unwrap())
    print(only_check(\"bad\").unwrap_err())
",
    ));
    assert_eq!(output, vec!["0", "bad input"]);
}

#[test]
fn question_mark_stays_rejected_where_hoisting_would_change_behavior() {
    let loop_condition = fusion::compile_source(&with_prelude(
        "fn bad(a: string) -> Result<num, string>:
    while parse_num(a)? == 1:
        return Ok(1)
    return Ok(0)

main:
    print(1)
",
    ))
    .expect_err("`?` in a loop condition must be rejected");
    assert!(loop_condition.contains("cannot be used here"), "{loop_condition}");

    let short_circuit = fusion::compile_source(&with_prelude(
        "fn bad(flag: bool, a: string) -> Result<bool, string>:
    return Ok(flag || parse_num(a)? == 1)

main:
    print(1)
",
    ))
    .expect_err("`?` in the right operand of `||` must be rejected");
    assert!(short_circuit.contains("cannot be used here"), "{short_circuit}");
}
