//! Labelled loops: `outer: for ...` with `break outer` / `continue outer`.

fn run(source: &str) -> Vec<String> {
    let program = fusion::compile_source(source).expect("program should compile");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    interpreter.output().to_vec()
}

#[test]
fn break_outer_leaves_both_loops() {
    let output = run(
        "main:
    let count = 0
    outer: for i in 0..5:
        for j in 0..5:
            if j == 2:
                break outer
            count = count + 1
    print(count)
",
    );
    assert_eq!(output, vec!["2"]);
}

#[test]
fn continue_outer_skips_to_the_next_outer_iteration() {
    let output = run(
        "main:
    let total = 0
    outer: for i in 0..3:
        for j in 0..3:
            if j == 1:
                continue outer
            total = total + 1
    print(total)
",
    );
    assert_eq!(output, vec!["3"]);
}

#[test]
fn code_after_the_inner_loop_is_skipped_by_continue_outer() {
    let output = run(
        "main:
    let after = 0
    outer: for i in 0..3:
        for j in 0..2:
            if j == 0:
                continue outer
        after = after + 1
    print(after)
",
    );
    assert_eq!(output, vec!["0"]);
}

#[test]
fn jumps_work_across_three_loop_levels() {
    let output = run(
        "main:
    let hits = 0
    a: for i in 0..3:
        for j in 0..3:
            for k in 0..3:
                if k == 1:
                    continue a
                hits = hits + 1
    print(hits)
",
    );
    assert_eq!(output, vec!["3"]);
}

#[test]
fn a_label_on_the_middle_loop_only_leaves_the_inner_loops() {
    let output = run(
        "main:
    let n = 0
    for i in 0..2:
        mid: for j in 0..3:
            for k in 0..3:
                if k == 1:
                    break mid
                n = n + 1
    print(n)
",
    );
    assert_eq!(output, vec!["2"]);
}

#[test]
fn labelled_while_loops_and_jumps_to_the_innermost_loop() {
    let output = run(
        "main:
    let i = 0
    loop1: while i < 5:
        i = i + 1
        if i == 3:
            break loop1
    print(i)
",
    );
    assert_eq!(output, vec!["3"]);
}

#[test]
fn a_labelled_loop_can_run_more_than_once() {
    let output = run(
        "main:
    let c = 0
    for r in 0..2:
        inner: for i in 0..3:
            for j in 0..3:
                if j == 1:
                    break inner
                c = c + 1
    print(c)
",
    );
    assert_eq!(output, vec!["2"]);
}

#[test]
fn labelled_loops_over_arrays() {
    let output = run(
        "main:
    let seen = 0
    outer: for x in [1, 2, 3]:
        for y in [10, 20]:
            if x == 2:
                continue outer
            seen = seen + y
    print(seen)
",
    );
    // x = 1: 10 + 20; x = 2 skipped; x = 3: 10 + 20.
    assert_eq!(output, vec!["60"]);
}

#[test]
fn plain_break_and_continue_are_unchanged_inside_a_labelled_loop() {
    let output = run(
        "main:
    let total = 0
    outer: for i in 0..3:
        for j in 0..5:
            if j == 2:
                break
            total = total + 1
    print(total)
",
    );
    assert_eq!(output, vec!["6"]);
}

#[test]
fn duplicate_labels_are_rejected() {
    let error = fusion::compile_source(
        "main:
    a: for i in 0..2:
        a: for j in 0..2:
            break a
",
    )
    .expect_err("an enclosing label cannot be reused");
    assert!(error.contains("already in use"), "{error}");
}
