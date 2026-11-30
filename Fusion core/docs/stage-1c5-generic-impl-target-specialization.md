# Stage 1C.5 — Generic impl-target specialization

## Scope

This stage extends generic method specialization from a nominal receiver with a flat list of type variables to a structured impl-target pattern. The target annotation is retained as a complete `TypeAnnotation` and converted to the semantic `Type` tree for matching.

Supported form:

```fusion
struct Container<T>:
    value: T

impl<T> Container<Option<T>>:
    fn unwrap_or(self: Container<Option<T>>, fallback: T) -> T:
        match self.value:
            Some(value) => return value
            None => return fallback
```

The explicit impl parameter header (`impl<T>`) disambiguates type variables from concrete nominal type names in nested target arguments. The previous `impl Boxed<Item>` spelling remains supported; bare names in its target arguments are treated as impl parameters for compatibility.

## Semantic behavior

- The nominal constructor is used for method identity and dispatch lookup.
- The complete applied target pattern is retained separately as a semantic type.
- At a method call, the checker unifies that pattern against the concrete receiver type.
- The resulting substitutions are combined with method-level generic inference.
- Receiver, parameter, and return annotations are specialized recursively through arrays, tuples, built-in generic constructors, functions, and applied user-defined nominal types.
- A receiver that does not match the impl target pattern is rejected.
- Impl generic parameters are visible in methods but cannot shadow method-level generic parameters.

## Compatibility

- Existing `impl Stack<T>` and renamed `impl Stack<Item>` forms remain supported.
- AST and HIR continue to preserve the structured target annotation.
- Runtime values remain nominal; generic type arguments are still erased at runtime.
- Project method identities continue to use the nominal receiver identity, while the type checker applies the full target-pattern constraint.

## Current limitations

- Generic traits are not introduced here; a trait name before `for` must remain unparameterized.
- Multiple distinct specialized impl blocks defining the same method for one nominal constructor are rejected rather than silently selecting one. A later coherence/overlap stage must define that behavior.
- This stage does not add trait bounds or `where` clauses.
- No borrow/reference semantics are added.
