# Language foundations: slices, read-only references, Option/Result methods

## Slices

`xs[a..b]`, `xs[a..]` and `xs[..b]` copy a range of an array or string (end exclusive). The parser
desugars them to the `slice(a, b)`, `slice_from(a)` and `slice_to(b)` methods, which also exist on
their own; `array_slice(xs, a, b)` is the function form. String bounds count characters.

* A slice is a **copy**: mutating it never affects the original. A borrowed view (zero-copy slice)
  needs the aliasing semantics that references do not have yet.
* Bounds must be numbers and are checked at runtime: negative bounds, `start > end` and `end > len`
  panic with a message naming the bounds and the length.
* `xs[..]` is rejected (a slice needs at least one bound).

## References

`&T` annotations and `&x` expressions are **read-only borrows**. `&x` evaluates exactly like `x`, and
a `&T` parameter checks as `T` (in the checker and at runtime). Because a borrow cannot be used to
mutate, passing by value and by reference are indistinguishable today, which is what makes this safe.

* `&mut T` and `&mut x` are rejected with a clear message: mutation through a reference needs
  aliasing semantics (the owner must see the change), which the value model does not have.
* There is no `*r` on borrows (it is not needed: `&x` is `x`).
* The native backend still lowers `&T` as a pointer type; this step covers the interpreter and the
  checker only.

## Option and Result methods

Method-style access dispatches to the existing builtins, so both spellings behave identically:

| Option | Result |
|---|---|
| `is_some`, `is_none`, `unwrap`, `expect(msg)` | `is_ok`, `is_err`, `unwrap`, `unwrap_err`, `expect(msg)` |
| `unwrap_or(x)`, `unwrap_or_else(f)` | `unwrap_or(x)`, `unwrap_or_else(f)` |
| `map(f)`, `and_then(f)`, `ok_or(err)` | `map(f)`, `map_err(f)`, `and_then(f)`, `ok()`, `err()` |

`map`, `and_then`, `map_err` and the `*_else` forms take a function value (a named function or a
lambda). Unknown methods are compile errors (`Option has no method 'x'`). New builtins:
`option_expect`, `option_ok_or`, `option_unwrap_or_else`, `result_ok`, `result_err`,
`result_expect`, `result_unwrap_or_else`, `array_slice`.

## Not done in this step

* **`?` in any expression position.** `?` still desugars at statement level; moving it into nested
  expressions needs evaluation-order rules (short-circuit operators, loop conditions).
* **Async execution.** `await` still joins an OS thread. A real executor, cancellation and typed
  handles are a design change, not an extension.
* **Mutable references and zero-copy slices** (see above).
* **Native backend** for any of the above.
