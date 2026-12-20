//! More array and string methods, and `task_join_timeout`.

fn run(source: &str) -> Vec<String> {
    let program = fusion::compile_source(source).expect("program should compile");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    interpreter.output().to_vec()
}

#[test]
fn array_concat_index_of_and_join() {
    let output = run(
        "main:
    let a = [1, 2, 3]
    let b = a.concat([4, 5])
    print(b.length())
    print(a.length())
    print(b.index_of(4).unwrap())
    print(b.index_of(9).is_none())
    print([\"x\", \"y\", \"z\"].join(\"-\"))
    print(a.join(\", \"))
",
    );
    assert_eq!(output, vec!["5", "3", "3", "true", "x-y-z", "1, 2, 3"]);
}

#[test]
fn string_is_empty_repeat_and_chars() {
    let output = run(
        "main:
    let empty = \"\"
    print(empty.is_empty())
    print(\"ab\".repeat(3))
    print(\"abc\".chars().length())
    print(\"abc\".chars()[1])
",
    );
    assert_eq!(output, vec!["true", "ababab", "3", "b"]);
}

#[test]
fn new_methods_are_type_checked() {
    assert!(fusion::compile_source("main:\n    let a = [1]\n    print(a.concat([\"x\"]).length())\n").is_err());
    assert!(fusion::compile_source("main:\n    let a = [1]\n    print(a.index_of(\"x\").is_none())\n").is_err());
    assert!(fusion::compile_source("main:\n    print(\"a\".repeat(\"x\"))\n").is_err());
}

#[test]
fn task_join_timeout_returns_a_finished_result() {
    let output = run(
        "fn one() -> num:
    return 1

main:
    print(task_join_timeout(task_spawn(\"one\", []), 5000).unwrap())
",
    );
    assert_eq!(output, vec!["1"]);
}

#[test]
fn task_join_timeout_returns_none_while_the_task_is_still_running() {
    // The task blocks on a channel until the main program sends a value, so the first wait
    // must time out and the second must see the finished result.
    let output = run(
        "fn waiter(channel: num) -> num:
    return channel_recv(channel).unwrap()

main:
    let channel = channel_new(1)
    let task = task_spawn(\"waiter\", [channel])
    print(task_join_timeout(task, 50).is_none())
    channel_send(channel, 42)
    print(task_join_timeout(task, 5000).unwrap())
",
    );
    assert_eq!(output, vec!["true", "42"]);
}
