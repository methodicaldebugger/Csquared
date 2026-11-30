# Stage 1C.7a — Runtime Generic Type Metadata

## Scope

This slice introduces runtime metadata for applied user-defined nominal types. It is
the foundation for specialized generic-method dispatch, but does not yet enable
multiple disjoint implementations of the same method.

## Runtime representation

`Value::Struct` and `Value::Enum` now retain `type_arguments: Vec<Type>` alongside
their nominal name and payload. Non-generic values use an empty vector. Generic
arguments are inferred from the values supplied to struct fields or enum variant
payloads, using the declaration's generic field types.

For example, constructing `Container(value: Some(7))` where
`Container<T>` stores a `T` records `Option<num>` as the concrete argument for
`Container`.

Runtime type reconstruction maps these values back to `Type::Applied`, including
nested applications. Runtime generic inference recursively handles arrays, tuples,
iterators, options, tasks, maps, results, and applied nominal types. An `unknown`
observation can be refined by a later concrete observation.

## Compatibility

- Existing non-generic structs and enums retain an empty type-argument vector.
- Value cloning and equality preserve and compare generic metadata.
- Struct field assignment preserves metadata.
- Existing Result values created by standard-library helpers remain valid and use
  empty metadata until their type arguments can be propagated through those helpers.
- Generic enum variants with no payload cannot infer their type arguments from
  runtime payloads alone; those arguments remain `unknown` in this slice.
- Legacy/deserialized values without metadata remain accepted permissively where
  the runtime cannot establish generic arguments.

## Not included yet

This slice does not yet change the interpreter's method registry or enable
multiple disjoint specialized implementations of one method. That requires
Stage 1C.7b to carry candidate impl-target patterns through static method
resolution and runtime dispatch, including contextual type information for
payload-free enum variants.

## Tests added

- Runtime reconstruction of applied struct and enum types.
- Inference of a generic argument from a nested `Option` value.
- Refinement of an initially unknown generic argument from a later concrete value.
