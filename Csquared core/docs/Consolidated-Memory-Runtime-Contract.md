# Csquared — Consolidated Memory Runtime Contract

**Milestone:** B1 — Memory Architecture  
**Status:** Consolidated design draft; implementation is not authorized by this document alone  
**Scope:** Interpreter/native memory semantics, native allocation, object representation, rooting, cleanup, and foreign-memory boundaries.

## 1. Goals

Csquared owns its language-level memory contract. The collector is an implementation detail behind a Csquared-owned runtime API.

The architecture must provide:

1. Reachability-based lifetime for ordinary managed objects.
2. Deterministic cleanup through `defer`.
3. Explicit ownership rules at foreign-function boundaries.
4. Consistent observable language semantics across interpreter and native backends.
5. A safe migration path from the existing native arena and reference-counting implementation.

Garbage collection must not replace deterministic cleanup or foreign-resource ownership.

## 2. Approved architectural decisions

The following decisions have been accepted:

| Area | Decision |
|---|---|
| Native collector | BDWGC behind a Csquared-owned memory API |
| Initial collection | Conservative scanning |
| Object movement | Non-moving |
| Interpreter memory | Remains Rust-owned |
| Native migration | Incremental; legacy allocation remains available during transition |
| Task model | Share-nothing initially |
| Ordinary object lifetime | Reachability-based after migration |
| User finalizers | No arbitrary Csquared code |
| Arrays | Homogeneous and statically typed |
| Tuples | Fixed-length and potentially heterogeneous |
| Collection representation | Arrays and tuples have separate logical representations |
| Managed references | Must remain visible as actual pointer fields in scanned memory |
| Integer-encoded pointers | Must not be used as persistent managed-reference storage |

## 3. Memory runtime API

Compiler-generated code must call the Csquared memory runtime rather than BDWGC directly.

The proposed interface is:

| Operation | Contract |
|---|---|
| `fusion_mem_init()` | Initialize the selected memory backend. Repeated initialization is harmless. |
| `fusion_mem_alloc(bytes)` | Allocate zero-initialized, pointer-containing storage. |
| `fusion_mem_alloc_atomic(bytes)` | Allocate zero-initialized storage that contains no managed pointers. |
| `fusion_mem_collect()` | Request collection for diagnostics and testing. |
| `fusion_mem_register_thread()` | Register a native thread when required by the backend. |
| `fusion_mem_unregister_thread()` | Unregister a thread previously registered by Csquared. |
| `fusion_mem_register_roots(start, end)` | Register an external memory range containing managed references. |
| `fusion_mem_unregister_roots(start, end)` | Remove a previously registered root range. |

These names describe the proposed ABI; they are not a claim that every symbol is already implemented.

The contract must additionally specify allocation failure, zero-size allocation, alignment guarantees, collection during allocation, and thread-registration errors.

An aligned-allocation operation may be added if the layout audit establishes a requirement beyond the base allocator guarantee.

## 4. Allocation categories

Every native allocation site must be classified.

### Pointer-containing allocations

Use scanned memory for allocations that may contain managed references:

- Structs and enums.
- Enum payloads.
- Tuples.
- Reference-bearing arrays.
- Closure environments.
- String descriptors.
- Task state and runtime nodes.

### Atomic allocations

Atomic memory is appropriate only for data that provably contains no managed pointers, such as UTF-8 byte buffers.

A container must not be allocated atomically merely because its current contents happen to be scalar values.

### Static and foreign storage

- String literals may remain immutable static globals.
- Foreign allocations remain governed by their foreign allocator and ownership contract.
- Native stack storage is covered by the platform's validated stack/register root-discovery mechanism.
- External pointer-containing memory must be registered as roots or represented through explicit handles where necessary.

## 5. Object representation

### 5.1 General rules

1. Managed references must be stored in ordinary pointer-sized, collector-visible fields.
2. Managed pointers must not be hidden in integer encodings, packed bit fields, encrypted values, or unregistered external buffers.
3. Managed objects remain non-moving.
4. Pointer-containing allocations must be scanned.
5. Atomic allocation is reserved for pointer-free payloads.
6. Existing reference-count/destructor headers may remain during migration but are not the permanent GC object header.
7. LLVM-generated layouts and runtime allocation helpers must agree on size, offsets, and alignment.

