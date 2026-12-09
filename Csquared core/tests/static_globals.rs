//! Module-level storage: `const`, `static` and `static mut`, plus the compound assignment
//! operators (`+=`, `-=`, `*=`, `/=`) used to update them.

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn run_single_file(source: &str) -> Vec<String> {
    let program = fusion::compile_source(source).expect("program should compile");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    interpreter.output().to_vec()
}

struct ProjectDir(PathBuf);
impl ProjectDir {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "fusion-static-test-{}-{nonce}",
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

#[test]
fn static_mut_is_updated_by_functions() {
    let output = run_single_file(
        "const APP_NAME = \"Fusion\"\nstatic VERSION = 1\nstatic mut request_count = 0\n\
         fn record_request():\n    request_count += 1\n\
         main:\n    record_request()\n    record_request()\n    record_request()\n\
         \x20   print(APP_NAME)\n    print(VERSION)\n    print(request_count)\n",
    );
    assert_eq!(output, vec!["Fusion", "1", "3"]);
}

#[test]
fn static_and_const_cannot_be_assigned() {
    for keyword in ["const", "static"] {
        let source = format!(
            "{keyword} LIMIT = 1\nfn change():\n    LIMIT = 2\nmain:\n    change()\n"
        );
        let error = fusion::compile_source(&source).expect_err("assignment must be rejected");
        assert!(
            error.to_lowercase().contains("cannot assign"),
            "unexpected diagnostic for {keyword}: {error}"
        );
    }
}

#[test]
fn static_declarations_are_only_allowed_at_module_level() {
    let error = fusion::compile_source("main:\n    static x = 1\n    print(x)\n")
        .expect_err("local static must be rejected");
    assert!(error.contains("module level"), "unexpected diagnostic: {error}");
}

#[test]
fn static_requires_an_initializer() {
    assert!(fusion::compile_source("static mut counter: num\nmain:\n    print(1)\n").is_err());
}

#[test]
fn static_mut_respects_its_declared_type() {
    let error = fusion::compile_source(
        "static mut counter: num = 0\nfn bad():\n    counter = \"text\"\nmain:\n    bad()\n",
    )
    .expect_err("type mismatch must be rejected");
    assert!(!error.is_empty());
}

#[test]
fn static_is_a_contextual_keyword() {
    let output = run_single_file("main:\n    static = 3\n    print(static)\n");
    assert_eq!(output, vec!["3"]);
}

#[test]
fn compound_assignment_updates_locals() {
    let output = run_single_file(
        "main:\n    x = 10\n    x += 5\n    x -= 3\n    x *= 2\n    x /= 4\n    print(x)\n",
    );
    assert_eq!(output, vec!["6"]);
}

#[test]
fn static_mut_is_reached_through_the_qualified_module_path() {
    let p = ProjectDir::new();
    p.write(
        "config.fusion",
        "pub static mut request_count = 0\npub fn record():\n    request_count += 1\n",
    );
    p.write(
        "main.fusion",
        "import config\nmain:\n    config.record()\n    config.record()\n    print(config.request_count)\n",
    );
    let program = fusion::compile_project(p.entry()).expect("project should compile");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    assert_eq!(interpreter.output().to_vec(), vec!["2"]);
}

#[test]
fn static_mut_cannot_be_imported_by_bare_name() {
    let p = ProjectDir::new();
    p.write("config.fusion", "pub static mut request_count = 0\n");
    p.write(
        "main.fusion",
        "from config import request_count\nmain:\n    print(request_count)\n",
    );
    let error = fusion::compile_project(p.entry()).expect_err("bare import must be rejected");
    assert!(
        error.contains("static mut") && error.contains("config.request_count"),
        "unexpected diagnostic: {error}"
    );
}

#[test]
fn immutable_static_may_be_imported_by_bare_name() {
    let p = ProjectDir::new();
    p.write("config.fusion", "pub static VERSION = 7\n");
    p.write(
        "main.fusion",
        "from config import VERSION\nmain:\n    print(VERSION)\n",
    );
    let program = fusion::compile_project(p.entry()).expect("project should compile");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    assert_eq!(interpreter.output().to_vec(), vec!["7"]);
}

#[test]
fn tasks_can_read_const_and_static() {
    let output = run_single_file(
        "const FACTOR = 3\nstatic OFFSET = 4\n\
         fn scale(x: num) -> num:\n    return x * FACTOR + OFFSET\n\
         main:\n    print(task_join(task_spawn(\"scale\", [2])))\n",
    );
    assert_eq!(output, vec!["10"]);
}

#[test]
fn tasks_get_a_clear_error_for_static_mut() {
    let program = fusion::compile_source(
        "static mut hits = 0\nfn bump() -> num:\n    hits += 1\n    return hits\n\
         main:\n    print(task_join(task_spawn(\"bump\", [])))\n",
    )
    .expect("program should compile");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut interpreter = fusion::interpreter::Interpreter::new();
        interpreter.execute(&program);
    }));
    let payload = result.expect_err("a task must not access static mut");
    let message = payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
        .unwrap_or_default();
    assert!(message.contains("static mut"), "unexpected panic: {message}");
}

#[test]
fn main_interpreter_still_reads_and_writes_static_mut() {
    let output = run_single_file(
        "static mut total = 10\nfn add(n: num):\n    total += n\n\
         main:\n    add(5)\n    add(7)\n    print(total)\n",
    );
    assert_eq!(output, vec!["22"]);
}
