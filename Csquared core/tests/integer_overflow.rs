//! Integer overflow policy: arithmetic never wraps silently. Explicit operations choose the
//! behavior; the native backend traps on 64-bit overflow.

use fusion::llvm_backend::LLVMBackend;

fn run(source: &str) -> Vec<String> {
    let program = fusion::compile_source(source).expect("program should compile");
    let mut interpreter = fusion::interpreter::Interpreter::new();
    interpreter.execute(&program);
    interpreter.output().to_vec()
}

#[test]
fn explicit_checked_wrapping_and_saturating_operations() {
    let output = run(
        "main:
    let max = 9223372036854775807
    let min = 0 - max - 1
    print(checked_add(max, 1).is_none())
    print(checked_add(1, 2).unwrap())
    print(checked_sub(min, 1).is_none())
    print(checked_mul(max, 2).is_none())
    print(checked_mul(3, 4).unwrap())
    print(wrapping_add(max, 1))
    print(wrapping_sub(min, 1))
    print(wrapping_mul(max, 2))
    print(saturating_add(max, 1))
    print(saturating_sub(min, 1))
    print(saturating_mul(max, 2))
    print(saturating_mul(0 - max, 2))
",
    );
    assert_eq!(
        output,
        vec![
            "true",
            "3",
            "true",
            "true",
            "12",
            "-9223372036854775808",
            "9223372036854775807",
            "-2",
            "9223372036854775807",
            "-9223372036854775808",
            "9223372036854775807",
            "-9223372036854775808",
        ]
    );
}

#[test]
fn a_num_slot_rejects_a_value_beyond_64_bits() {
    // Untyped arithmetic is exact (see the wide integer tests), but storing the result in a `num`
    // is a range-checked boundary.
    let program = fusion::compile_source(
        "fn grow(a: num) -> num:
    return a + 1

main:
    print(grow(9223372036854775807))
",
    )
    .expect("program should compile");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut interpreter = fusion::interpreter::Interpreter::new();
        interpreter.execute(&program);
    }));
    assert!(result.is_err(), "returning 2^63 as a num must not succeed silently");
}

#[test]
fn native_integer_arithmetic_traps_instead_of_wrapping() {
    let program = fusion::compile_source(
        "fn compute(a: num, b: num) -> num:
    let sum = a + b
    let diff = a - b
    let product = a * b
    let quotient = a / b
    return -sum + diff + product + quotient

main:
    print(compute(7, 3))
",
    )
    .expect("program should compile");
    let ir = LLVMBackend::new()
        .emit_program(&program)
        .expect("program should lower");
    for intrinsic in [
        "@llvm.sadd.with.overflow.i64",
        "@llvm.ssub.with.overflow.i64",
        "@llvm.smul.with.overflow.i64",
    ] {
        assert!(ir.contains(intrinsic), "missing {intrinsic} in the emitted IR");
    }
    // Division traps on a zero divisor and on i64::MIN / -1.
    assert!(ir.contains("-9223372036854775808"), "missing the division overflow check");
    assert!(ir.contains("call void @llvm.trap()"));
}


#[test]
fn native_narrow_integer_types_emit_range_checks_at_typed_boundaries() {
    let program = fusion::compile_source(
        r#"fn narrow_parameter(value: i8) -> i8:
    let local: i16 = value
    return local

main:
    let signed: i8 = 127
    let unsigned: u16 = 65535
    print(narrow_parameter(1))
"#,
    )
    .expect("narrow integer program should compile");
    let ir = LLVMBackend::new()
        .emit_program(&program)
        .expect("narrow integer program should lower");

    // Signed i8/i16 bounds and unsigned u16 upper bound are checked while
    // values remain in i64 slots. The parameter and return boundaries are
    // checked as well as local initialization.
    assert!(ir.contains("icmp slt i64"), "missing signed lower-bound check");
    assert!(ir.contains("icmp sgt i64"), "missing signed upper-bound check");
    assert!(ir.contains("icmp ugt i64"), "missing unsigned upper-bound check");
    assert!(ir.matches("call void @llvm.trap()").count() >= 4);
}

#[test]
fn native_narrow_integer_assignment_rechecks_the_declared_local_type() {
    let program = fusion::compile_source(
        r#"main:
    let value: u8 = 1
    value = 256
    print(value)
"#,
    )
    .expect("narrow integer assignment should compile");
    let ir = LLVMBackend::new()
        .emit_program(&program)
        .expect("narrow integer assignment should lower");

    assert!(ir.contains("icmp ugt i64"), "assignment must check the u8 upper bound");
    assert!(ir.contains("255"), "u8 maximum must be encoded in the range check");
}