### 5.2 Arrays

**Approved language-level policy:** arrays are homogeneous and statically typed.

An array contains elements of one element type. Its logical length is dynamic, and its capacity supports growth.

A candidate descriptor is:

```llvm
%FusionArray = type {
    i64, ; length
    i64, ; capacity
    ptr  ; backing storage
}
```

This is a conceptual proposal, not yet an approved ABI layout.

Backing storage must be appropriate to the element type:

- Scalar elements use their native scalar representation.
- Managed-reference elements use actual pointer fields.
- Callable elements preserve both callable entry and environment pointers.
- Other pointer-bearing element types remain collector-visible.

The precise element layouts, alignment, growth strategy, and allocation classes remain to be specified.

### 5.3 Tuples

**Approved language-level policy:** tuples are fixed-length and may contain heterogeneous element types.

The current implementation uses one `i64` slot per element and encodes pointers using `ptrtoint`. This is not acceptable as the permanent GC representation.

The replacement must ensure that every managed reference is visible to conservative scanning.

The exact replacement slot representation remains open. A universal tagged slot is not required by this contract and must not be adopted without demonstrating that it is preferable to typed or otherwise pointer-visible storage.

### 5.4 Structs

The current native backend emits named LLVM struct types with fields represented by their corresponding LLVM storage types.

Existing typed pointer fields are already compatible with the pointer-visibility objective.

The audit must establish exact size, alignment, and field offsets for each supported target. Structs containing managed references require scanned allocation.

### 5.5 Enums

The current native representation uses an `i32` discriminant and a pointer to a separately allocated payload record.

Both the enum object and pointer-bearing payloads require scanned allocation.

The active variant determines the logical payload, but conservative scanning may encounter the complete payload allocation. Any future precise-scanning scheme must account for variant layouts.

### 5.6 Closures

The current callable representation is:

```llvm
%FusionCallable = type { ptr, ptr }
```

The fields represent the function entry and closure environment.

The function entry is a code pointer. The environment pointer is a managed reference and must remain visible.

Closure environments contain captured values and must use scanned storage whenever captures may contain managed references.

The existing reference-count/destructor prefix is transitional and must not be mistaken for a permanent GC header.

### 5.7 Strings

The current source establishes:

- Native string literals are immutable private LLVM global byte arrays.
- The native literal value is a pointer into static storage.
- Interpreter strings are Rust-owned `String` values.
- Native dynamic-string representation is not fully established by the allocation inventory.

The architectural direction is a managed descriptor referring to UTF-8 bytes. The byte buffer may use atomic allocation; the descriptor must be scanned if it contains the buffer pointer.

A candidate descriptor is:

```llvm
%FusionString = type {
    ptr, ; UTF-8 byte buffer
    i64, ; byte length
    i64  ; capacity
}
```

This is not yet a binding ABI decision.

String length and capacity are measured in bytes. Immutable literal storage must never be modified.

The migration must define how existing bare literal pointers coexist with any future descriptor-based representation.

## 6. Rooting and collection visibility

The collector must be able to discover every live managed reference.

The initial strategy is conservative scanning, subject to validation on each supported target.

Requirements:

- Validate native stack and saved-register discovery.
- Validate static and global pointer visibility.
- Keep closure captures and task state in scanned allocations or explicit roots.
- Register external pointer-containing memory when normal root discovery does not cover it.
- Do not assume a pointer held only in an unregistered foreign thread or opaque integer remains reachable.
- Validate that compiler optimization does not make live references invisible during collection.

### Threads and tasks

The initial task model remains share-nothing.

Any native thread that can allocate or hold managed pointers across collection must be registered as required by the selected BDWGC configuration.

Runtime-created native threads must use Csquared wrappers that pair registration and unregistration across all exit paths.

Shared-heap tasks require a separate concurrency and synchronization design and are outside this milestone.

## 7. Interpreter relationship

The interpreter remains Rust-managed during initial native GC integration.

Rust-owned strings, vectors, maps, nominal values, and other `Value` structures must not be passed to BDWGC as if they were Csquared-managed allocations.

