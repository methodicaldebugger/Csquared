//! End-to-end test for the BDWGC finalizer path emitted by the native LLVM backend.
//!
//! This test is opt-in: set FUSION_GC_BACKEND=bdwgc and the three runtime-library
//! variables used by the native linker before running `cargo test`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const SOURCE: &str = r#"struct Probe:
    value: num

fn make_probe() -> num:
    probe = Probe(value: 41)
    values = [probe]
    alias = values
    values = [probe]
    return probe.value

fn increment(value: num) -> num:
    return value + 1

fn consume(callback: fn(num) -> num) -> num:
    return 42

fn make_closure() -> num:
    callback = increment
    wrapped = fn(value: num) -> num => consume(callback)
    callbacks = [wrapped]
    return 42

main:
    print(make_probe())
    print(make_closure())
"#;

fn find_clang() -> PathBuf {
    for variable in ["FUSION_LLVM_DIR", "LLVM_HOME"] {
        if let Some(directory) = env::var_os(variable) {
            let candidate = PathBuf::from(directory)
                .join("bin")
                .join(if cfg!(windows) { "clang.exe" } else { "clang" });
            if candidate.is_file() {
                return candidate;
            }
        }
    }

    let command = if cfg!(windows) { "clang.exe" } else { "clang" };
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path) {
            let candidate = directory.join(command);
            if candidate.is_file() {
                return candidate;
            }
        }
    }

    #[cfg(windows)]
    {
        let candidate = PathBuf::from(r"C:\llvm\bin\clang.exe");
        if candidate.is_file() {
            return candidate;
        }
    }

    panic!("could not find clang; set FUSION_LLVM_DIR or add clang to PATH");
}


fn instrument_generated_destructors(ir: &str) -> String {
    let mut output = String::with_capacity(ir.len() + 256);
    let mut pending_hook: Option<String> = None;
    let mut aggregate_count = 0usize;
    let mut closure_count = 0usize;
    let mut tuple_count = 0usize;

    for line in ir.lines() {
        if line.starts_with("define void @") {
            pending_hook = if line.contains("_Ffusion_tuple_drop_") {
                let hook = format!("fusion_test_note_tuple_drop_{}", tuple_count);
                tuple_count += 1;
                Some(hook)
            } else if line.contains("fusion_drop_struct_")
                || line.contains("fusion_drop_enum_")
            {
                aggregate_count += 1;
                Some("fusion_test_note_aggregate_drop".to_string())
            } else if line.contains("_drop(ptr %env)") {
                closure_count += 1;
                Some("fusion_test_note_closure_drop".to_string())
            } else {
                None
            };
        }

        output.push_str(line);
        output.push('\n');

        if line.trim() == "entry:" {
            if let Some(hook) = pending_hook.take() {
                output.push_str("  call void @");
                output.push_str(&hook);
                output.push_str("()\n");
            }
        }
    }

    assert_eq!(aggregate_count, 1, "fixture should emit one aggregate destructor");
    assert_eq!(closure_count, 1, "fixture should emit one closure-environment destructor");
    assert_eq!(
        tuple_count, 3,
        "fixture should emit three tuple destructors"
    );

    let declarations = concat!(
        "declare void @fusion_test_note_aggregate_drop()\n",
        "declare void @fusion_test_note_closure_drop()\n",
        "declare void @fusion_test_note_tuple_drop_0()\n",
        "declare void @fusion_test_note_tuple_drop_1()\n",
        "declare void @fusion_test_note_tuple_drop_2()\n",
        "declare void @fusion_test_collect_while_rooted(ptr)\n",
        "declare void @fusion_test_collect_and_assert()\n\n"
    );

    let first_definition = output
        .find("define ")
        .expect("LLVM output should contain a function definition");
    output.insert_str(first_definition, declarations);

    output = collect_while_factory_locals_are_rooted(&output, "make_probe", "alias");
    output = collect_while_factory_locals_are_rooted(&output, "make_closure", "callbacks");

    let main_start = output
        .find("define i32 @main() {")
        .expect("LLVM output should contain main");
    let main_end = output[main_start..]
        .find("\n}")
        .map(|offset| main_start + offset)
        .expect("main should terminate");
    let main_body = &output[main_start..main_end];
    let ret = main_body
        .rfind("  ret i32 0")
        .map(|offset| main_start + offset)
        .expect("main should return i32 0");

    output.insert_str(ret, "  call void @fusion_test_collect_and_assert()\n");
    output
}


fn collect_while_factory_locals_are_rooted(
    ir: &str,
    function_fragment: &str,
    root_local_fragment: &str,
) -> String {
    // Csquared encodes source identifiers as hexadecimal in LLVM symbols.
    let encoded_fragment = function_fragment
        .as_bytes()
        .iter()
        .map(|byte| format!("{:02x}", byte))
        .collect::<String>();

    let root_slot = ir
        .lines()
        .find(|line| {
            line.contains(" = alloca ptr")
                && line.contains(&format!("local__F{}_", root_local_fragment))
        })
        .and_then(|line| line.split(" = ").next())
        .map(str::trim)
        .unwrap_or_else(|| panic!("LLVM output has no pointer local for {}", root_local_fragment))
        .to_string();

    let mut output = String::with_capacity(ir.len() + 256);
    let mut in_target = false;
    let mut found = false;
    let mut inserted = 0usize;

    for line in ir.lines() {
        if line.starts_with("define ") {
            in_target = line.contains(function_fragment)
                || line.contains(&encoded_fragment);
            found |= in_target;
        }

        if in_target && line.trim_start().starts_with("ret ") {
            output.push_str("  %fusion_test_live_root = load ptr, ptr ");
            output.push_str(&root_slot);
            output.push('\n');
            output.push_str(
                "  call void @fusion_test_collect_while_rooted(ptr %fusion_test_live_root)\n",
            );
            inserted += 1;
        }

        output.push_str(line);
        output.push('\n');

        if in_target && line.trim() == "}" {
            in_target = false;
        }
    }

    assert!(
        found,
        "LLVM output is missing function containing {} (encoded: {})",
        function_fragment,
        encoded_fragment
    );

    assert!(
        inserted > 0,
        "function {} has no return to instrument",
        function_fragment
    );

    output
}


