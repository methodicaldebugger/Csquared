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

## Follow-up (C3): nested `?`, `task_join_timeout`, more stdlib

* **`?` in nested expressions.** The parser now hoists every `?` in the value of a declaration,
  assignment, `return` or expression statement, and in an `if` condition, at any nesting depth
  (`Ok(a()? + b()?)`, `f(x, g()?)`, `[a()?, b()?]`, `h()?.method()`). Evaluation order is
  preserved: when a later operand contains a `?`, earlier non-trivial operands are first spilled to
  temporaries, so side effects still run left to right and an early `Err` return skips whatever
  would have run after the failing operand. A `?` stays rejected where hoisting would change
  behavior: the right operand of `&&`/`||` (conditional), loop conditions (re-evaluated each
  iteration) and `elif` conditions (evaluated only when earlier ones fail).
* **`task_join_timeout(task, ms)`** waits up to `ms` milliseconds: `Some(result)` once the task
  finished (it is then joined), `None` on timeout (the task keeps running and can be joined later).
* **Arrays:** `concat(other)`, `index_of(value)` (an `Option<num>`), `join(separator)`.
  **Strings:** `is_empty()`, `repeat(n)`, `chars()`.

## Not done

* **Async execution.** `await` still joins an OS thread; there is no executor, no preemptive
  cancellation (`scope_cancel` is a cooperative flag) and no typed handles. That is a design change.
* **Mutable references and zero-copy slices.** Both need aliasing semantics. A candidate design for
  `&mut T` parameters is copy-in/copy-out (exclusive borrow, written back when the call returns).
* **Native backend** for references, slices, Option/Result methods, nested `?` and the new methods.
