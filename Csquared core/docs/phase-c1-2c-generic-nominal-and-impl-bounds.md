# Phase C1.2c — Bounds on generic nominal types and impls

## Goal

Enforce the trait bounds already recorded by the parser on generic structs, enums,
and impl declarations. This phase builds on C1.2b; it does not add new bound syntax.

## Required behavior

- A generic struct or enum application must satisfy every bound on the corresponding
  type parameter.
- The check applies to standalone and project compilation, explicit type annotations,
  inferred struct constructors, enum constructors, nested generic applications, and
  imported declarations.
- A generic type parameter may be used as an argument to a bounded nominal type only
  when the enclosing function, struct, enum, or impl metadata proves the same trait
  bound.
- Generic impl target patterns must be unified with the concrete receiver type at a
  method call. Bounds inherited from the impl header are then checked against the
  inferred impl-parameter substitutions.
- Generic nominal applications retain their structural receiver type through HIR call
  resolution without changing the compatibility nominal identity used by existing
  backend dispatch.

## Implementation notes

The parser and AST metadata support for struct, enum, and impl bounds predates this
phase. The project validator consumes that metadata and the structural `HirType`
representation. Standalone compilation supplies a synthetic one-module graph to the
same validator. Local/parameter inference supplies constructor substitutions; method
call resolution supplies impl-target substitutions. The native scalar ABI recognizes
an applied nominal type through its constructor representation, preserving the
existing pointer representation for generic nominal values.

Trait implementation matching is still nominal at this boundary. Fully specialized
matching for generic trait impls such as `impl<T> Printable for Wrapper<T>` remains a
separate follow-up; this milestone enforces bounds on generic nominal declarations and
inherent/trait impl method targets using the receiver's inferred type arguments.

## Regression coverage

`tests/modules.rs` adds positive and negative cases for generic struct bounds, generic
enum bounds, imported generic structs, and bounded generic impl receivers. Existing
C1.2b call-site and bounded-method tests remain the regression baseline.

## Verification status

Implementation is in progress. This environment does not provide `cargo`, `rustc`, or
`rustfmt`; the new tests and Rust changes must be run through the repository's normal
Windows Cargo test workflow before this milestone can be marked complete.