fn required_file(variable: &str) -> PathBuf {
    let path = env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or_else(|| panic!("{} must be set for this test", variable));
    assert!(path.is_file(), "{} does not exist: {}", variable, path.display());
    path
}

fn bdwgc_include_dir(library: &Path) -> PathBuf {
    let candidate = env::var_os("FUSION_BDWGC_INCLUDE_DIR")
        .map(PathBuf::from)
        .or_else(|| env::var_os("BDWGC_ROOT").map(|root| PathBuf::from(root).join("include")))
        .or_else(|| {
            library
                .parent()?
                .parent()?
                .parent()
                .map(|root| root.join("include"))
        })
        .expect("could not infer BDWGC include directory; set FUSION_BDWGC_INCLUDE_DIR");
    assert!(candidate.join("gc.h").is_file(), "BDWGC gc.h is missing under {}", candidate.display());
    assert!(candidate.join("gc/gc_mark.h").is_file(), "BDWGC gc_mark.h is missing under {}", candidate.display());
    candidate
}

fn run_checked(command: &mut Command, description: &str) {
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("could not run {}: {}", description, error));
    assert!(
        output.status.success(),
        "{} failed\nstdout:\n{}\nstderr:\n{}",
        description,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn native_bdwgc_finalizers_run_generated_aggregate_and_closure_destructors() {
    if !env::var("FUSION_GC_BACKEND")
        .map(|value| value.eq_ignore_ascii_case("bdwgc"))
        .unwrap_or(false)
    {
        eprintln!("skipping native BDWGC finalizer integration test: FUSION_GC_BACKEND is not bdwgc");
        return;
    }

    let memory_runtime = required_file("FUSION_MEMORY_RUNTIME_LIB");
    let bdwgc_library = required_file("FUSION_BDWGC_LIBRARY");
    let bdwgc_include = bdwgc_include_dir(&bdwgc_library);
    let bdwgc_dll = if cfg!(windows) {
        Some(required_file("FUSION_BDWGC_DLL"))
    } else {
        env::var_os("FUSION_BDWGC_DLL").map(PathBuf::from)
    };

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should be after Unix epoch")
        .as_nanos();
    let directory = env::temp_dir().join(format!(
        "fusion-native-bdwgc-finalizers-{}-{}",
        std::process::id(),
        nonce
    ));
    fs::create_dir_all(&directory).expect("test directory should be created");

    let result = (|| {
        let ir_path = directory.join("finalizer_fixture.ll");
        let shim_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("native_bdwgc_finalizer_shim.c");
        let executable = directory.join(if cfg!(windows) {
            "finalizer_fixture.exe"
        } else {
            "finalizer_fixture"
        });
        let memory_include = Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime/memory");

        // Use the project compilation path so the fixture receives the same
        // HIR declaration identities and nominal-type resolution as real
        // Fusion projects. The single-file emit_llvm path does not construct
        // the module-level HIR identity map required by struct constructors.
        let source_path = directory.join("main.fusion");
        fs::write(&source_path, SOURCE).expect("Fusion fixture source should be written");
        let ir = fusion::emit_llvm_project(&source_path)
            .expect("Fusion project fixture should emit LLVM IR");

        // Keep the real release functions: the container finalizers must run
        // the generated tuple destructors, which in turn release their owned
        // aggregate and callable elements. Instrumentation observes each
        // generated destructor without changing ownership behavior.
        let ir = instrument_generated_destructors(&ir);
        for marker in [
    "define void @_Ffusion_tuple_drop_",
    "define void @_F",
] {
    for block in ir.split("define void ").skip(1) {
        if block.contains("fusion_callable_release")
            || block.contains("fusion_closure_env_release")
            || block.contains("_drop(ptr %env)")
        {
            eprintln!("\n--- DESTRUCTOR IR ---\ndefine void {}", block);
        }
    }
    let _ = marker;
}
        fs::write(&ir_path, ir).expect("instrumented LLVM IR should be written");

        let clang = find_clang();
        let mut link = Command::new(clang);
        link.arg("-O0")
            .arg("-I")
            .arg(memory_include)
            .arg("-I")
            .arg(bdwgc_include)
            .arg(&ir_path)
            .arg(&shim_path)
            .arg(&memory_runtime)
            .arg(&bdwgc_library)
            .arg("-o")
            .arg(&executable);
        run_checked(&mut link, "linking native Fusion finalizer fixture");

        if let Some(dll) = bdwgc_dll {
            let destination = directory.join(
                dll.file_name().expect("BDWGC DLL path should have a filename"),
            );
            if dll != destination {
                fs::copy(&dll, destination).expect("BDWGC DLL should be copied beside test executable");
            }
        }

        let output = Command::new(&executable)
            .output()
            .expect("native Fusion finalizer fixture should start");
        assert!(
            output.status.success(),
            "native Fusion finalizer fixture failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).lines().collect::<Vec<_>>(),
            vec!["41", "42"]
        );
        Ok::<(), String>(())
    })();

    let _ = fs::remove_dir_all(&directory);
    result.expect("native BDWGC finalizer integration should succeed");
}
