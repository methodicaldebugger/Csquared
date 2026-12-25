//! Hash map behavior and scaling: lookups, updates and removals are O(1) on average.

use std::time::Instant;

fn run(source: &str) -> Vec<String> {
    let program = fusion::compile_source(source).expect("program should compile");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    interpreter.output().to_vec()
}

#[test]
fn map_operations_keep_their_meaning() {
    let output = run(
        "main:
    let m: HashMap<string, num> = hashmap()
    m.insert(\"a\", 1)
    m.insert(\"b\", 2)
    m.insert(\"a\", 10)
    print(m.length())
    print(m.get(\"a\").unwrap())
    print(m.contains_key(\"b\"))
    print(m.contains_key(\"z\"))
    print(m.remove(\"b\").unwrap())
    print(m.remove(\"b\").is_none())
    print(m.length())
    m[\"c\"] = 3
    print(m[\"c\"])
    m.clear()
    print(m.is_empty())
",
    );
    assert_eq!(
        output,
        vec!["2", "10", "true", "false", "2", "true", "1", "3", "true"]
    );
}

#[test]
fn keys_values_and_iteration_follow_insertion_order() {
    let output = run(
        "main:
    let m: HashMap<string, num> = hashmap()
    m[\"x\"] = 1
    m[\"y\"] = 2
    m[\"z\"] = 3
    m.remove(\"y\")
    m[\"w\"] = 4
    m[\"x\"] = 9
    print(m.keys().join(\",\"))
    print(m.values().join(\",\"))
",
    );
    assert_eq!(output, vec!["x,z,w", "9,3,4"]);
}

#[test]
fn non_string_keys_work() {
    let output = run(
        "main:
    let m: HashMap<num, string> = hashmap()
    m[1] = \"one\"
    m[2] = \"two\"
    m[1] = \"uno\"
    print(m[1])
    print(m[2])
    print(m.length())
",
    );
    assert_eq!(output, vec!["uno", "two", "2"]);
}

#[test]
fn removing_many_entries_compacts_and_stays_correct() {
    let output = run(
        "main:
    let m: HashMap<num, num> = hashmap()
    for i in 0..200:
        m[i] = i * 2
    for i in 0..150:
        m.remove(i)
    print(m.length())
    print(m[150])
    print(m[199])
    print(m.contains_key(10))
    m[10] = 5
    print(m[10])
",
    );
    assert_eq!(output, vec!["50", "300", "398", "false", "5"]);
}

#[test]
fn lookups_scale_roughly_linearly() {
    // With a linear scan, 20,000 inserts plus 20,000 lookups would cost hundreds of millions of
    // comparisons (and a full map copy per call); with the hash index it takes a fraction of a
    // second. The bound is generous: this guards against a return to O(n) per operation.
    let source = "main:
    let m: HashMap<num, num> = hashmap()
    for i in 0..20000:
        m[i] = i
    let total = 0
    for i in 0..20000:
        total = total + m[i]
    print(total)
";
    let started = Instant::now();
    let output = run(source);
    let elapsed = started.elapsed();
    assert_eq!(output, vec!["199990000"]);
    assert!(
        elapsed.as_secs() < 20,
        "20,000 map operations took {elapsed:?}; map access is no longer O(1)"
    );
}
