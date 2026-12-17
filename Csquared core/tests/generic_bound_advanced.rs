//! Step 6: advanced generic-bound handling.
//!
//! Multiple simultaneous bounds, multiple and nested trait arguments, bounds that mention other
//! generic parameters (`U: Convert<T>`), and one consistent diagnostic for a missing or
//! incompatible implementation.

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

// The type checker allows one implementation of a given trait per type (two instantiations of a
// generic trait would both define the same method), so every type below implements `Convert` at
// most once; `Both` combines different traits.
const PRELUDE: &str = "trait Convert<T>:
    fn convert(self: Self, value: T) -> T

trait Show:
    fn show(self: Self) -> string

trait Pairing<A, B>:
    fn pair(self: Self, first: A, second: B) -> A

struct Both:
    n: num

struct OnlyConvert:
    n: num

struct OnlyShow:
    n: num

struct Nested:
    n: num

struct ArrayConv:
    n: num

struct NumConv:
    n: num

struct OptNum:
    n: num

struct Neither:
    n: num

impl Convert<string> for Both:
    fn convert(self: Both, value: string) -> string:
        return value

impl Convert<num> for NumConv:
    fn convert(self: NumConv, value: num) -> num:
        return value

impl Show for Both:
    fn show(self: Both) -> string:
        return \"both\"

impl Pairing<string, num> for Both:
    fn pair(self: Both, first: string, second: num) -> string:
        return first

impl Convert<string> for OnlyConvert:
    fn convert(self: OnlyConvert, value: string) -> string:
        return value

impl Show for OnlyShow:
    fn show(self: OnlyShow) -> string:
        return \"only\"

impl Convert<Option<string>> for Nested:
    fn convert(self: Nested, value: Option<string>) -> Option<string>:
        return value

impl Convert<string[]> for ArrayConv:
    fn convert(self: ArrayConv, value: string[]) -> string[]:
        return value

impl Convert<Option<num>> for OptNum:
    fn convert(self: OptNum, value: Option<num>) -> Option<num>:
        return value

";

fn compile(body: &str) -> Result<fusion::ast::Program, String> {
    fusion::compile_source(&format!("{PRELUDE}{body}"))
}

fn accepted(body: &str) {
    if let Err(error) = compile(body) {
        panic!("the program should be accepted: {error}");
    }
}

fn rejected(body: &str) -> String {
    compile(body).expect_err("the program must be rejected")
}

fn assert_unsatisfied(error: &str, trait_text: &str) {
    assert!(
        error.contains("does not implement trait")
            && error.contains("required by generic parameter")
            && error.contains(trait_text),
        "unexpected diagnostic (wanted '{trait_text}'): {error}"
    );
}

// ---------------------------------------------------------------- multiple bounds

#[test]
fn every_simultaneous_bound_must_be_satisfied() {
    let function = "fn both<U: Convert<string> + Show>(item: U) -> num:
    return 1

";
    accepted(&format!(
        "{function}main:\n    let value = Both {{ n: 1 }}\n    print(both(value))\n"
    ));

    // OnlyConvert lacks Show; OnlyShow lacks Convert<string>.
    let error = rejected(&format!(
        "{function}main:\n    let value = OnlyConvert {{ n: 1 }}\n    print(both(value))\n"
    ));
    assert_unsatisfied(&error, "Show");
    assert!(error.contains("no implementation of"), "{error}");

    let error = rejected(&format!(
        "{function}main:\n    let value = OnlyShow {{ n: 1 }}\n    print(both(value))\n"
    ));
    assert_unsatisfied(&error, "Convert<string>");
}

#[test]
fn where_clause_bounds_are_enforced_like_inline_bounds() {
    let function = "fn both<U>(item: U) -> num where U: Convert<string> + Show:
    return 1

";
    accepted(&format!(
        "{function}main:\n    let value = Both {{ n: 1 }}\n    print(both(value))\n"
    ));
    let error = rejected(&format!(
        "{function}main:\n    let value = OnlyConvert {{ n: 1 }}\n    print(both(value))\n"
    ));
    assert_unsatisfied(&error, "Show");
}

#[test]
fn bounds_on_the_same_trait_with_different_arguments_are_checked_independently() {
    let function = "fn twice<U: Convert<string> + Convert<num>>(item: U) -> num:
    return 1

";
    // `Both` implements Convert<string> but not Convert<num>: the second bound fails and the
    // diagnostic lists what the type does implement.
    let error = rejected(&format!(
        "{function}main:\n    let value = Both {{ n: 1 }}\n    print(twice(value))\n"
    ));
    assert_unsatisfied(&error, "Convert<num>");
    assert!(error.contains("only as Convert<string>"), "{error}");

    // `NumConv` implements Convert<num> but not Convert<string>.
    let error = rejected(&format!(
        "{function}main:\n    let value = NumConv {{ n: 1 }}\n    print(twice(value))\n"
    ));
    assert_unsatisfied(&error, "Convert<string>");
    assert!(error.contains("only as Convert<num>"), "{error}");
}

