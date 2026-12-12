# Phase C1.1 — Structured generic-parameter metadata

## Scope

Generic parameters used to be bare `Vec<String>` names on functions, structs, enums and impls,
with no source position, no way to tell a method's own parameters from the ones its `impl`
contributed, and no place to attach bounds. This step adds structured per-parameter metadata to the
AST and HIR declarations. It does **not** parse or check bounds, `where` clauses or trait
generics; those arrive in C1.2 and attach to the same `GenericParameter` record.

## Representation

`ast::GenericParameter { name, index, kind, origin, span }`

* `kind`: `GenericParameterKind::Type` (the enum leaves room for const generics).
* `origin`:
  * `Declared`: written in `<...>` on the owning declaration.
  * `ImplInherited`: supplied by the enclosing `impl` and appended to a method's list by the parser.
    Method lists mix both kinds; this separates them.
  * `ImplTargetInferred`: inferred from bare names in a legacy `impl Boxed<Item>` target.
* `span`: the parameter name; for impl-inherited parameters, the impl's span for that parameter.

`Statement::{Function, Struct, Enum, Impl}` and `HirFunction` / `HirStatement::{Struct, Enum, Impl}`
gain `generic_parameter_metadata: Vec<GenericParameter>` beside the existing
`generic_parameters: Vec<String>`.

## Invariant

`generic_parameters` (names) stays the authoritative ordered list; every existing consumer is
unchanged. The metadata is an enrichment that may be empty or stale on synthesised or rewritten
declarations (derive expansion, trait default methods, module rewriting). HIR lowering therefore
never copies it blindly: `GenericParameter::from_names(names, recorded, fallback_span)` rebuilds a
complete list with exactly one entry per name, in order, keeping recorded origin and span when the
name matches. **HIR metadata is always complete and consistent with the names.**

## Behavior changes

* Duplicate generic parameters on a function are now a parse error (struct, enum and impl already
  rejected them); the message for all four is `Duplicate type parameter 'T'`.

## Not included

Bounds, `where` clauses, generic traits, associated types and explicit specialization
(C1.2 onward). The type checker and interpreter still read only `generic_parameters`; moving them
onto the metadata is a follow-up.
