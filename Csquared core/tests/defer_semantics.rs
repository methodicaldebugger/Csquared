//! `defer` semantics: last-in-first-out at every scope exit, a failing action never stops the
//! others, and deferred actions run while a panic unwinds (innermost scope first).

use std::panic::{catch_unwind, AssertUnwindSafe};

/// Runs a program, returning its output and the panic message if it panicked.
fn run(source: &str) -> (Vec<String>, Option<String>) {
    let program = fusion::compile_source(source).expect("program should compile");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    let result = catch_unwind(AssertUnwindSafe(|| interpreter.execute(&program)));
    let message = result.err().map(|payload| {
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|text| text.to_string()))
            .unwrap_or_default()
    });
    (interpreter.output().to_vec(), message)
}

#[test]
fn deferred_actions_run_last_in_first_out() {
    let (output, panic) = run(
        "fn work():
    defer print(\"first\")
    defer print(\"second\")
    print(\"body\")

main:
    work()
",
    );
    assert_eq!(panic, None);
    assert_eq!(output, vec!["body", "second", "first"]);
}

#[test]
fn deferred_actions_run_on_return_break_and_continue() {
    let (output, panic) = run(
        "fn early(flag: bool) -> num:
    defer print(\"cleanup\")
    if flag:
        return 1
    return 2

fn loops():
    for i in 0..3:
        defer print(\"iteration\")
        if i == 1:
            continue
        if i == 2:
            break
        print(\"body\")

main:
    print(early(true))
    print(early(false))
    loops()
",
    );
    assert_eq!(panic, None);
    assert_eq!(
        output,
        vec![
            "cleanup", "1", "cleanup", "2", "body", "iteration", "iteration", "iteration"
        ]
    );
}

#[test]
fn deferred_actions_run_on_question_mark_early_return() {
    let (output, panic) = run(
        "fn parse(text: string) -> Result<num, string>:
    if text == \"bad\":
        return Err(\"bad\")
    return Ok(1)

fn load(text: string) -> Result<num, string>:
    defer print(\"closed\")
    let value = parse(text)?
    return Ok(value)

main:
    print(load(\"bad\").is_err())
    print(load(\"good\").unwrap())
",
    );
    assert_eq!(panic, None);
    assert_eq!(output, vec!["closed", "true", "closed", "1"]);
}

#[test]
fn a_failing_deferred_action_does_not_stop_the_others() {
    let (output, panic) = run(
        "fn work():
    let zero = 0
    defer print(\"registered first\")
    defer print(1 / zero)
    defer print(\"registered last\")
    print(\"body\")

main:
    work()
",
    );
    // Every action ran; the failure is re-raised once the scope was closed.
    assert_eq!(output, vec!["body", "registered last", "registered first"]);
    assert!(panic.is_some(), "the failing deferred action must still be reported");
}

#[test]
fn a_panic_runs_deferred_actions_innermost_scope_first() {
    let (output, panic) = run(
        "fn inner():
    defer print(\"inner cleanup\")
    let zero = 0
    print(1 / zero)

fn outer():
    defer print(\"outer cleanup\")
    inner()
    print(\"not reached\")

main:
    defer print(\"main cleanup\")
    outer()
",
    );
    assert_eq!(output, vec!["inner cleanup", "outer cleanup", "main cleanup"]);
    assert!(panic.is_some(), "the original panic must propagate");
}

#[test]
fn nested_block_defers_run_when_their_block_exits() {
    let (output, panic) = run(
        "fn work(flag: bool):
    defer print(\"function exit\")
    if flag:
        defer print(\"block exit\")
        print(\"in block\")
    print(\"after block\")

main:
    work(true)
",
    );
    assert_eq!(panic, None);
    assert_eq!(
        output,
        vec!["in block", "block exit", "after block", "function exit"]
    );
}
