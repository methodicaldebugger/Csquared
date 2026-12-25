# Csquared Integer Overflow and Arithmetic Policy

**Status:** Language design decision  
**Scope:** Integer operators and cross-backend observable behavior  
**Related:** [`memory-architecture.md`](memory-architecture.md), [`Consolidated-Memory-Runtime-Contract.md`](Consolidated-Memory-Runtime-Contract.md)

## 1. Goals

Integer arithmetic must have deterministic, backend-independent behavior. The interpreter and native backend must agree on result values and on whether an operation fails.

Csquared has fixed-width signed and unsigned integer types: `i8`, `i16`, `i32`, `i64`, `i128`, `isize`, `u8`, `u16`, `u32`, `u64`, `u128`, and `usize`. `isize` and `usize` are 64-bit in the current language ABI.

## 2. Chosen policy: checked arithmetic

Ordinary arithmetic on a fixed-width integer type is **checked**, not implicitly wrapping and not saturating.

For `+`, `-`, `*`, unary negation, and `/`:

- Compute the mathematical result.
- If the result is representable in the operand/result integer type, produce that result.
- If it is outside the type's range, raise the language's integer-overflow failure.
- Division by zero raises the language's division-by-zero failure.
- Signed minimum divided by `-1` is overflow.
- Unsigned negation is invalid unless the language's typing rules explicitly define an operation for it; it must not silently wrap.
- No operation may rely on LLVM's undefined or poison-producing overflow assumptions.

The checked rule applies at the declared fixed-width type. It is not acceptable for one backend to widen an operation and return a value that the other backend wraps or rejects.

### Examples

For `i8`:

```rust
let a: i8 = 127;
let b = a + 1; // integer-overflow failure; does not become -128
```

For `u8`:

```rust
let a: u8 = 255;
let b = a + 1; // integer-overflow failure; does not become 0
```

For signed division:

```rust
let a: i32 = -2147483648;
let b = a / -1; // integer-overflow failure
```

## 3. Wider intermediate arithmetic

An implementation may use a wider intermediate representation to detect overflow, but the observable result must still be checked against the declared integer type before it is committed.

The interpreter's current `WideInt` support is an implementation technique for exact intermediate calculations and literal representation; it does not authorize fixed-width values to grow beyond their declared type during ordinary arithmetic.

Untyped integer literal inference and the range accepted for a literal are governed by the type-inference rules. This document does not define a new default integer type. Once an expression has a fixed-width integer type, the checked rule above applies.

## 4. Explicit wrapping and saturating operations

Ordinary operators never wrap or saturate.

If the standard library later exposes explicit operations such as `wrapping_add`, `checked_add`, or `saturating_add`, each must be named explicitly and documented with the relevant integer type. Such APIs are separate from the semantics of `+`, `-`, `*`, and `/`.

## 5. Other arithmetic operators

This decision directly specifies addition, subtraction, multiplication, unary negation, and division. Remainder must follow the same zero-divisor and signed-minimum/negative-one overflow rules as division. Shift operators, if/when introduced, require a separate rule for negative or out-of-range shift counts and must not be inferred from LLVM defaults.

Comparisons do not overflow. Bitwise operations operate on the fixed-width bit pattern and do not raise arithmetic-overflow failures.

## 6. Failure behavior

Integer overflow and division by zero are language runtime failures, not silent wraparound and not compiler-process undefined behavior. Their exact diagnostic text may vary by backend, but the failure category and process/result behavior must match in conformance tests.

The native backend must emit checks before operations whose LLVM instruction could otherwise wrap, become poison, or trigger undefined behavior. A backend may use LLVM overflow intrinsics or equivalent explicit range checks. It must not attach `nsw`/`nuw` promises unless it has already proved the operation cannot overflow.

The interpreter must apply the same fixed-width range check. Promoting an intermediate to `WideInt` is permitted only as a means to detect overflow or to preserve an integer literal before its concrete type is selected.

## 7. Conformance cases

At minimum, run identical fixtures on the interpreter and native backend for:

- maximum plus one and minimum minus one for every signed width;
- zero minus one and maximum plus one for every unsigned width;
- multiplication overflow and non-overflow boundary cases;
- signed minimum divided by `-1`;
- division and remainder by zero;
- unary negation of the signed minimum;
- values that fit in `i128`/`u128` but not `i64`;
- comparisons and bitwise operations at boundary values.

Tests must compare both successful results and failure categories. Tests must not depend on backend-specific panic wording.

## 8. Implementation status

This is the selected language policy, not a claim that the current implementation conforms. The interpreter currently uses `WideInt` fallback when `i64` operations overflow, while the native backend's integer operations have historically used LLVM-width arithmetic. Both paths must be audited and brought into conformance with this checked policy before the feature is considered complete.
