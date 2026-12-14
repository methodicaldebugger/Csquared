# C1.3a — Structured generic trait-bound arguments

## Scope

This first C1.3 slice removes the parser-only restriction on generic trait arguments in
parameter bounds and retains those arguments as structured `TypeExpr` values.

Examples accepted by the parser include:

```fusion
fn consume<T: Iterator<Item>>(value: T) -> T:
    return value

fn convert<T: Convert<Option<string>> + Printable>(value: T) -> T:
    return value
```

The AST stores each bound as its trait name, ordered type arguments, and source span.
Nested applications, tuples, arrays, references, and function types are represented by
the existing `TypeExpr` tree; the compiler does not reconstruct them from display text.

## Deliberate boundary

This slice is a syntax and metadata foundation, not complete generic-trait semantics.
Generic trait declarations, generic trait implementation headers, argument substitution
during trait implementation selection, and supertrait closure/obligation checking remain
for the following C1.3 slices. Until those are implemented, parsed generic bound arguments
must not be treated as proof that a matching generic trait implementation exists.

## Regression coverage

`tests/generic_bounds.rs` verifies that generic bound arguments (including nested
applications and multiple bounds) are parsed and retained structurally.
