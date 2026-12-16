# C1.3c — Generic trait-bound satisfaction (Step 5)

## Behavior

A bound `U: Convert<string>` is satisfied only by a type with a matching implementation:

* `impl Convert<string> for StringBox` satisfies `Convert<string>` for `StringBox`.
* A type that implements only `Convert<num>` does **not** satisfy `Convert<string>`.
* A type with no implementation of the trait is rejected.
* `impl<T> Convert<T> for Any` satisfies `Convert<X>` for every `X`; the impl's own parameters bind
  consistently across its target type and its trait arguments.
* The bound's arguments are substituted before matching, from explicit call-site generic arguments
  and from types inferred out of the call's arguments (`fn relay<T, U: Convert<T>>` with `T = num`
  requires `Convert<num>`).
* Bounds on generic structs and enums (`struct Holder<T: Convert<string>>`) check trait arguments
  too. A type variable satisfies such a bound only when its own declaration proves the same trait
  with the same arguments (`fn keep<U: Convert<string>>(h: Holder<U>)`).
* Everything resolves through the module graph, so bounds, traits and impls may live in different
  modules; standalone programs use the same validator through a synthetic one-module project.

## Implementation

`validate_hir_generic_bounds` in `module_system.rs`. The nominal-only `has_trait_impl` became
`has_generic_trait_impl(trait, required_arguments, actual_type)`:

1. For each `impl Trait<Args> for Target`, resolve the implemented trait and require the same
   trait identity and argument count.
2. Match the impl's target pattern against the concrete type with `match_impl_pattern`, binding only
   the impl's own generic parameters (a type variable on the concrete side is rigid).
3. Match each impl trait-argument pattern against the required argument with the same bindings.

Required arguments come from `required_bound_arguments`: resolve the bound's `TypeExpr`s in the
declaring module's scope, substitute known bindings, and turn callee parameters that stayed
unresolved into `Unknown` (which matches anything), so an uninferable parameter never causes a
false rejection. `generic_parameter_has_bound` now compares trait arguments as well as the trait.

## Limits

* Call-site enforcement still checks only nominal argument types; a caller's own type variable
  passed to a bounded callee is not checked against its bounds.
* Trait impls exist only for user nominal types, so builtin types (`num`, `string`) never satisfy a
  user trait bound.
* Supertrait closure and signature equivalence between a trait and its impl remain separate work.
