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

## Follow-up (C4): mutable references as exclusive copy-in / copy-out

`&mut T` is supported as a **function or method parameter type**, with `&mut place` at the call:

```
fn bump(counter: &mut num) -> num:
    counter = counter + 1
    return counter * 10

main:
    let n = 5
    let result = bump(&mut n)     # n is now 6, result is 60
```

A place is a variable, a field (`&mut p.x`) or an element (`&mut xs[i]`). The compiler rewrites both
sides, so the type checker, HIR and interpreter see ordinary values:

* **Callee:** a function with `&mut` parameters takes them by value and returns
  `(result, final value of each &mut parameter)`; every `return` is rewritten (a function without a
  declared result uses `true` as a placeholder).
* **Call site:** `bump(&mut n)` becomes `__call_0 = bump(n)`, `n = __call_0[1]`, and the expression's
  value `__call_0[0]`. The same hoisting as `?` keeps evaluation order, so it works nested in
  larger expressions (`bump(&mut n) + bump(&mut n)`) and `if` conditions.

Because the borrow is exclusive for the call, copy-in / copy-out behaves like a real reference,
with these differences and limits:

* The place is evaluated twice (read, then written back); the callee cannot see changes made to the
  same variable through another route (a `static mut`) until it returns.
* `&mut` must be written at **every** call: calling a `&mut` function without it yields the tuple.
* Not allowed: `&mut self` receivers, `&mut` in trait method declarations, function values and
  lambdas with `&mut` parameters, storing a borrow, borrows in the right operand of `&&`/`||`, in
  loop conditions or in `elif` conditions. `&mut T` anywhere else (fields, returns, locals) is a
  checker error.
* The compiled signature shows the tuple return type in diagnostics.

## Follow-up (C5): element assignment

`xs[i] = v` was accepted by the type checker but failed at runtime (`Invalid assignment target`). The
interpreter now supports it for arrays at any depth: `grid[i][j] = v`, `bag.items[i] = v` (an element
of an array held in a field) and `boxes[i].width = v` (a field of a struct held in an array). Each
assignment reads the container, replaces the element and stores the container back into its own
place. Out-of-range indices panic with the index and the length. Assignment into a `HashMap` by key
is not covered. With this, `&mut` borrows may name nested elements (`&mut grid[1][0]`,
`&mut bag.items[i]`).

## Follow-up (C6): `?` on Option, hash map indexing

* **`?` works on `Option` as well as `Result`.** The desugaring no longer hard-codes `Result`: it uses
  `try_failed(temp)` (true for `None` and `Err(_)`), `try_value(temp)` (the payload of `Some`/`Ok`) and
  `try_propagate(temp)` (the value to return early, the same `None` / `Err(e)`). The type checker
  rejects an operand that is neither an Option nor a Result, and requires the enclosing function to
  return the matching type (`Option` for an Option operand, `Result` for a Result operand).
* **Hash maps can be indexed.** `scores["ann"]` reads a value (a missing key panics with
  `key not found in map`) and `scores["ann"] = 5` inserts or replaces the entry, including through
  fields and array elements. Keys and values are type-checked against the map's type.

## Not done

* **Async execution.** `await` still joins an OS thread; there is no executor, no preemptive
  cancellation (`scope_cancel` is a cooperative flag) and no typed handles. That is a design change.
* **Zero-copy slices** (borrowed views) and `&mut self` receivers need true aliasing.
* **Native backend** for references, slices, Option/Result methods, nested `?`, mutable parameters
  and the new methods.
