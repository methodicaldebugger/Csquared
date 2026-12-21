//! `?` on Option values, and hash map indexing (`map[key]`, `map[key] = value`).

fn run(source: &str) -> Vec<String> {
    let program = fusion::compile_source(source).expect("program should compile");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    interpreter.output().to_vec()
}

fn panic_message(source: &str) -> String {
    let program = fusion::compile_source(source).expect("program should compile");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut interpreter = fusion::interpreter::Interpreter::new();
        interpreter.execute(&program);
    }));
    let payload = result.expect_err("the program should panic");
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|text| text.to_string()))
        .unwrap_or_default()
}

// ------------------------------------------------------------------ ? on Option

const OPTION_PRELUDE: &str = "fn first_big(values: num[]) -> Option<num>:
    for value in values:
        if value > 2:
            return Some(value)
    return None

fn doubled_first_big(values: num[]) -> Option<num>:
    let big = first_big(values)?
    return Some(big * 2)

fn sum_two(a: Option<num>, b: Option<num>) -> Option<num>:
    return Some(a? + b?)

";

#[test]
fn question_mark_unwraps_some_and_propagates_none() {
    let output = run(&format!(
        "{OPTION_PRELUDE}main:
    print(doubled_first_big([1, 5, 2]).unwrap())
    print(doubled_first_big([1, 2]).is_none())
    print(sum_two(Some(1), Some(2)).unwrap())
    print(sum_two(Some(1), None).is_none())
    print(sum_two(None, Some(2)).is_none())
"
    ));
    assert_eq!(output, vec!["10", "true", "3", "true", "true"]);
}

#[test]
fn question_mark_still_works_on_results() {
    let output = run(
        "fn parse(text: string) -> Result<num, string>:
    if text == \"bad\":
        return Err(\"bad input\")
    return Ok(7)

fn twice(text: string) -> Result<num, string>:
    let value = parse(text)?
    return Ok(value * 2)

main:
    print(twice(\"x\").unwrap())
    print(twice(\"bad\").unwrap_err())
",
    );
    assert_eq!(output, vec!["14", "bad input"]);
}

#[test]
fn question_mark_checks_the_operand_and_the_enclosing_function() {
    // An Option operand in a function that returns Result.
    let mismatch = fusion::compile_source(
        "fn lookup() -> Option<num>:
    return Some(1)

fn wrong() -> Result<num, string>:
    let value = lookup()?
    return Ok(value)

main:
    print(1)
",
    )
    .expect_err("`?` on an Option needs an Option-returning function");
    assert!(
        mismatch.contains("needs the enclosing function to return Option"),
        "{mismatch}"
    );

    // A Result operand in a function that returns Option.
    let reversed = fusion::compile_source(
        "fn parse() -> Result<num, string>:
    return Ok(1)

fn wrong() -> Option<num>:
    let value = parse()?
    return Some(value)

main:
    print(1)
",
    )
    .expect_err("`?` on a Result needs a Result-returning function");
    assert!(
        reversed.contains("needs the enclosing function to return Result"),
        "{reversed}"
    );

    // Neither an Option nor a Result.
    let operand = fusion::compile_source(
        "fn wrong() -> Option<num>:
    let value = 5?
    return Some(value)

main:
    print(1)
",
    )
    .expect_err("`?` needs an Option or a Result");
    assert!(operand.contains("needs an Option or a Result"), "{operand}");
}

// -------------------------------------------------------------------- map index

#[test]
fn maps_can_be_indexed_and_assigned_by_key() {
    let output = run(
        "main:
    let ages: HashMap<string, num> = hashmap()
    ages[\"ann\"] = 31
    ages[\"bob\"] = 40
    ages[\"ann\"] = 32
    print(ages[\"ann\"])
    print(ages[\"bob\"])
    print(ages.length())
",
    );
    assert_eq!(output, vec!["32", "40", "2"]);
}

#[test]
fn map_assignment_works_through_fields_and_arrays_of_maps() {
    let output = run(
        "struct Registry:
    scores: HashMap<string, num>

main:
    let scores: HashMap<string, num> = hashmap()
    let registry = Registry { scores: scores }
    registry.scores[\"ann\"] = 5
    print(registry.scores[\"ann\"])
",
    );
    assert_eq!(output, vec!["5"]);
}

#[test]
fn a_missing_key_panics_and_types_are_checked() {
    let message = panic_message(
        "main:\n    let ages: HashMap<string, num> = hashmap()\n    print(ages[\"nobody\"])\n",
    );
    assert!(message.contains("key not found"), "{message}");

    assert!(fusion::compile_source(
        "main:\n    let ages: HashMap<string, num> = hashmap()\n    ages[1] = 2\n"
    )
    .is_err());
    assert!(fusion::compile_source(
        "main:\n    let ages: HashMap<string, num> = hashmap()\n    ages[\"a\"] = \"x\"\n"
    )
    .is_err());
}
