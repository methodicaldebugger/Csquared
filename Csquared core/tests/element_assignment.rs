//! Element assignment: `xs[i] = v`, nested `grid[i][j] = v`, and elements reached through fields.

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

#[test]
fn assigning_to_an_array_element_updates_the_array() {
    let output = run(
        "main:
    let xs = [1, 2, 3]
    xs[1] = 20
    xs[0] = xs[0] + 5
    print(xs[0])
    print(xs[1])
    print(xs[2])
    print(xs.length())
",
    );
    assert_eq!(output, vec!["6", "20", "3", "3"]);
}

#[test]
fn nested_elements_can_be_assigned() {
    let output = run(
        "main:
    let grid = [[1, 2], [3, 4]]
    grid[1][0] = 30
    print(grid[1][0])
    print(grid[0][0])
    print(grid[1][1])
",
    );
    assert_eq!(output, vec!["30", "1", "4"]);
}

#[test]
fn elements_of_arrays_held_in_struct_fields_can_be_assigned() {
    let output = run(
        "struct Bag:
    items: num[]

main:
    let bag = Bag { items: [1, 2, 3] }
    bag.items[1] = 9
    print(bag.items[1])
    print(bag.items.length())
",
    );
    assert_eq!(output, vec!["9", "3"]);
}

#[test]
fn fields_of_structs_stored_in_arrays_can_be_assigned() {
    let output = run(
        "struct Box:
    width: num

main:
    let boxes = [Box { width: 1 }, Box { width: 2 }]
    boxes[0].width = 5
    print(boxes[0].width)
    print(boxes[1].width)
",
    );
    assert_eq!(output, vec!["5", "2"]);
}

#[test]
fn out_of_range_assignment_reports_the_bounds() {
    let message = panic_message("main:\n    let xs = [1, 2]\n    xs[5] = 1\n");
    assert!(message.contains("out of bounds"), "{message}");
}

#[test]
fn element_type_mismatches_are_rejected() {
    assert!(fusion::compile_source("main:\n    let xs = [1, 2]\n    xs[0] = \"x\"\n").is_err());
}

#[test]
fn nested_elements_can_be_borrowed_mutably() {
    let output = run(
        "struct Bag:
    items: num[]

fn inc(value: &mut num):
    value = value + 1

main:
    let grid = [[1, 2], [3, 4]]
    let bag = Bag { items: [10, 20] }
    inc(&mut grid[1][0])
    inc(&mut bag.items[1])
    print(grid[1][0])
    print(bag.items[1])
",
    );
    assert_eq!(output, vec!["4", "21"]);
}
