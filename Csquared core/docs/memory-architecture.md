# Fusion memory architecture

**Status:** Milestone 1 design draft. This document records the proposed contract for the
interpreter and native backends. It does not integrate BDWGC or change allocation behaviour.

## 1. Goals and non-goals

Fusion owns the language-level memory contract and the runtime interface. A collector is an
implementation detail behind that interface. The initial native collector is BDWGC, but compiler
and standard-library code should not depend directly on BDWGC symbols or headers.

The design has five separate concerns:

1. **Memory reachability:** ordinary Fusion objects remain alive while reachable.
2. **Deterministic cleanup:** `defer` runs cleanup code at defined control-flow exits.
3. **Foreign ownership:** foreign resources follow explicit ownership contracts.
4. **Backend consistency:** interpreter and native programs have the same observable language
   semantics even if their physical allocators differ.
5. **Migration safety:** the existing native retain/release and program-lifetime arena remain
   available until the GC path is proven and ownership migration is complete.

This design does not make GC a substitute for `defer`, does not run arbitrary Fusion code from
collector finalizers, and does not promise deterministic object destruction.

## 2. Current implementation baseline

The current native LLVM runtime emits a `malloc`-backed linked allocation arena. Each allocation
is retained until `fusion_heap_cleanup` at program exit. Nominal aggregate and closure-environment
allocations have a 16-byte prefix containing an atomic reference count and a destructor pointer.
Releasing the last logical reference invokes the generated destructor, but does not physically
free that allocation; arena cleanup reclaims the storage later.

The native backend also emits retain/release operations for callable environments and nominal
aggregates. This is a transitional ownership system, not a tracing collector.

The interpreter stores runtime values in Rust-owned `Value` structures and uses its own scoped
environment. Its `defer` implementation records expressions in the current scope and evaluates
them in reverse registration order when that scope exits. The native backend currently rejects
`defer` because cleanup-CFG lowering is not implemented.

These differences are important migration constraints: the first GC integration should not
silently change the interpreter's storage representation or remove the native arena/refcount path.

## 3. Proposed memory-runtime boundary

Compiler-generated code should call a Fusion runtime API, not BDWGC directly. The initial logical
interface is:

| Operation | Contract |
|---|---|
| `fusion_mem_init()` | Initialize the selected memory backend before Fusion allocations occur. Safe to call once; repeated calls are harmless. |
| `fusion_mem_alloc(bytes)` | Allocate zero-initialized, pointer-containing storage with the alignment guaranteed by the runtime contract. |
| `fusion_mem_alloc_atomic(bytes)` | Allocate zero-initialized storage that contains no managed pointers and need not be scanned. |
| `fusion_mem_collect()` | Request a collection. This is a diagnostic/testing hook, not a correctness requirement for normal programs. |
| `fusion_mem_register_thread()` | Register a runtime-created thread with the collector when required by the selected backend. |
| `fusion_mem_unregister_thread()` | Unregister a thread previously registered by Fusion. |
| `fusion_mem_register_roots(start, end)` / `fusion_mem_unregister_roots(start, end)` | Expose non-stack memory ranges containing managed pointers when they are not covered by the collector's normal root discovery. |

These names describe the proposed ABI; they are not implemented symbols yet. The interface may
gain an aligned-allocation operation if the object-layout audit finds types whose alignment exceeds
the allocator's documented guarantee.

The API must document allocation failure behaviour, zero-size allocation behaviour, alignment,
thread-registration requirements, and whether collection may occur during allocation. The initial
BDWGC adapter should use the collector's documented allocation and thread APIs rather than
reimplementing them.

### 3.1 Pointer-containing versus atomic allocations

Use pointer-containing allocation for objects whose payload may contain managed references:
arrays of references, tuples, structs, enums, closure environments, task state and runtime nodes.

Use atomic allocation only for byte buffers and other payloads that provably contain no managed
pointers (for example, a UTF-8 byte buffer). A string value that points to such a buffer is itself
pointer-containing if represented as a heap object. Never use atomic allocation for a container
merely because its current test data happens to be scalar.

## 4. Object representation

The collector must be able to discover references stored in managed objects. The initial native
layout rules are:

- Heap objects containing references must store those references in ordinary pointer-sized,
  collector-visible fields.
- Avoid hiding managed pointers in integer encodings, encrypted values, unregistered external
  buffers, or custom packed bit fields.
- Keep object payloads stable and non-moving. BDWGC is non-moving, so pointers held by Fusion code
  and foreign adapters remain stable during collection.
