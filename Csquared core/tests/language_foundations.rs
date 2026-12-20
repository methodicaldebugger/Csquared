//! Language foundations: slices, read-only references, and Option/Result methods.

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

// ------------------------------------------------------------------------- slices

#[test]
fn array_slices_copy_a_range() {
    let output = run(
        "main:
    let xs = [10, 20, 30, 40, 50]
    let middle = xs[1..4]
    print(middle.length())
    print(middle[0])
    print(middle[2])
    print(xs[3..].length())
    print(xs[..2].length())
    print(xs.slice(0, 5).length())
",
    );
    assert_eq!(output, vec!["3", "20", "40", "2", "2", "5"]);
}

#[test]
fn slices_are_copies() {
    let output = run(
        "main:
    let xs = [1, 2, 3]
    let part = xs[0..2]
    part.push(99)
    print(xs.length())
    print(part.length())
",
    );
    assert_eq!(output, vec!["3", "3"]);
}

#[test]
fn string_slices_use_character_positions() {
    let output = run(
        "main:
    let word = \"hello\"
    print(word[1..3])
    print(word[2..])
    print(word[..2])
",
    );
    assert_eq!(output, vec!["el", "llo", "he"]);
}

#[test]
fn slice_bounds_are_checked() {
    let past_end = panic_message("main:\n    let xs = [1, 2, 3]\n    print(xs[1..9].length())\n");
    assert!(past_end.contains("out of range"), "{past_end}");
    let reversed = panic_message("main:\n    let xs = [1, 2, 3]\n    print(xs[2..1].length())\n");
    assert!(reversed.contains("greater than"), "{reversed}");
    let negative = panic_message("main:\n    let xs = [1, 2, 3]\n    let low = 0 - 1\n    print(xs[low..2].length())\n");
    assert!(negative.contains("negative"), "{negative}");
}

#[test]
fn a_slice_needs_a_bound_and_numeric_bounds() {
    assert!(fusion::compile_source("main:\n    let xs = [1]\n    print(xs[..].length())\n").is_err());
    assert!(fusion::compile_source("main:\n    let xs = [1]\n    print(xs[\"a\"..2].length())\n").is_err());
}

#[test]
fn array_slice_builtin_matches_the_method() {
    let output = run("main:\n    let xs = [1, 2, 3, 4]\n    print(array_slice(xs, 1, 3).length())\n");
    assert_eq!(output, vec!["2"]);
}

// --------------------------------------------------------------------- references

#[test]
fn shared_references_are_read_only_borrows() {
    let output = run(
        "fn count(values: &num[]) -> num:
    return values.length()

fn shout(text: &string) -> string:
    return text.to_uppercase()

main:
    let xs = [1, 2, 3, 4, 5]
    let name = \"ann\"
    print(count(&xs))
    print(shout(&name))
    print(shout(name))
",
    );
    assert_eq!(output, vec!["5", "ANN", "ANN"]);
}

#[test]
fn mutable_borrows_outside_a_call_argument_are_rejected_with_a_clear_message() {
    let expression = fusion::compile_source("main:\n    let x = 1\n    let y = &mut x\n    print(y)\n")
        .expect_err("&mut x is only allowed as a call argument");
    assert!(expression.contains("Mutable borrow"), "{expression}");
    // `&mut T` is supported as a function parameter type only (see tests/mutable_references.rs).
    let annotation = fusion::compile_source("fn bump() -> &mut num:\n    return 1\n\nmain:\n    print(1)\n")
        .expect_err("&mut T is not a valid return type");
    assert!(annotation.contains("Mutable references"), "{annotation}");
}

// ---------------------------------------------------------------- Option / Result

#[test]
fn option_methods() {
    let output = run(
        "fn double(x: num) -> num:
    return x * 2

main:
    let some: Option<num> = Some(5)
    let none: Option<num> = None
    print(some.is_some())
    print(none.is_none())
    print(some.unwrap())
    print(some.unwrap_or(0))
    print(none.unwrap_or(7))
    print(some.map(double).unwrap())
    print(some.expect(\"present\"))
    print(some.ok_or(\"missing\").is_ok())
    print(none.ok_or(\"missing\").unwrap_err())
",
    );
    assert_eq!(
        output,
        vec!["true", "true", "5", "5", "7", "10", "5", "true", "missing"]
    );
}

#[test]
fn result_methods() {
    let output = run(
        "fn double(x: num) -> num:
    return x * 2

fn shout(message: string) -> string:
    return message.to_uppercase()

main:
    let good: Result<num, string> = Ok(3)
    let bad: Result<num, string> = Err(\"bad\")
    print(good.is_ok())
    print(bad.is_err())
    print(good.unwrap())
    print(bad.unwrap_or(0))
    print(bad.unwrap_err())
    print(good.ok().is_some())
    print(bad.ok().is_none())
    print(bad.err().unwrap())
    print(good.map(double).unwrap())
    print(bad.map_err(shout).unwrap_err())
    print(good.expect(\"fine\"))
",
    );
    assert_eq!(
        output,
        vec![
            "true", "true", "3", "0", "bad", "true", "true", "bad", "6", "BAD", "3"
        ]
    );
}

#[test]
fn failed_unwraps_report_what_went_wrong() {
    let none = panic_message(
        "main:\n    let none: Option<num> = None\n    print(none.expect(\"needed a value\"))\n",
    );
    assert!(none.contains("needed a value"), "{none}");
    let err = panic_message(
        "main:\n    let bad: Result<num, string> = Err(\"boom\")\n    print(bad.expect(\"load failed\"))\n",
    );
    assert!(err.contains("load failed") && err.contains("boom"), "{err}");
}

#[test]
fn unknown_option_and_result_methods_are_compile_errors() {
    let option = fusion::compile_source("main:\n    let a: Option<num> = Some(1)\n    print(a.frobnicate())\n")
        .expect_err("unknown Option method");
    assert!(option.contains("Option has no method"), "{option}");
    let result = fusion::compile_source("main:\n    let r: Result<num, string> = Ok(1)\n    print(r.frobnicate())\n")
        .expect_err("unknown Result method");
    assert!(result.contains("Result has no method"), "{result}");
}
