# Fusion roadmap

**Order: Phase B1 (memory architecture) → Phase C (language completion) → Phase B2 (runtime completion) → bootstrapping.**

Memory model: tracing GC for ordinary objects, `defer` for deterministic cleanup of files, sockets and locks, explicit ownership for foreign resources. GC and `defer` are separate mechanisms; neither replaces the other. Fusion owns the memory-runtime interface, object model and semantics, and reuses an existing collector (Boehm-Demers-Weiser) instead of writing one.

Status below is taken from the repository snapshot: interpreter and checker are far ahead of the native backend, so "native" items are called out separately.

---

## Phase B1 — Memory architecture (design, no migration)

Define how memory works before touching the compiler.

Authoritative contract: [`docs/phase-b1-memory-runtime-contract.md`](docs/phase-b1-memory-runtime-contract.md).

- [ ] **Runtime interface:** allocation, object header, roots, tracing and collection API, behind an abstraction that hides the collector.
- [ ] **Object layout:** requirements for strings, arrays, tuples, structs, enums and closure environments; interior pointers and future slices.
- [ ] **Rooting strategy:** stack slots, registers, module-level storage (`static mut`), closure captures, and task boundaries.
- [ ] **Foreign-memory boundary:** ownership rules for handles, and what finalizers may and may not do (no user code in GC finalizers).
- [ ] **`defer` semantics:** cleanup on every scope exit (return, `?`, `break`/`continue`, panic); the cleanup-CFG requirement the native backend currently lacks.
- [ ] **Decisions recorded:** share-nothing vs shared-heap tasks, conservative vs precise scanning, whether the interpreter's `Value` moves onto the same runtime.
- [ ] **Cross-backend conformance suite:** same programs on interpreter and native, compared output; a defined integer-overflow policy.

**Exit:** `docs/memory-architecture.md` plus the conformance harness. No GC in the build yet.

## Phase C — Language completion

Finish the essentials. Most items exist only in the interpreter today.

- [ ] **Traits and bounds:** bounds and `where` clauses, generic traits, supertraits, associated types, trait objects (vtables) for heterogeneous collections.
- [ ] **Generics:** bounds on generic structs, enums and impls; explicit specialization.
- [ ] **References and slices:** real semantics for `&`/`&mut` (syntax-only today), slices, `char` and `u8`, exact-width integers and `f32` in LLVM.
- [ ] **Option/Result and `?`:** method-style APIs instead of free functions; `?` in any expression position, not only statements.
- [ ] **Control flow:** `match` as an expression, labelled loops, lazy and user-defined iterators.
- [ ] **Collections:** O(1) `HashMap` (currently a `Vec` of pairs), sets, deques, `Hash`/`Eq`/`Ord` traits.
- [ ] **Async:** real executor and cancellation, typed channel and task handles (currently plain `num`), a synchronised cell for shared mutable state.
- [ ] **Globals:** `const` compile-time evaluability, the declaring-module-only write rule, native `static mut`, type aliases, field visibility.
- [ ] **Native parity:** closures and captured environments, custom operators, all pattern forms. (`defer` waits for Phase B2.)
- [ ] **Single compiler authority:** consolidate the legacy compatibility-AST checker and HIR so HIR is authoritative.
- [ ] **Standard-library foundations** on top of the above.

**Exit:** the interpreter and native backend accept the same language; the conformance suite from Phase B1 passes on both.

## Phase B2 — Runtime completion (BDWGC integration)

Implement the Phase B1 design.

- [ ] **Collector integration:** BDWGC behind the runtime interface; replaces the never-freed program-lifetime arena.
- [ ] **GC-aware allocation** for strings, arrays, tuples, structs, enums and closure environments.
- [ ] **Rooting:** stacks, globals and closures visible to the collector; thread registration for tasks.
- [ ] **LLVM integration:** generated programs use the same runtime as the interpreter.
- [ ] **Finalization rules** implemented as specified; foreign handles cleaned up deterministically, not by GC timing.
- [ ] **`defer`:** cleanup-CFG lowering in the native backend, matching interpreter behavior.
- [ ] **Migration:** move ordinary aggregates and closures off manual retain/release and clone-on-pass, gradually.
- [ ] **Hardening:** cyclic-graph leak tests, stress and long-running tests, memory-growth checks.

**Exit:** cyclic data structures are reclaimed, long-running native programs do not grow without bound, and `defer` works in both backends.

## Milestone 4 — Bootstrapping

Port the compiler to Fusion.

- [ ] **Prerequisites:** Phases C and B2 complete; HIR is the sole authority; stdlib covers files, processes, strings and collections needed by a compiler.
- [ ] **Port in stages:** lexer and parser first, then name resolution and type checker, then HIR lowering and LLVM emission.
- [ ] **Staged builds:** Rust compiler builds a Fusion-written compiler (stage 1), which builds itself (stage 2).
- [ ] **Verification:** stage 1 and stage 2 produce identical output on the test suite.

**Exit:** Fusion compiles itself reproducibly.

---

## After bootstrap

Foundry package-graph integration (dependency source roots, lockfiles, workspaces), Toolchain Orchestrator, plugins, interoperability, portability, and release stabilization.
