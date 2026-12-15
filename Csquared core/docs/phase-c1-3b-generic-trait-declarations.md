# Phase C1.3b — Generic trait declaration metadata (step 1)

This slice introduces generic type parameters on trait declarations and preserves
those parameters through AST parsing and HIR lowering.

Supported declaration shape:

```text
trait Convert<T, U: Printable>:
    fn convert(value: T) -> U
```

The AST and HIR retain the ordered parameter names and the same structured
`GenericParameter` metadata used by generic functions, structs, enums, and impls.
Bounds are recorded as metadata; this slice does not yet validate generic trait
obligations or substitute trait parameters into method signatures during trait
selection.

Generic trait arguments in `impl Trait<Args> for Target` are deliberately not
implemented in this step. That is the next parser/AST slice, followed by trait
registry and implementation matching changes.
