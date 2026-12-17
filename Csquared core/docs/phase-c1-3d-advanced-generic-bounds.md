# C1.3d — Advanced generic-bound handling (Step 6)

Step 5 made bound satisfaction argument-aware. Step 6 covers the combinations and makes the
diagnostics uniform. Everything goes through `validate_hir_generic_bounds` in `module_system.rs`.

## Supported

* **Multiple simultaneous bounds.** `U: Convert<string> + Show` (inline or `where`) requires every
  bound; the first unsatisfied bound is reported. The same trait may be required more than once
  with different arguments (`Convert<string> + Convert<num>`): each is checked on its own. (Today no
  single type can satisfy both: the type checker allows one implementation of a given trait per
  type, because two instantiations would both define the same method. See Limits.)
* **Multiple trait arguments.** `Pairing<string, num>` requires an impl with the arguments in that
  order; `Pairing<num, string>` is a different requirement.
* **Nested arguments.** `Convert<Option<string>>`, `Convert<string[]>`, `Convert<Option<Option<..>>>`
  are matched structurally, to any depth.
* **Bounds that use other generic parameters.** In `fn relay<T, U: Convert<T>>(first: T, item: U)`,
  `T` is substituted from explicit generic arguments or inferred from the call's arguments before
  the bound is matched; nested uses (`Convert<Option<T>>`) work the same way. A parameter that cannot
  be inferred becomes a wildcard and never causes a false rejection.
* **Across modules.** Traits, impls, bounded functions and generic types may all live in different
  modules; bound arguments resolve in the declaring module's scope.

## One diagnostic

Call sites and generic type applications now share one message:

```
type 'model.Partial' does not implement trait 'model.Show' required by generic parameter 'U' of 'api.process' at call site (no implementation of 'model.Show' exists for this type)
type 'model.NumBox' does not implement trait 'model.Convert<string>' required by generic parameter 'T' of 'model.Holder' (it implements 'model.Convert' only as Convert<num>)
```

* It names the type, the trait with its (substituted) arguments, the parameter and the declaration
  that requires it, and `at call site` when the use is a call.
* The parenthesised reason separates a **missing** implementation ("no implementation of ... exists
  for this type") from an **incompatible** one ("it implements ... only as `Convert<num>`"), listing
  what the type does implement.
* Types render in source form (`Option<string>`, `num[]`, `model.Box<num>`) instead of debug output.
  The older "does not satisfy trait" wording for generic types is gone.

## Limits

* A type can implement a given generic trait only once. `impl Convert<string> for X` together with
  `impl Convert<num> for X` is rejected by the type checker as a duplicate method, since method
  lookup is keyed by type and method name. Supporting several instantiations needs method
  resolution that also considers the trait arguments, a separate design decision.
* Call-site enforcement still checks nominal argument types; a caller's own type variable passed to a
  bounded callee is not checked against its bounds.
* Only the first unsatisfied bound is reported.
* Trait impls exist only for user nominal types, so builtin types never satisfy a user bound.