The physical memory representations may differ, but observable language behavior must remain consistent.

## 8. `defer` and deterministic cleanup

`defer` is independent of tracing GC.

Approved starting rules:

1. A deferred expression belongs to the innermost active lexical scope.
2. Deferred expressions execute in last-in, first-out order.
3. Each registered deferred expression executes exactly once when its scope exits.
4. Scope exits include normal fallthrough, `return`, `break`, `continue`, and `?` propagation where supported.
5. Inner scopes clean up before outer scopes.
6. Deferred expressions execute while the scope's local bindings are still available.
7. A cleanup failure must not silently prevent the remaining deferred expressions from executing.

**Still requiring a precise policy:** how cleanup failures are reported, especially when cleanup itself panics during an existing panic/unwind. The implementation must choose a fatal or aggregation policy and define how the original failure is preserved.

The interpreter currently implements LIFO cleanup on ordinary `Flow` exits. Native lowering requires cleanup-CFG handling for every applicable control-flow edge.

GC finalizers must never execute arbitrary Csquared `defer` expressions or user code.

## 9. Foreign-memory boundaries

Existing pointer ownership contracts remain authoritative:

| Contract | Meaning |
|---|---|
| `Borrowed` | The receiver may use the resource only within the documented borrow lifetime. |
| `Owned` | The receiver must release the resource using its declared destructor. |
| `Consumed` | Ownership transfers to the callee according to the declared ABI contract. |
| `Unspecified` | Ownership must not be inferred. |

Additional rules:

- Foreign code must not free GC-managed allocations.
- Foreign code retaining a Csquared pointer must retain an explicit root or handle for the entire retention period.
- Foreign-owned pointers are not automatically GC-managed.
- GC finalizers do not replace explicit foreign-resource release.
- Files, sockets, locks, and foreign handles require deterministic cleanup.

## 10. Migration strategy

The existing arena, aggregate reference counts, and callable retain/release must not all be removed in one change.

Required migration order:

1. Finalize the memory API and standalone runtime tests.
2. Integrate and validate the BDWGC adapter.
3. Validate thread registration and explicit roots.
4. Migrate one native allocation family at a time.
5. Preserve legacy cleanup for allocations that have not migrated.
6. Never mix GC ownership and manual-free ownership for the same allocation.
7. Remove ordinary reference counting only after the relevant references are collector-visible and migration tests pass.
8. Keep foreign-resource cleanup and `defer` deterministic throughout.

## 11. Verification requirements

The project must maintain separate test categories.

### Cross-backend conformance

Run the same source fixtures through interpreter and native backends and compare:

- Output and exit status.
- Integer overflow and division behavior.
- `Option`, `Result`, and `?` propagation.
- `defer` order and exactly-once behavior.
- Closure capture and escape behavior.
- Aggregate aliasing and mutation.
- Task isolation and documented communication.

### Native collector tests

Test:

- Reachable-object survival across forced collections.
- Unreachable-object reclamation where observable.
- Nested collections.
- Struct and enum references.
- Closure captures.
- Pointer-bearing arrays and tuples.
- Global roots.
- Stack/register roots.
- Registered worker threads.
- External roots and foreign handles.

Collector timing and reclamation observations must not be used as cross-backend language-conformance requirements.

## 12. Outstanding decisions and exit criteria

B1 is not complete until the following are resolved or explicitly deferred:

- Exact BDWGC configuration and thread registration for each supported platform.
- Allocation failure and zero-size semantics.
- Maximum alignment and aligned-allocation requirements.
- Exact array backing layouts.
- Exact tuple storage representation.
- Dynamic native string representation and literal compatibility.
- Target-specific LLVM data layout, size, and alignment.
- Slice/reference representation and interior-pointer policy.
- Global root discovery for executables and shared libraries.
- Complete `defer` panic/unwind failure policy.
- Allocation-site classification and migration ownership boundaries.
- Cross-backend conformance harness and native collector stress tests.

**Implementation status:** This document records the intended architecture. It does not claim that BDWGC allocation, native `defer`, or the proposed new layouts have been implemented or verified.
