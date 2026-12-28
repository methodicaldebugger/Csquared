# Integer overflow policy

**Arithmetic never wraps silently.** Each backend either computes the exact result or fails loudly,
and wrapping or saturating behavior is always requested by name.

| | interpreter | native backend |
|---|---|---|
| `a + b`, `a - b`, `a * b`, `-a` on `num` | exact (promotes beyond 64 bits, up to the 128-bit range); a `num`-typed slot rejects a result outside `i64` | `i64` arithmetic with overflow detection: **traps** on overflow |
| `a / b` | panics on a zero divisor; promotes `i64::MIN / -1` | **traps** on a zero divisor and on `i64::MIN / -1` |
| beyond 128 bits (wide types) | panics (`Integer overflow in ...`) | not supported yet |

Explicit operations (64-bit semantics, available everywhere builtins run): `checked_add/sub/mul`
(an `Option<num>`, `None` on overflow), `wrapping_add/sub/mul` (two's complement wraparound) and
`saturating_add/sub/mul` (clamp to the `i64` range).

Consequences: any program that stays within `i64` behaves identically in both backends. A program
that overflows `i64` either gets an exact wide value in the interpreter (when untyped) or a range
error at a typed `num` boundary, and in the native backend a trap. The conformance suite compares
backends only on programs that stay within `i64`, and asserts the trap separately.

Not yet done: native lowering of the explicit operations, and range checks for narrower fixed-width
types (`i8`..`u32`) in native code, which are still lowered as `i64`.
