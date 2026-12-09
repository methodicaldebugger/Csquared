//! Generic struct and enum semantic checking, including constructor inference,
//! applied member access, generic impl methods, and project/HIR preservation.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

fn run_single_file(source: &str) -> Vec<String> {
    let program = fusion::compile_source(source).expect("program should compile");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    interpreter.output().to_vec()
}

/// Same program through the project pipeline (module system and HIR passes), which is what
/// `fusion run` uses.
fn run_as_project(source: &str) -> Vec<String> {
    // Windows system-clock resolution can be coarse enough for parallel tests
    // to receive the same timestamp. A process-local atomic nonce guarantees
    // distinct project roots even when tests start in the same clock tick.
    static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);
    let nonce = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "fusion-generic-test-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    let entry = dir.join("main.fusion");
    fs::write(&entry, source).unwrap();
    let result = fusion::compile_project(&entry);
    let _ = fs::remove_dir_all(&dir);
    let program = result.expect("project should compile");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    interpreter.output().to_vec()
}

const PAIR: &str = "struct Pair<A, B>:
    first: A
    second: B

fn second_of(p: Pair<num, string>) -> string:
    return p.second

main:
    p = Pair(first: 1, second: \"one\")
    print(second_of(p))
    print(p.first + 41)
";

const MAYBE: &str = "enum Maybe<T>:
    Just(T)
    Nothing

fn show(m: Maybe<num>):
    match m:
        Maybe::Just(v) => print(v)
        Maybe::Nothing => print(\"nothing\")

main:
    show(Maybe::Just(5))
    show(Maybe::Nothing)
";

const STACK: &str = "struct Stack<T>:
    items: T[]

impl Stack<T>:
    fn size(self: Stack<T>) -> num:
        return self.items.get_length()

    fn peek(self: Stack<T>) -> T:
        return self.items.access(0)

main:
    s = Stack(items: [10, 20])
    print(s.size())
    print(s.peek())
";

const BRACES: &str = "struct Boxed<T> { value: T }

enum Either<L, R> {
    Left(L)
    Right(R)
}

main {
    b = Boxed { value: 7 }
    print(b.value)
    e = Either::Right(\"r\")
    print(\"done\")
}
";

#[test]
fn generic_struct_construction_annotation_and_field_access() {
    assert_eq!(run_single_file(PAIR), vec!["one", "42"]);
}

#[test]
fn generic_enum_construction_and_exhaustive_match() {
    assert_eq!(run_single_file(MAYBE), vec!["5", "nothing"]);
}

#[test]
fn methods_can_be_declared_on_a_generic_type() {
    assert_eq!(run_single_file(STACK), vec!["2", "10"]);
}

#[test]
fn generic_declarations_work_in_brace_style() {
    // Brace-style declarations with a brace-style `main`; this file keeps one block style.
    let result = fusion::compile_source(BRACES);
    assert!(result.is_ok(), "{:?}", result.err());
}

#[test]
fn generic_types_survive_the_project_pipeline() {
    assert_eq!(run_as_project(PAIR), vec!["one", "42"]);
    assert_eq!(run_as_project(MAYBE), vec!["5", "nothing"]);
    assert_eq!(run_as_project(STACK), vec!["2", "10"]);
}


const GENERIC_METHODS: &str = r#"struct Boxed<T>:
    value: T

impl Boxed<Item>:
    fn echo<U>(self: Boxed<Item>, value: U) -> U:
        return value

    fn echo_array<U>(self: Boxed<Item>, value: U[]) -> U[]:
        return value

main:
    b = Boxed(value: 7)
    print(b.echo("inferred"))
    print(b.echo<string>("explicit"))
    print(b.echo_array(["nested"])[0])
"#;

const GENERIC_ENUM_METHODS: &str = r#"enum Maybe<T>:
    Just(T)
    Nothing

impl Maybe<T>:
    fn fallback(self: Maybe<T>, value: T) -> T:
        match self:
            Maybe::Just(item) => return item
            Maybe::Nothing => return value

main:
    m = Maybe::Just(9)
    print(m.fallback(2))
    n = Maybe::Nothing
    print(n.fallback(4))
"#;

#[test]
fn generic_methods_infer_and_accept_explicit_method_type_arguments() {
    assert_eq!(
        run_single_file(GENERIC_METHODS),
        vec!["inferred", "explicit", "nested"]
    );
    assert_eq!(
        run_as_project(GENERIC_METHODS),
        vec!["inferred", "explicit", "nested"]
    );
}

#[test]
fn generic_enum_impl_methods_specialize_applied_receiver_types() {
    assert_eq!(
        run_single_file(GENERIC_ENUM_METHODS),
        vec!["9", "4"]
    );
    assert_eq!(
        run_as_project(GENERIC_ENUM_METHODS),
        vec!["9", "4"]
    );
}

#[test]
fn generic_method_type_parameters_must_be_consistent() {
    let source = r#"struct Boxed<T>:
    value: T

impl Boxed<T>:
    fn same<U>(self: Boxed<T>, first: U, second: U) -> U:
        return first

main:
    b = Boxed(value: 1)
    print(b.same(1, "wrong"))
"#;
    let error = fusion::compile_source(source)
        .expect_err("one method generic parameter cannot have two concrete types");
    assert!(error.contains("Type mismatch"), "{error}");
}

#[test]
fn duplicate_type_parameters_are_rejected() {
    let error = fusion::compile_source("struct Bad<T, T>:\n    x: T\n\nmain:\n    print(1)\n")
        .expect_err("duplicate type parameters must be rejected");
    assert!(error.contains("Duplicate type parameter"), "{error}");
}

#[test]
fn unclosed_type_parameter_list_is_rejected() {
    let error = fusion::compile_source("struct Bad<T:\n    x: T\n\nmain:\n    print(1)\n")
        .expect_err("an unclosed parameter list must be rejected");
    assert!(error.contains("Expected '>' after type parameters"), "{error}");
}

#[test]
fn nested_user_generic_type_arguments_are_preserved_and_accepted() {
    let source = "struct Stack<T>:
    items: T[]

struct Holder:
    stack: Option<Stack<num>>

fn accept(value: Stack<Option<num>>):
    return

main:
    print(1)
";
    let result = fusion::compile_source(source);
    assert!(result.is_ok(), "{:?}", result.err());
    assert_eq!(run_as_project(source), vec!["1"]);
}

#[test]
fn explicit_generic_arguments_preserve_nested_types_and_forward_generic_parameters() {
    let source = "fn identity<T>(value: T) -> T:\n    return value\n\nfn relay<T>(value: T) -> T:\n    return identity<T>(value)\n\nmain:\n    print(relay<num>(42))\n";
    assert_eq!(run_single_file(source), vec!["42"]);
    assert_eq!(run_as_project(source), vec!["42"]);
}

#[test]
fn generic_struct_constructor_rejects_inconsistent_type_arguments() {
    let source = "struct Pair<T>:
    first: T
    second: T

main:
    p = Pair(first: 1, second: \"one\")
    print(p.first)
";
    let error = fusion::compile_source(source).expect_err("inconsistent generic fields must be rejected");
    assert!(error.contains("Type mismatch"), "{error}");
}

#[test]
fn generic_enum_constructor_rejects_inconsistent_type_arguments() {
    let source = "enum Pair<T>:
    Both(T, T)

main:
    p = Pair::Both(1, \"one\")
    print(1)
";
    let error = fusion::compile_source(source).expect_err("inconsistent enum payload types must be rejected");
    assert!(error.contains("Type mismatch"), "{error}");
}


#[test]
fn generic_substitution_recurses_through_tuple_fields_and_enum_payloads() {
    let source = "struct Packet<T>:
    payload: (T, Option<T>)

enum Envelope<T>:
    Value((T, Option<T>))

fn accept_packet(value: (num, Option<num>)):
    return

fn unpack(value: Envelope<num>) -> (num, Option<num>):
    match value:
        Envelope::Value(pair) => return pair

main:
    packet = Packet(payload: (42, Some(7)))
    accept_packet(packet.payload)
    envelope = Envelope::Value((10, Some(20)))
    unpacked = unpack(envelope)
    print(unpacked[0])
";
    assert_eq!(run_single_file(source), vec!["10"]);
    assert_eq!(run_as_project(source), vec!["10"]);
}

const NESTED_IMPL_TARGET: &str = r#"struct Container<T>:
    value: T

impl<T> Container<Option<T>>:
    fn unwrap_or(self: Container<Option<T>>, fallback: T) -> T:
        match self.value:
            Some(value) => return value
            None => return fallback

main:
    present = Container(value: Some(12))
    absent = Container(value: None)
    print(present.unwrap_or(3))
    print(absent.unwrap_or(7))
"#;

#[test]
fn impl_targets_can_specialize_nested_generic_arguments() {
    assert_eq!(run_single_file(NESTED_IMPL_TARGET), vec!["12", "7"]);
    assert_eq!(run_as_project(NESTED_IMPL_TARGET), vec!["12", "7"]);
}

#[test]
fn nested_impl_target_rejects_nonmatching_receiver_types() {
    let source = r#"struct Container<T>:
    value: T

impl<T> Container<Option<T>>:
    fn unwrap_or(self: Container<Option<T>>, fallback: T) -> T:
        return fallback

main:
    value = Container(value: 12)
    print(value.unwrap_or(3))
"#;
    let error = fusion::compile_source(source)
        .expect_err("Container<num> must not match impl Container<Option<T>>");
    assert!(error.contains("not available for receiver type") || error.contains("Type mismatch"), "{error}");
}


#[test]
fn overlapping_generic_impl_targets_are_rejected_with_coherence_diagnostic() {
    let source = r#"struct Container<T>:
    value: T

impl<T> Container<T>:
    fn inspect(self: Container<T>) -> num:
        return 1

impl<T> Container<Option<T>>:
    fn inspect(self: Container<Option<T>>) -> num:
        return 2

main:
    print(1)
"#;
    let error = fusion::compile_source(source)
        .expect_err("Container<T> overlaps Container<Option<U>>");
    assert!(error.contains("Overlapping generic impl targets"), "{error}");
}

#[test]
fn disjoint_same_method_specializations_are_accepted_when_targets_do_not_overlap() {
    let source = r#"struct Container<T>:
    value: T

impl<T> Container<Option<T>>:
    fn inspect(self: Container<Option<T>>) -> num:
        return 1

impl<T> Container<Result<T, string>>:
    fn inspect(self: Container<Result<T, string>>) -> num:
        return 2

main:
    print(1)
"#;
    fusion::compile_source(source)
        .expect("disjoint same-name specializations should be accepted by coherence checking");
}


const DISJOINT_SPECIALIZED_METHODS: &str = r#"struct Container<T>:
    value: T

impl<T> Container<Option<T>>:
    fn kind(self: Container<Option<T>>) -> string:
        return "optional"

impl Container<num>:
    fn kind(self: Container<num>) -> string:
        return "numeric"

main:
    optional = Container(value: Some(42))
    numeric = Container(value: 42)
    print(optional.kind())
    print(numeric.kind())
"#;

#[test]
fn disjoint_specialized_impls_dispatch_by_complete_runtime_receiver_type() {
    let expected = vec!["optional", "numeric"];
    assert_eq!(run_single_file(DISJOINT_SPECIALIZED_METHODS), expected);
    assert_eq!(run_as_project(DISJOINT_SPECIALIZED_METHODS), expected);
}

#[test]
fn specialized_dispatch_refines_unknowns_from_later_collection_elements() {
    let source = r#"struct Container<T>:
    value: T

impl<T> Container<Option<T>[]>:
    fn kind(self: Container<Option<T>[]>) -> string:
        return "optional strings"

main:
    values = Container(value: [None, Some("known")])
    print(values.kind())
"#;
    let expected = vec!["optional strings"];
    assert_eq!(run_single_file(source), expected);
    assert_eq!(run_as_project(source), expected);
}

#[test]
fn specialized_impl_dispatch_rejects_receivers_without_a_matching_target() {
    let source = r#"struct Container<T>:
    value: T

impl<T> Container<Option<T>>:
    fn kind(self: Container<Option<T>>) -> string:
        return "optional"

impl Container<num>:
    fn kind(self: Container<num>) -> string:
        return "numeric"

main:
    text = Container(value: "not supported")
    print(text.kind())
"#;
    let error = fusion::compile_source(source)
        .expect_err("no specialized impl target should match Container<string>");
    assert!(
        error.contains("No implementation") || error.contains("not available"),
        "{error}"
    );
}

#[test]
fn static_and_runtime_dispatch_agree_on_repeated_generic_variables() {
    let source = r#"struct Container<T>:
    value: T

impl<T> Container<(T, T)>:
    fn kind(self: Container<(T, T)>) -> string:
        return "repeated"

main:
    matching = Container(value: (10, 20))
    print(matching.kind())
"#;
    let expected = vec!["repeated"];
    assert_eq!(run_single_file(source), expected);
    assert_eq!(run_as_project(source), expected);
}

#[test]
fn static_dispatch_rejects_repeated_generic_variable_mismatch() {
    let source = r#"struct Container<T>:
    value: T

impl<T> Container<(T, T)>:
    fn kind(self: Container<(T, T)>) -> string:
        return "repeated"

main:
    mismatching = Container(value: (10, "twenty"))
    print(mismatching.kind())
"#;
    let error = fusion::compile_source(source)
        .expect_err("one impl type variable cannot match both num and string");
    assert!(
        error.contains("not available for receiver type")
            || error.contains("No implementation"),
        "{error}"
    );
}

#[test]
fn specialized_receiver_and_method_generics_remain_independent_at_runtime() {
    let source = r#"struct Container<T>:
    value: T

impl<T> Container<Option<T>>:
    fn echo<U>(self: Container<Option<T>>, value: U) -> U:
        return value

main:
    optional = Container(value: Some(42))
    print(optional.echo<string>("method generic"))
"#;
    let expected = vec!["method generic"];
    assert_eq!(run_single_file(source), expected);
    assert_eq!(run_as_project(source), expected);
}
