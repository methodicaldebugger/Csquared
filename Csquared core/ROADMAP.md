# Csquared roadmap

**Order: Phase B1 (memory architecture) → Phase C (language completion) → Phase B2 (runtime completion) → Phase D (bootstrap) → Phase E/F (ecosystem and stabilization).**

Memory model: tracing GC for ordinary objects, `defer` for deterministic cleanup of files, sockets and locks, explicit ownership for foreign resources. GC and `defer` are separate mechanisms; neither replaces the other. Csquared owns the memory-runtime interface, object model and semantics, and reuses an existing collector (Boehm-Demers-Weiser) instead of writing one: *build the memory-management architecture, not the garbage collector.*

Status is taken from the repository and the project owner's test runs. The interpreter and type checker are far ahead of the native backend, so native gaps are listed separately. Detailed history lives in [`PHASE_STATUS.md`](PHASE_STATUS.md).

---

## Phase B1 — Memory architecture (design and groundwork, no migration)

Authoritative documents: [`docs/phase-b1-memory-runtime-contract.md`](docs/phase-b1-memory-runtime-contract.md) (contract and exit criteria) and [`docs/B1.3-Memory-Runtime-Implementation-Contract.md`](docs/B1.3-Memory-Runtime-Implementation-Contract.md) (API, layouts, rooting, threads, finalizers; §14 decision-closure proposal; Appendix A carries the approved decisions).

- [x] **B1.1 — Close the contract.** Contract written; the approved decisions are recorded (B1.3 Appendix A). Items still marked *proposed* in B1.3 §14 need explicit approval before B2.
- [x] **B1.2 — Allocation and layout inventory.** [`docs/memory-allocation-inventory.md`](docs/memory-allocation-inventory.md) plus the `docs/B1.2-*` source audits (allocation sites, stack and root liveness, generated calls, foreign boundaries and global roots).
- [~] **B1.3 — Roots and foreign boundaries.** Memory API and root frames implemented and reported in [`docs/B1.3a-Memory-API-Implementation-Report.md`](docs/B1.3a-Memory-API-Implementation-Report.md); typed tuple/array layouts, closure/enum verification, foreign boundary enforcement and the finalizer lifecycle (B1.3c–f) remain.
- [x] **B1.4 design — `defer` and integer arithmetic decisions.** Normative contracts: [`docs/defer-semantics.md`](docs/defer-semantics.md) and [`docs/integer-overflow-policy.md`](docs/integer-overflow-policy.md).
- [ ] **B1.4 implementation — `defer` conformance.** Implement all specified scope exits and cleanup-failure behavior; native lowering still requires cleanup CFG (`defer requires cleanup CFG lowering`).
- [ ] **Cross-backend conformance suite:** execute identical fixtures on interpreter and native and compare results/failure categories for checked integer arithmetic and `defer` behavior. The current interpreter `WideInt` fallback and native integer lowering must be reconciled with the selected checked policy.

**Exit:** the B1 acceptance criteria in the contract are met and the conformance harness runs. No GC in the build by default.

## Phase C — Language completion

Done (interpreter and type checker; the project owner confirmed the suite passing at each step):

- [x] **Generics and traits:** structured generic-parameter metadata, trait bounds and `where` clauses, generic traits with argument-aware satisfaction, bounds on generic structs/enums/impls, multiple and nested trait arguments, several instantiations of one trait per type (C1.1–C1.3e).
- [x] **Global storage:** `const`, `static`, `static mut`, visible to tasks (`static mut` fails clearly there); see [`docs/static-globals.md`](docs/static-globals.md).
- [x] **Slices and references:** copy slices `xs[a..b]`; read-only `&T`/`&x`; `&mut T` parameters via exclusive copy-in / copy-out; element assignment `xs[i] = v` at any depth.
- [x] **Option/Result:** method-style API (`is_some`, `unwrap_or`, `map`, `ok_or`, `and_then`, ...).
- [x] **`?` in nested expressions** with evaluation order preserved (see limits in [`docs/phase-c2-language-foundations.md`](docs/phase-c2-language-foundations.md)).
- [x] **Async foundations:** `task_join_timeout`; array `concat`/`index_of`/`join`; string `is_empty`/`repeat`/`chars`.

Open:

- [ ] **References, continued:** `&mut self` receivers, zero-copy (borrowed) slices, `&mut` in traits and function values. These need true aliasing semantics.
- [ ] **Traits, continued:** associated types and constants, supertraits, trait objects (vtables) for heterogeneous collections, `Hash`/`Eq`/`Ord`; bounds are not checked when a generic caller passes its own type variable to a bounded callee.
- [ ] **Types:** `char` and byte types as first-class types; exact-width integers and `f32` in the native backend (native lowers everything to `i64`/`double`).
- [ ] **Control flow:** `match` as an expression, labelled loops, lazy and user-defined iterators.
- [ ] **Collections:** `HashMap` is a vector of pairs (O(n) lookup); sets, deques, sorted maps; `m[k] = v` assignment.
- [ ] **Async:** a real executor with suspension, preemptive cancellation and typed task/channel handles (`await` currently joins an OS thread).
- [ ] **Single compiler authority:** make HIR authoritative and retire the legacy compatibility-AST path.
- [ ] **Native parity:** closures, custom operators, mutable globals, and every feature above are interpreter-only until lowered.
- [ ] **Standard-library foundations** beyond the helpers added so far.

**Exit:** the interpreter and native backend accept the same language and the conformance suite passes on both.

## Phase B2 — Runtime completion (full GC integration)

Implements the Phase B1 contract.

- [ ] **Collector integration:** BDWGC behind the runtime interface. Link and initialization plumbing exists behind `FUSION_GC_BACKEND=bdwgc` (B1.3 Appendix B) but no allocation site is migrated; the native heap is still a program-lifetime arena.
- [ ] **GC-aware allocation** for strings, arrays, tuples, structs, enums and closure environments.
- [ ] **Rooting:** stacks, globals and closures visible to the collector; thread registration for tasks.
- [ ] **LLVM integration:** generated programs use the same runtime as the interpreter.
- [ ] **Finalization rules** as specified; foreign handles cleaned up deterministically, not by GC timing.
- [ ] **`defer`:** implement the [`defer-semantics.md`](docs/defer-semantics.md) contract, including cleanup-CFG lowering in the native backend.
- [ ] **Migration:** move ordinary aggregates and closures off manual retain/release and clone-on-pass, gradually.
- [ ] **Hardening:** cyclic-graph leak tests, stress and long-running tests, memory-growth checks.

**Exit:** cyclic data structures are reclaimed, long-running native programs do not grow without bound, and `defer` works in both backends.

## Phase D — Bootstrap

Plan: [`docs/bootstrap.md`](docs/bootstrap.md).

- [ ] **Prerequisites:** Phases C and B2 complete; HIR is the sole authority; the standard library covers the files, processes, strings and collections a compiler needs.
- [ ] **Port in stages:** lexer and parser, then name resolution and type checker, then HIR lowering and LLVM emission.
- [ ] **Staged builds:** the Rust compiler builds a Csquared-written compiler (stage 1), which builds itself (stage 2); both produce identical output on the test suite.

**Exit:** Csquared compiles itself reproducibly.

## Phase E/F — Ecosystem and stabilization

Foundry package-graph integration (dependency source roots, lockfiles, workspaces), Toolchain Orchestrator, plugins, interoperability, portability, and release quality.
