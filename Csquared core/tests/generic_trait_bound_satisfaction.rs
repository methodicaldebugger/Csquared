//! Step 5: a generic trait bound is satisfied only by a matching implementation.
//!
//! `U: Convert<string>` requires `impl Convert<string> for U's type`; an implementation of
//! `Convert<num>`, or no implementation at all, must be rejected. Trait arguments are
//! substituted from the function's generic parameters, and bounds resolve across modules.

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const PRELUDE: &str = "trait Convert<T>:
    fn convert(self: Self, value: T) -> T

struct StringBox:
    label: string

struct NumBox:
    amount: num

struct Plain:
    value: num

impl Convert<string> for StringBox:
    fn convert(self: StringBox, value: string) -> string:
        return value

impl Convert<num> for NumBox:
    fn convert(self: NumBox, value: num) -> num:
        return value

";

fn compile(body: &str) -> Result<fusion::ast::Program, String> {
    fusion::compile_source(&format!("{PRELUDE}{body}"))
}

fn rejected(body: &str) -> String {
    compile(body).expect_err("the program must be rejected")
}

fn assert_unsatisfied(error: &str) {
    assert!(
        error.contains("does not implement trait") && error.contains("Convert"),
        "unexpected diagnostic: {error}"
    );
}

#[test]
fn matching_generic_trait_implementation_satisfies_the_bound() {
    let program = compile(
        "fn process<U: Convert<string>>(item: U) -> num:
    return 1

main:
    let boxed = StringBox { label: \"x\" }
    print(process(boxed))
",
    )
    .expect("StringBox implements Convert<string>");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    assert_eq!(interpreter.output(), &["1".to_string()]);
}

#[test]
fn implementation_of_a_different_argument_does_not_satisfy_the_bound() {
    // NumBox implements only Convert<num>.
    let error = rejected(
        "fn process<U: Convert<string>>(item: U) -> num:
    return 1

main:
    let boxed = NumBox { amount: 1 }
    print(process(boxed))
",
    );
    assert_unsatisfied(&error);
}

#[test]
fn type_without_any_implementation_is_rejected() {
    let error = rejected(
        "fn process<U: Convert<string>>(item: U) -> num:
    return 1

main:
    let plain = Plain { value: 1 }
    print(process(plain))
",
    );
    assert_unsatisfied(&error);
}

#[test]
fn bound_arguments_are_substituted_from_explicit_generic_arguments() {
    let source = "fn relay<T, U: Convert<T>>(first: T, item: U) -> num:
    return 1

";
    // T = num: NumBox (Convert<num>) satisfies it, StringBox (Convert<string>) does not.
    compile(&format!(
        "{source}main:
    let boxed = NumBox {{ amount: 1 }}
    print(relay<num, NumBox>(5, boxed))
"
    ))
    .expect("NumBox satisfies Convert<num>");
    let error = rejected(&format!(
        "{source}main:
    let boxed = StringBox {{ label: \"x\" }}
    print(relay<num, StringBox>(5, boxed))
"
    ));
    assert_unsatisfied(&error);
}

#[test]
fn a_generic_implementation_satisfies_every_argument() {
    let program = compile(
        "struct Any:
    value: num

impl<T> Convert<T> for Any:
    fn convert(self: Any, value: T) -> T:
        return value

fn as_string<U: Convert<string>>(item: U) -> num:
    return 1

fn as_num<U: Convert<num>>(item: U) -> num:
    return 2

main:
    let any = Any { value: 1 }
    print(as_string(any))
    print(as_num(any))
",
    )
    .expect("impl<T> Convert<T> for Any satisfies both bounds");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    assert_eq!(interpreter.output(), &["1".to_string(), "2".to_string()]);
}

#[test]
fn bounds_on_generic_nominal_types_check_trait_arguments() {
    let holder = "struct Holder<T: Convert<string>>:
    item: T

";
    compile(&format!(
        "{holder}fn take(holder: Holder<StringBox>) -> num:
    return 1

main:
    print(1)
"
    ))
    .expect("Holder<StringBox> satisfies Convert<string>");
    let error = rejected(&format!(
        "{holder}fn take(holder: Holder<NumBox>) -> num:
    return 1

main:
    print(1)
"
    ));
    assert!(
        error.contains("does not implement trait") && error.contains("Convert"),
        "unexpected diagnostic: {error}"
    );
}

#[test]
fn a_bounded_type_variable_proves_the_same_bound_for_a_nominal_type() {
    let holder = "struct Holder<T: Convert<string>>:
    item: T

";
    compile(&format!(
        "{holder}fn keep<U: Convert<string>>(holder: Holder<U>) -> num:
    return 1

main:
    print(1)
"
    ))
    .expect("U: Convert<string> proves Holder<U>'s bound");
    let error = rejected(&format!(
        "{holder}fn keep<U: Convert<num>>(holder: Holder<U>) -> num:
    return 1

main:
    print(1)
"
    ));
    assert!(
        error.contains("does not implement trait") && error.contains("Convert"),
        "unexpected diagnostic: {error}"
    );
}

struct ProjectDir(PathBuf);
impl ProjectDir {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "fusion-bound-satisfaction-{}-{nonce}",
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

fn cross_module_project(main_body: &str) -> ProjectDir {
    let p = ProjectDir::new();
    p.write(
        "model.fusion",
        "pub trait Convert<T>:
    fn convert(self: Self, value: T) -> T

pub struct StringBox:
    label: string

pub struct NumBox:
    amount: num

impl Convert<string> for StringBox:
    fn convert(self: StringBox, value: string) -> string:
        return value

impl Convert<num> for NumBox:
    fn convert(self: NumBox, value: num) -> num:
        return value
",
    );
    p.write(
        "api.fusion",
        "from model import Convert\npub fn process<U: Convert<string>>(item: U) -> num:\n    return 1\n",
    );
    p.write(
        "main.fusion",
        &format!("from model import StringBox, NumBox\nfrom api import process\nmain:\n{main_body}"),
    );
    p
}

#[test]
fn generic_trait_bounds_are_satisfied_across_modules() {
    let p = cross_module_project(
        "    let boxed = StringBox { label: \"x\" }\n    print(process(boxed))\n",
    );
    let program = fusion::compile_project(p.entry())
        .expect("an imported Convert<string> implementation satisfies the imported bound");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    assert_eq!(interpreter.output(), &["1".to_string()]);
}

#[test]
fn generic_trait_bounds_reject_the_wrong_argument_across_modules() {
    let p = cross_module_project(
        "    let boxed = NumBox { amount: 1 }\n    print(process(boxed))\n",
    );
    let error = fusion::compile_project(p.entry()).unwrap_err();
    assert_unsatisfied(&error);
}

#[test]
fn one_type_can_implement_the_same_generic_trait_for_multiple_arguments() {
    let program = compile(
        "struct Dual:\n    marker: num\n\nimpl Convert<string> for Dual:\n    fn convert(self: Dual, value: string) -> string:\n        return value\n\nimpl Convert<num> for Dual:\n    fn convert(self: Dual, value: num) -> num:\n        return value\n\nfn require_both<T: Convert<string> + Convert<num>>(item: T) -> num:\n    return 7\n\nmain:\n    let item = Dual { marker: 0 }\n    print(require_both(item))\n    print(item.convert(\"text\"))\n    print(item.convert(42))\n",
    )
    .expect("one receiver can implement Convert<string> and Convert<num>");

    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    assert_eq!(
        interpreter.output(),
        &["7".to_string(), "text".to_string(), "42".to_string()]
    );
}

#[test]
fn overlapping_instantiations_of_the_same_generic_trait_remain_rejected() {
    let error = rejected(
        "struct Dual:\n    marker: num\n\nimpl Convert<T> for Dual:\n    fn convert(self: Dual, value: T) -> T:\n        return value\n\nimpl Convert<string> for Dual:\n    fn convert(self: Dual, value: string) -> string:\n        return value\n\nmain:\n    print(1)\n",
    );
    assert!(
        error.contains("Overlapping") || error.contains("overlapping"),
        "overlapping trait instantiations must still be rejected: {error}"
    );
}