// ----------------------------------------------------- multiple and nested arguments

#[test]
fn trait_arguments_are_matched_in_order() {
    accepted(
        "fn pairing<U: Pairing<string, num>>(item: U) -> num:
    return 1

main:
    let value = Both { n: 1 }
    print(pairing(value))
",
    );
    let error = rejected(
        "fn swapped<U: Pairing<num, string>>(item: U) -> num:
    return 1

main:
    let value = Both { n: 1 }
    print(swapped(value))
",
    );
    assert_unsatisfied(&error, "Pairing<num, string>");
    assert!(error.contains("only as Pairing<string, num>"), "{error}");
}

#[test]
fn nested_generic_arguments_must_match_structurally() {
    accepted(
        "fn wants_option<U: Convert<Option<string>>>(item: U) -> num:
    return 1

fn wants_array<U: Convert<string[]>>(item: U) -> num:
    return 2

main:
    let nested = Nested { n: 1 }
    let arrays = ArrayConv { n: 1 }
    print(wants_option(nested))
    print(wants_array(arrays))
",
    );
    // Option<num> is not Option<string>.
    let error = rejected(
        "fn wants_option<U: Convert<Option<string>>>(item: U) -> num:
    return 1

main:
    let value = OptNum { n: 1 }
    print(wants_option(value))
",
    );
    assert_unsatisfied(&error, "Convert<Option<string>>");
    assert!(error.contains("only as Convert<Option<num>>"), "{error}");

    // Nesting depth matters: Option<Option<string>> is not Option<string>.
    let error = rejected(
        "fn deep<U: Convert<Option<Option<string>>>>(item: U) -> num:
    return 1

main:
    let value = Nested { n: 1 }
    print(deep(value))
",
    );
    assert_unsatisfied(&error, "Convert<Option<Option<string>>>");
}

// ------------------------------------------------- bounds that use other parameters

#[test]
fn a_bound_may_use_another_generic_parameter() {
    let function = "fn relay<T, U: Convert<T>>(first: T, item: U) -> num:
    return 1

";
    // T is inferred from the first argument.
    accepted(&format!(
        "{function}main:\n    let count = 5\n    let value = NumConv {{ n: 1 }}\n    print(relay(count, value))\n"
    ));
    accepted(&format!(
        "{function}main:\n    let text = \"a\"\n    let value = OnlyConvert {{ n: 1 }}\n    print(relay(text, value))\n"
    ));
    let error = rejected(&format!(
        "{function}main:\n    let count = 5\n    let value = OnlyConvert {{ n: 1 }}\n    print(relay(count, value))\n"
    ));
    assert_unsatisfied(&error, "Convert<num>");
}

#[test]
fn explicit_generic_arguments_substitute_into_bounds() {
    let function = "fn relay<T, U: Convert<T>>(first: T, item: U) -> num:
    return 1

";
    accepted(&format!(
        "{function}main:\n    let value = NumConv {{ n: 1 }}\n    print(relay<num, NumConv>(5, value))\n"
    ));
    let error = rejected(&format!(
        "{function}main:\n    let value = OnlyConvert {{ n: 1 }}\n    print(relay<num, OnlyConvert>(5, value))\n"
    ));
    assert_unsatisfied(&error, "Convert<num>");
}

#[test]
fn a_bound_may_nest_another_generic_parameter() {
    let function = "fn relay_option<T, U: Convert<Option<T>>>(first: T, item: U) -> num:
    return 1

";
    accepted(&format!(
        "{function}main:\n    let count = 5\n    let value = OptNum {{ n: 1 }}\n    print(relay_option(count, value))\n"
    ));
    let error = rejected(&format!(
        "{function}main:\n    let text = \"a\"\n    let value = OptNum {{ n: 1 }}\n    print(relay_option(text, value))\n"
    ));
    assert_unsatisfied(&error, "Convert<Option<string>>");
}

// ------------------------------------------------ caller-side generic bound propagation

#[test]
fn caller_generic_parameter_must_prove_the_callees_bound() {
    accepted(
        "fn inner<U: Convert<string>>(item: U) -> num:
    return 1

fn outer<T: Convert<string>>(item: T) -> num:
    return inner(item)

main:
    print(1)
",
    );

    let error = rejected(
        "fn inner<U: Convert<string>>(item: U) -> num:
    return 1

fn outer<T>(item: T) -> num:
    return inner(item)

main:
    print(1)
",
    );
    assert!(
        error.contains("generic parameter 'T' does not prove trait")
            && error.contains("Convert<string>")
            && error.contains("inner")
            && error.contains("at call site"),
        "unexpected caller-bound diagnostic: {error}"
    );
}