- Strings consist conceptually of a managed string descriptor plus UTF-8 bytes. The byte buffer
  can use atomic allocation; the descriptor is pointer-containing if it stores the buffer pointer.
- Arrays, tuples, structs and enums use pointer-containing allocations unless a future precise
  descriptor-based allocator can prove that a particular layout has no managed references.
- Closure environments are ordinary managed objects. Captured managed references remain visible
  to the collector.
- A future slice/reference representation must keep the backing allocation reachable. Prefer a
  representation containing the backing/base pointer plus offset and length over relying solely on
  a derived interior pointer.
- Object headers must not require manual reference counts for ordinary GC-managed objects. During
  migration, the existing 16-byte refcount/destructor prefix remains valid for legacy allocations;
  it must not be assumed to be the permanent GC object header.

The exact native layouts for strings, arrays, tuples, structs, enums and closures must be inventoried
before switching each allocation site. The runtime must preserve ABI alignment and layout agreement
between LLVM-generated code and runtime helpers.

## 5. Rooting and collection visibility

The collector must see every live managed pointer. The initial BDWGC strategy is conservative
scanning, subject to validation on each supported target:

- Native stack slots and saved register state are expected to be discovered by the collector for
  registered threads.
- Static/global data containing managed pointers must be visible to the collector. Native
  `static` and `static mut` lowering must be tested rather than assumed to be rooted correctly.
- Managed objects are scanned according to their allocation kind: pointer-containing allocations
  are scanned; atomic byte buffers are not.
- Closure captures and task state must be stored in scanned managed objects or explicit roots.
- Any pointer-containing memory allocated outside the collector must be registered as a root range
  for as long as it can contain managed pointers.
- Foreign code must not retain a managed pointer beyond its documented lifetime unless that pointer
  is kept reachable through a Fusion-owned root/handle.

The compiler must not assume that a value held only in an unregistered foreign thread, external
native buffer, or opaque integer is visible to the collector.

### 5.1 Threads and tasks

The current task model is share-nothing: tasks run in separate interpreter instances, and the
native async implementation is not yet a resumable shared-heap task runtime. Preserve that model
for the initial GC integration.

Any native thread that can allocate or hold managed pointers across collection must be registered
with the collector as required by the BDWGC platform API. Thread creation and termination should go
through Fusion runtime wrappers so registration is not left to application code. A future shared-heap
task model must specify synchronization and thread registration before it is enabled.

## 6. Interpreter relationship

The initial GC integration targets native allocations. The interpreter's `Value` representation
remains Rust-owned in this milestone; its strings, vectors, maps and nominal values continue to use
Rust allocation and ownership.

This is an implementation difference, not a language-level semantic difference: programs must
observe the same values, lifetime guarantees for valid references, and deterministic `defer`
behaviour on both backends. A later audit may decide to move selected interpreter values onto the
Fusion memory runtime, but that is not a prerequisite for native BDWGC integration.

## 7. `defer` and deterministic cleanup

`defer` is independent of tracing GC. It is the language mechanism for deterministic cleanup of
files, sockets, locks, foreign handles and other resources whose release timing matters.

The normative language rules are in [`defer-semantics.md`](defer-semantics.md). In summary,
registration is lexical and deferred expressions execute LIFO, exactly once, on every applicable
scope exit (fallthrough, `return`, `break`, `continue`, `?`, and panic/unwind). Nested scopes clean
up inner-first, while their bindings are still alive. Expressions are evaluated at scope exit,
not snapshotted at registration.

Cleanup failure policy is also decided: on an ordinary exit, attempt all actions and then propagate
the first cleanup failure. During an existing unwind, attempt all remaining actions and terminate
fatally if a cleanup action also fails, preserving the original panic as primary. This policy must
be implemented consistently by the interpreter and native backend.

The interpreter currently drains deferred expressions in LIFO order on ordinary `Flow` exits.
The native backend needs cleanup-CFG lowering so each outgoing edge passes through the appropriate
deferred actions. The CFG design must account for loops, `break`/`continue`, `return`, match-arm
exits and `?`. See the conformance checklist in `defer-semantics.md`.

GC finalizers must not execute arbitrary Fusion `defer` expressions or user code. Collector timing
is nondeterministic and may occur on an unexpected thread. Foreign resources therefore require
explicit close/release operations, normally protected by `defer` or an ownership wrapper.

## 8. Foreign-memory boundary

Foreign pointers and handles remain governed by the existing interop pointer contracts:

- `Borrowed` values are not freed by Fusion and must not be retained past the foreign owner's
  lifetime without an explicit retain operation.
