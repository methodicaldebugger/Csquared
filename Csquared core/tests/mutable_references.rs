//! `&mut T` parameters, implemented as copy-in / copy-out around the call.

fn run(source: &str) -> Vec<String> {
    let program = fusion::compile_source(source).expect("program should compile");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    interpreter.output().to_vec()
}

#[test]
fn a_mutable_parameter_updates_the_callers_variable() {
    let output = run(
        "fn bump(counter: &mut num) -> num:
    counter = counter + 1
    return counter * 10

main:
    let n = 5
    let result = bump(&mut n)
    print(n)
    print(result)
",
    );
    assert_eq!(output, vec!["6", "60"]);
}

#[test]
fn functions_without_a_result_can_mutate_through_a_borrow() {
    let output = run(
        "fn double(value: &mut num):
    value = value * 2

main:
    let n = 3
    double(&mut n)
    double(&mut n)
    print(n)
",
    );
    assert_eq!(output, vec!["12"]);
}

#[test]
fn several_mutable_parameters_are_written_back_independently() {
    let output = run(
        "fn swap(a: &mut num, b: &mut num):
    let held = a
    a = b
    b = held

main:
    let x = 1
    let y = 2
    swap(&mut x, &mut y)
    print(x)
    print(y)
",
    );
    assert_eq!(output, vec!["2", "1"]);
}

#[test]
fn early_returns_still_write_back() {
    let output = run(
        "fn clamp(value: &mut num, limit: num) -> bool:
    if value > limit:
        value = limit
        return true
    return false

main:
    let high = 10
    let low = 2
    print(clamp(&mut high, 5))
    print(clamp(&mut low, 5))
    print(high)
    print(low)
",
    );
    assert_eq!(output, vec!["true", "false", "5", "2"]);
}

#[test]
fn fields_and_elements_can_be_borrowed() {
    let output = run(
        "struct Point:
    x: num
    y: num

fn inc(value: &mut num):
    value = value + 1

main:
    let p = Point { x: 1, y: 10 }
    let xs = [100, 200, 300]
    inc(&mut p.x)
    inc(&mut xs[1])
    print(p.x)
    print(p.y)
    print(xs[1])
",
    );
    assert_eq!(output, vec!["2", "10", "201"]);
}

#[test]
fn borrowing_calls_work_inside_larger_expressions_in_order() {
    let output = run(
        "fn bump(counter: &mut num) -> num:
    counter = counter + 1
    return counter * 10

main:
    let n = 5
    let total = bump(&mut n) + bump(&mut n)
    print(total)
    print(n)
",
    );
    // 60 (n: 5 -> 6) then 70 (n: 6 -> 7).
    assert_eq!(output, vec!["130", "7"]);
}

#[test]
fn methods_can_take_mutable_parameters() {
    let output = run(
        "struct Counter:
    step: num

impl Counter:
    fn add_to(self: Counter, total: &mut num):
        total = total + self.step

main:
    let counter = Counter { step: 4 }
    let sum = 1
    counter.add_to(&mut sum)
    counter.add_to(&mut sum)
    print(sum)
",
    );
    assert_eq!(output, vec!["9"]);
}

#[test]
fn borrows_in_conditional_positions_are_rejected() {
    let source = "fn touch(value: &mut num) -> bool:
    value = value + 1
    return true

fn bad(flag: bool) -> bool:
    let n = 0
    return flag && touch(&mut n)

main:
    print(1)
";
    let error = fusion::compile_source(source).expect_err("conditional borrows must be rejected");
    assert!(error.contains("Mutable borrow"), "{error}");
}

#[test]
fn only_places_can_be_borrowed_mutably() {
    let error = fusion::compile_source(
        "fn inc(value: &mut num):\n    value = value + 1\n\nmain:\n    inc(&mut 5)\n",
    )
    .expect_err("a literal is not a place");
    assert!(error.contains("variable, field or element"), "{error}");
}

#[test]
fn mutable_self_receivers_are_rejected() {
    let error = fusion::compile_source(
        "struct Counter:
    n: num

impl Counter:
    fn bump(self: &mut Counter):
        self = self

main:
    print(1)
",
    )
    .expect_err("&mut self is not supported yet");
    assert!(error.contains("&mut self"), "{error}");
}
