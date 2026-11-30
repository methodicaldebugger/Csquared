# Stage 1C.6 — Generic impl coherence and overlap validation

## Purpose

This stage makes the compiler's current generic-impl dispatch boundary explicit and
prevents ambiguous method implementations from being silently selected.

## Implemented

- Impl target patterns are compared structurally, including nested applied nominal
  types, arrays, tuples, function types, and built-in generic constructors.
- Generic variables from separate impl declarations are alpha-renamed before
  overlap analysis. A spelling reused in two impl blocks does not make the variables
  identical.
- A pair of targets is considered overlapping when there is at least one possible
  concrete receiver type that matches both patterns.
- Repeated definitions of the same method for the same target are diagnosed as
  duplicate implementations.
- Overlapping target patterns for the same method are rejected with a dedicated
  coherence diagnostic.
- Disjoint specialized targets for the same method are also rejected for now with
  an explicit dispatch limitation. The interpreter currently dispatches methods by
  nominal type and method name, while generic type arguments are erased at runtime;
  accepting these declarations would risk selecting the wrong method body.

## Examples

These targets overlap and therefore cannot both define `inspect`:

```fusion
impl<T> Container<T>:
    fn inspect(self: Container<T>) -> num:
        return 1

impl<T> Container<Option<T>>:
    fn inspect(self: Container<Option<T>>) -> num:
        return 2
```

These targets are disjoint, but same-name runtime dispatch is not implemented yet:

```fusion
impl<T> Container<Option<T>>:
    fn inspect(self: Container<Option<T>>) -> num:
        return 1

impl<T> Container<Result<T, string>>:
    fn inspect(self: Container<Result<T, string>>) -> num:
        return 2
```

Different method names on separate impl targets remain independently registrable.

## Deferred

- Runtime type descriptors or another reliable mechanism for selecting specialized
  method bodies after generic erasure.
- Multiple disjoint same-name specialized implementations.
- Generic trait coherence, trait bounds, and `where` clauses.
- Cross-crate orphan rules and specialization priorities.

## Tests

`tests/generic_types.rs` includes regression coverage for nested overlapping patterns
with identically named variables and for disjoint same-name patterns that must not be
silently accepted.