- `Owned` values require a known destructor/release function.
- `Consumed` values transfer responsibility to the callee according to the declared contract.
- GC-managed memory must not be passed to a foreign API that may free it with an unrelated allocator.
- A foreign API that stores a Fusion pointer must retain a documented Fusion root/handle for the
  full storage period.
- A foreign API returning a pointer into its own allocation must use its declared ownership and
  destructor contract; it is not automatically a GC object.

GC finalizers are not the mechanism for satisfying `Owned` or `Consumed` foreign pointer contracts.
Deterministic release remains explicit.

## 9. Migration strategy

Do not remove the current arena, aggregate refcounts or callable retain/release in one change.

1. Add the memory-runtime API and a standalone runtime test independent of the compiler.
2. Add a BDWGC adapter and verify reachable-object survival and unreachable-object reclamation.
3. Add thread registration and explicit-root tests on supported targets.
4. Route one native allocation family at a time through the runtime (start with a simple pointer-free
   buffer, then strings/descriptors, then aggregates and closure environments).
5. Preserve old retain/release behaviour for allocations not yet migrated. Do not mix GC ownership
   and manual-free ownership for the same allocation.
6. Once all references are collector-visible, remove ordinary aggregate/callable reference counting
   in separate, testable changes.
7. Keep foreign-resource cleanup and `defer` deterministic throughout the migration.

Every migration step needs native tests for survival across forced collections, reclamation of
unreachable objects where observable, interior/slice references, closure captures, globals, and
registered worker threads.

## 10. Conformance requirements

The interpreter and native backend must agree on observable program behaviour. The conformance
suite should execute the same source fixtures on both backends and compare:

- stdout and stderr (including stable diagnostic categories where exact wording is not portable);
- exit status and returned process result;
- checked integer overflow and division-by-zero behaviour, as specified in [`integer-overflow-policy.md`](integer-overflow-policy.md);
- `Option`/`Result` and `?` propagation;
- `defer` registration, exit coverage, LIFO/exactly-once execution, and cleanup-failure behavior;
- closure capture and escape behaviour;
- aggregate aliasing and mutation semantics;
- task isolation and documented cross-task communication.

The suite must distinguish language-level conformance from collector-specific stress tests. Forced
collection timing, heap size and reclamation observations belong in native runtime tests, not in
interpreter/native output comparisons.

## 11. Decisions and open questions

The following are the proposed initial decisions:

| Topic | Initial decision | Rationale / constraint |
|---|---|---|
| Collector | BDWGC behind a Fusion-owned adapter | Reuse the already-built collector; keep compiler independent of collector API. |
| Scanning | Conservative scanning initially | Fits BDWGC and avoids requiring precise stack maps from the current LLVM backend. |
| Object movement | Non-moving | Preserves native pointers and foreign ABI stability. |
| Task model | Share-nothing initially | Matches the current interpreter task model; shared mutable heaps require a separate concurrency design. |
| Interpreter `Value` | Remains Rust-owned initially | Avoids coupling interpreter representation to native allocation migration. |
| Finalizers | No arbitrary user code | Deterministic resources use `defer`/explicit ownership, not GC timing. |
| Native legacy arena | Retained during migration | Avoids mixing new GC ownership with current refcount/arena semantics. |

Still requiring explicit design review:

1. Exact BDWGC configuration and platform-specific thread registration on Windows, Linux and macOS.
2. Whether the runtime promises zero-initialized allocations or exposes separate cleared/uninitialized APIs.
3. Required maximum alignment and whether an aligned-allocation API is necessary.
5. Exact slice/reference representation and whether all supported targets enable BDWGC interior-pointer recognition.
6. How native global roots are handled for executables and shared libraries.
7. Whether future shared-heap tasks are in scope for the first stable release.

## 12. Milestone 1 exit checklist

Milestone 1 is complete only when:

- [ ] This architecture is reviewed and its open decisions are resolved or explicitly deferred.
- [ ] Every current native allocation site is classified as pointer-containing, atomic, or legacy.
- [ ] String, array, tuple, struct, enum and closure layouts are documented with size/alignment rules.
- [ ] Rooting is validated for stack, globals, closures and registered worker threads on supported targets.
- [x] `defer` semantics, including panic/error and cleanup-failure behavior, are specified in [`defer-semantics.md`](defer-semantics.md).
- [x] The integer-overflow policy is specified in [`integer-overflow-policy.md`](integer-overflow-policy.md).
- [ ] A cross-backend conformance harness verifies both policies.
- [ ] A standalone BDWGC runtime smoke test is specified (and later run) independently of Fusion compilation.

No compiler allocation site should be migrated to BDWGC until this milestone has been reviewed.
