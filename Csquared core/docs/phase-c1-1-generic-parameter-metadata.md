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

## C1.2a — bounds and `where` clauses (parsing only)

`GenericParameter` gains `bounds: Vec<GenericBound>`; a bound is a trait name plus span.

* Inline bounds: `fn show<T: Printable + Cloneable>(x: T)`; also on struct, enum and impl lists.
* `where` clauses (contextual keyword) on functions, structs, enums and impls:
  `fn f<A, B>(a: A) -> A where A: Printable, B: Cloneable:`. Each named parameter must be declared
  by the same declaration; bounds from both forms merge without duplicates.
* An impl's bounds are copied onto the inherited copy of the parameter in each method's metadata.
* HIR lowering preserves bounds through `GenericParameter::from_names`.

**Not enforced.** The parser records bounds; nothing resolves the trait names, checks that an
argument type implements them, or lets bounded code call trait methods yet. In multi-module
projects, trait names inside bounds are not rewritten by the module system. Generic trait bounds
(`T: Iterator<Item>`) are rejected with a clear error. A `where` clause on a method cannot yet name
a parameter that comes from its impl; put the bound on the impl instead.

C1.2b implementation is tracked in `phase-c1-2b-generic-bound-enforcement.md`: bound names resolve through module imports, call sites validate trait implementations, and bounded generic bodies can call methods declared by their bounds.

## C1.1 follow-up — consumers use the metadata

The places that decide which of a method's generic parameters are its *own* (the ones explicit
call-site arguments such as `value.convert<num>()` bind) no longer subtract the impl's names
themselves. They call `GenericParameter::own_names(names, metadata, impl_names)`, which uses the
recorded origin and falls back to name subtraction for any parameter the metadata does not cover.
This covers the three method-call inference paths in `module_system.rs` and the type checker's
impl-method candidates (`MethodImplCandidate.own_generic_parameters`). Behavior is unchanged; the
decision now has one owner, so bounds in C1.2b can hang off the same records.

C1.2c enforcement of generic struct, enum, and impl bounds is tracked in `phase-c1-2c-generic-nominal-and-impl-bounds.md`.