#[test]
fn caller_generic_parameter_must_prove_the_exact_trait_arguments() {
    let error = rejected(
        "fn inner<U: Convert<string>>(item: U) -> num:
    return 1

fn outer<T: Convert<num>>(item: T) -> num:
    return inner(item)

main:
    print(1)
",
    );
    assert!(
        error.contains("generic parameter 'T' does not prove trait")
            && error.contains("Convert<string>"),
        "a different trait argument must not satisfy the callee: {error}"
    );
}

#[test]
fn caller_where_clause_can_prove_the_callees_bound() {
    accepted(
        "fn inner<U: Convert<Option<string>>>(item: U) -> num:
    return 1

fn outer<T>(item: T) -> num where T: Convert<Option<string>>:
    return inner(item)

main:
    print(1)
",
    );
}

// ------------------------------------------------------------- consistent diagnostics

#[test]
fn call_sites_and_generic_types_share_one_diagnostic_shape() {
    let call = rejected(
        "fn process<U: Convert<string>>(item: U) -> num:
    return 1

main:
    let value = Neither { n: 1 }
    print(process(value))
",
    );
    assert_unsatisfied(&call, "Convert<string>");
    assert!(call.contains("at call site"), "{call}");
    assert!(call.contains("no implementation of"), "{call}");

    let generic_type = rejected(
        "struct Holder<T: Convert<string>>:
    item: T

fn take(holder: Holder<Neither>) -> num:
    return 1

main:
    print(1)
",
    );
    assert_unsatisfied(&generic_type, "Convert<string>");
    assert!(generic_type.contains("Holder"), "{generic_type}");
    assert!(generic_type.contains("no implementation of"), "{generic_type}");
}

#[test]
fn incompatible_implementations_are_distinguished_from_missing_ones() {
    let incompatible = rejected(
        "fn process<U: Convert<num>>(item: U) -> num:
    return 1

main:
    let value = OnlyConvert { n: 1 }
    print(process(value))
",
    );
    assert!(
        incompatible.contains("only as Convert<string>"),
        "an incompatible implementation must list what the type does implement: {incompatible}"
    );
    assert!(!incompatible.contains("no implementation of"), "{incompatible}");
}

#[test]
fn multiple_bounds_on_a_generic_type_are_all_checked() {
    let dual = "struct Dual<T: Convert<string> + Show>:
    item: T

";
    accepted(&format!(
        "{dual}fn take(value: Dual<Both>) -> num:\n    return 1\n\nmain:\n    print(1)\n"
    ));
    let error = rejected(&format!(
        "{dual}fn take(value: Dual<OnlyConvert>) -> num:\n    return 1\n\nmain:\n    print(1)\n"
    ));
    assert_unsatisfied(&error, "Show");
}

// ------------------------------------------------------------------- across modules

struct ProjectDir(PathBuf);
impl ProjectDir {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "fusion-advanced-bounds-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn write(&self, name: &str, source: &str) {
        fs::write(self.0.join(name), source).unwrap();
    }
    fn entry(&self) -> PathBuf {
        self.0.join("main.fusion")
    }
}
impl Drop for ProjectDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn project(main_body: &str) -> ProjectDir {
    let p = ProjectDir::new();
    p.write(
        "model.fusion",
        "pub trait Convert<T>:
    fn convert(self: Self, value: T) -> T

pub trait Show:
    fn show(self: Self) -> string

pub struct Full:
    n: num

pub struct Partial:
    n: num

impl Convert<Option<string>> for Full:
    fn convert(self: Full, value: Option<string>) -> Option<string>:
        return value

impl Show for Full:
    fn show(self: Full) -> string:
        return \"full\"

impl Convert<Option<string>> for Partial:
    fn convert(self: Partial, value: Option<string>) -> Option<string>:
        return value
",
    );
    p.write(
        "api.fusion",
        "from model import Convert, Show
pub fn process<T, U: Convert<Option<string>> + Show>(first: T, item: U) -> num:
    return 1
",
    );
    p.write(
        "main.fusion",
        &format!("from model import Full, Partial\nfrom api import process\nmain:\n{main_body}"),
    );
    p
}

#[test]
fn multiple_nested_bounds_are_satisfied_across_modules() {
    let p = project("    let value = Full { n: 1 }\n    print(process(1, value))\n");
    let program = fusion::compile_project(p.entry())
        .expect("Full implements Convert<Option<string>> and Show");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    assert_eq!(interpreter.output(), &["1".to_string()]);
}

#[test]
fn a_missing_second_bound_is_reported_across_modules() {
    let p = project("    let value = Partial { n: 1 }\n    print(process(1, value))\n");
    let error = fusion::compile_project(p.entry()).unwrap_err();
    assert_unsatisfied(&error, "Show");
    assert!(error.contains("model.Partial"), "{error}");
    assert!(error.contains("api.process"), "{error}");
}
