# Phase B1 — Memory Runtime Contract

**Status:** Architecture contract for review. This phase defines the runtime boundary and memory
semantics; it does not migrate compiler allocation sites or claim complete BDWGC integration.

This document is authoritative for the Phase B1 memory contract. The existing
[`memory-allocation-inventory.md`](memory-allocation-inventory.md) remains the source inventory of
current native allocation sites. Where current implementation differs from this contract, the
difference is a migration item, not an implicit change in language semantics.

## 1. Goals and boundaries

Fusion owns:
- the language-level reachability and lifetime guarantees;
- the memory-runtime ABI used by generated native code;
- object-layout and pointer-visibility requirements;
- root and thread-registration rules;
- the boundary between Fusion-managed memory and foreign-owned memory.

A collector is a backend implementation detail. The initial native collector is BDWGC. Compiler
and standard-library code must not call `GC_*` APIs or include BDWGC headers.

The initial interpreter continues to use Rust-owned `Value`, `String`, `Vec`, and map allocations.
The native runtime contract must not require the interpreter to allocate through BDWGC.

Three mechanisms remain distinct:

1. **Tracing reachability** keeps ordinary managed objects alive while reachable.
2. **Deterministic cleanup** (`defer`, explicit `close`/`release`, and ownership wrappers) releases
   resources at defined program points.
3. **Foreign ownership contracts** govern pointers whose allocation and destruction belong to
   another runtime or library.

GC timing must never be used as a correctness guarantee for closing files, sockets, locks, foreign
handles, or other externally visible resources.

## 2. Memory-runtime ABI

The public C ABI lives in `runtime/memory/fusion_memory.h`. Generated code calls only `fusion_mem_*`
functions. Backend-specific headers and symbols remain private to the backend implementation.

### 2.1 Required operations

| Operation | Contract |
|---|---|
| `fusion_mem_init()` | Initialize the selected backend. Repeated calls are harmless. Must complete before any managed allocation. |
| `fusion_mem_alloc(size_t bytes)` | Return zero-initialized, pointer-containing storage, aligned to at least `alignof(max_align_t)`. A zero-byte request is treated as one byte. Return `NULL` on allocation failure. |
| `fusion_mem_alloc_atomic(size_t bytes)` | Same size, initialization, alignment, and failure contract as `fusion_mem_alloc`, but the payload is guaranteed not to contain managed pointers and is not scanned by a tracing collector. |
| `fusion_mem_free(void *memory)` | Release storage according to the selected backend. System allocation is explicitly freed; tracing-GC allocation is not physically freed by this call. It is invalid to pass a pointer not returned by this runtime. |
| `fusion_mem_collect()` | Request a collection when the backend supports it. It is a diagnostic/testing operation, never required for ordinary program correctness. |
| `fusion_mem_backend_name()` | Return a NUL-terminated static-lifetime backend identifier. |
| `fusion_mem_register_finalizer(object, callback)` | Register a runtime-level, non-language finalizer for the allocation containing `object`. The callback receives the allocation base and client data. Registration failure or unsupported operation must be reported/diagnosable by the implementation rather than silently treated as a language-level destructor. |

The current header already exposes these operations. The finalizer API's return type and failure reporting
should be upgraded before it is treated as a stable public ABI; the present `void` signature cannot
report registration failure. That ABI adjustment is a B1 implementation follow-up and must be made
before B2 relies on finalizer registration as a correctness-critical operation.

### 2.2 Root and thread operations

The stable contract also requires these operations. They are specified here but are not yet present
in the current `fusion_memory.h` snapshot:

```c
typedef struct fusion_mem_root_token fusion_mem_root_token;

/* Register the calling native thread if it is not already registered by the runtime. */
int fusion_mem_register_thread(void);

/* Undo a registration acquired by the matching Fusion registration call. */
void fusion_mem_unregister_thread(void);

/* Keep every managed pointer in [start, start + bytes) visible to the collector. */
fusion_mem_root_token *fusion_mem_register_roots(void *start, size_t bytes);

/* Remove a previously registered range. NULL tokens are invalid. */
void fusion_mem_unregister_roots(fusion_mem_root_token *token);
```

For the initial C ABI, integer status `0` means success and nonzero means failure. Root registration
returns `NULL` on failure. A token identifies one registration, so overlapping ranges can be
registered and removed independently. The implementation must reject null starts and zero-sized
ranges, detect address-range overflow, and document whether duplicate registrations are supported.
A root range must remain allocated and at the same address until its token is unregistered.

Thread registration is runtime-owned. Fusion-created native threads must register before allocating
or retaining managed pointers and unregister on exit. The runtime must distinguish threads it
registered from threads already registered by the host/collector; it must not unregister a host-owned
registration. The exact BDWGC calls and Windows/Linux/macOS behavior are Phase B2 platform work.

### 2.3 Allocation invariants

- Both allocation functions return suitably aligned, zero-initialized storage.
- The allocator may trigger collection. Callers must therefore keep all values needed after the
  allocation visible in stack/register roots or registered root ranges before calling it.
- A successful allocation remains valid until it becomes unreachable and the collector reclaims it,
  or until it is explicitly released under a non-GC backend's ownership rules.
- `fusion_mem_free` is not a way to force early reclamation on a tracing-GC backend.
- Atomic allocation is a semantic promise by the caller: no managed pointer may be stored in the
  block, including encoded pointers or pointers hidden in integer fields.
- Alignment beyond `max_align_t` requires a separately specified aligned-allocation operation;
  callers must not assume arbitrary over-alignment.

## 3. Object-layout contract

### 3.1 General rules

1. Managed references are represented as ordinary pointer-sized pointer fields in scanned memory.
2. Do not encode managed pointers as integers, XOR them, compress them, or hide them in opaque
   byte buffers. A temporary integer conversion for arithmetic or ABI transport is not a persistent
   storage representation.
3. Heap objects are non-moving in the initial BDWGC implementation. Their addresses remain stable
   for the lifetime of the allocation.
4. Every pointer-bearing allocation uses the scanned allocator. Atomic allocation is restricted to
   pointer-free bytes or scalar buffers whose representation cannot contain a managed pointer.
5. The collector does not require every object to have a universal Fusion header. Headers are
   type/runtime-specific metadata and must not obscure pointer fields from conservative scanning.
6. Runtime helpers and LLVM must agree on field offsets, size, and alignment. Layout changes require
   tests that inspect both generated IR and runtime behavior.

### 3.2 Required family layouts

| Family | Required representation |
|---|---|
| String | A descriptor or value containing a visible pointer to UTF-8 bytes plus length/capacity metadata. The byte buffer may be atomic; the descriptor is scanned. Static literals may remain immutable globals. |
| Array | Scanned backing allocation. Element representation must preserve managed references as pointer fields, not persistent `ptrtoint` values. Length/capacity metadata must not be mistaken for references. |
| Tuple | Same pointer-visibility rule as arrays. Callable pairs and aggregate references must be represented in scanned fields or a documented scanned element layout. |
| Struct | Scanned object when any field can contain a managed pointer. Scalar-only special allocation is permitted only with a proven pointer-free layout. |
| Enum | Scanned object. Active payload references must remain visible. If a separate payload allocation is used, it is independently scanned when pointer-bearing. |
| Closure environment | Scanned allocation. Every captured managed pointer and callable environment pointer is stored in a visible pointer field. Code pointers are not heap roots. |
| Task/future state | Scanned allocation whenever it stores managed references, closures, task handles, or resumable frame state. |
| Slice/reference | Carries a base/backing pointer and bounds/offset. The base pointer must remain live; do not rely solely on an interior pointer as the only root. |

The current native tuple implementation stores pointer-like values in `i64` slots and maintains a
separate allocation list. That is a known mismatch with this contract. B2 must not declare tuple
storage fully GC-safe merely because a finalizer can be registered for its backing allocation.

### 3.3 Transitional headers

The current native aggregate and closure allocations use a 16-byte prefix containing an atomic
reference count and a destructor pointer. This is transitional compatibility metadata for the
existing retain/release implementation. It is not the permanent universal object header.

During migration:
- preserve the existing prefix and generated destructors until all corresponding allocation and
  reference paths have migrated together;
- never combine GC reclamation with a manual `free` of the same allocation;
- use an atomic claim of a destructor slot if both explicit release and a collector callback can
  race to perform the same internal cleanup;
- do not infer that a reference count is a tracing root or that reaching zero is the same as
  becoming unreachable.

The target ordinary-object model is tracing reachability without mandatory per-object reference
counts. Deterministic resource wrappers may still use explicit ownership and release.

## 4. Rooting and reachability

### 4.1 Native roots

The initial native strategy is conservative scanning, subject to target validation:

- **Stack and registers:** BDWGC must scan the active stack and saved register state for every
  registered thread. Generated native frames may contain pointers in `alloca` slots, spills, and
  registers.
- **Globals:** writable native globals that can hold managed pointers must be visible to BDWGC.
  Do not assume executable and shared-library data segments are all covered without target tests.
  Use explicit root registration when automatic global scanning is insufficient.
- **Heap objects:** scanned allocations recursively expose their pointer fields.
- **Foreign/native buffers:** pointer-containing memory outside the collector must be registered as
  a root range for exactly as long as it can retain managed pointers.
- **Closures and tasks:** captures and suspended task state must be in scanned allocations or
  explicit roots.
- **Slices:** keep the backing/base pointer live, not merely a derived address.

Conservative false positives may delay reclamation; they must not cause premature reclamation.
Integer-encoded pointers are not an acceptable way to obtain root visibility.

### 4.2 Safepoint and allocation rule

Collection may happen inside an allocation call. Before calling an operation that may allocate,
generated code must not leave the only live copy of a managed pointer in a location the collector
cannot scan. The initial implementation relies on BDWGC's conservative stack/register discovery;
B2 must test this under optimized builds on every supported target.

No compiler optimization or runtime helper may clear, overwrite, or hide a live root before its last
use. Tests must cover values kept live across nested allocations and foreign calls.

### 4.3 Threads and tasks

The initial task contract remains share-nothing: tasks do not share mutable managed objects unless
an explicit future shared-heap feature defines synchronization. A native thread that can allocate
or retain a managed pointer must be registered with the collector. Runtime-created threads must
use Fusion wrappers that pair registration and unregistration on every exit path.

A future shared-heap task model requires a separate memory-ordering, synchronization, cancellation,
and thread-lifetime design. It is not implied by this contract.

### 4.4 Interpreter roots

The interpreter remains Rust-managed. Rust-owned `Value` graphs are rooted by Rust ownership and
are not registered with BDWGC. No Rust `Vec`, `String`, `HashMap`, `Box`, or `Arc` is passed to the
native collector as if it were a Fusion-managed allocation.

## 5. Foreign-memory boundaries

### 5.1 Ownership meanings

| Contract | Meaning at the boundary |
|---|---|
| `Borrowed` | The receiver may use the value only within the documented borrow lifetime. It must not free it or retain it after that lifetime without a separate retain/root operation. |
| `Owned` | The receiver is responsible for releasing the resource with the declared destructor. The destructor must match the allocator/API that created it. |
| `Consumed` | Ownership transfers to the callee according to the declared ABI contract. The caller must not subsequently release or use the consumed resource unless the contract explicitly permits it. |
| `Unspecified` | Insufficient information for safe automatic ownership behavior. Do not infer that Fusion owns or may free the pointer. |

These meanings apply to foreign resources and opaque handles. They do not convert arbitrary foreign
pointers into GC-managed objects.

### 5.2 Passing Fusion pointers to foreign code

- A borrowed Fusion pointer may be passed for the duration of a call if the call cannot retain it
  beyond that duration.
- If foreign code stores a Fusion pointer, registers a callback that captures it, or uses it after
  the call returns, the integration must hold an explicit Fusion root/handle until the foreign code
  releases it.
- Foreign code must never free a Fusion allocation with `free`, `delete`, or another allocator.
- A pointer to GC-managed storage must not be exposed as an independently owned foreign allocation.
- Because the initial collector is non-moving, a rooted pointer remains address-stable; this does
  not remove the need to keep it rooted.

### 5.3 Returning foreign pointers to Fusion

A foreign pointer is not automatically scanned or managed. Its declared contract must state:
- who allocated it;
- whether Fusion may retain it;
- which function releases it, if any;
- whether the memory contains pointers to Fusion-managed objects;
- whether it is safe to call the destructor on the current thread and at the current time.

Foreign-owned pointer-containing memory that retains Fusion pointers requires explicit root
registration or a handle-based bridge. Prefer handles when the foreign API may copy, relocate, or
retain storage unpredictably.

### 5.4 Finalizer restrictions

Collector finalizers are internal runtime callbacks only. They must not:
- execute arbitrary Fusion code or `defer` blocks;
- call back into user code;
- block waiting for another thread;
- acquire locks whose ownership or ordering is not guaranteed;
- release a foreign resource unless that resource's API explicitly documents the finalizer context
  as safe and the operation is strictly internal/non-blocking.

The default policy is that foreign resources are closed deterministically through explicit APIs and
`defer`, never by collector timing. Internal aggregate finalizers may perform bounded, non-blocking
bookkeeping needed to detach internal managed references, but must be idempotent and safe under
unordered finalization.

## 6. Failure, collection, and cleanup policy

- Allocation failure returns `NULL` at the C ABI. Generated code must translate this into the
  language's defined allocation-failure behavior; it must not dereference a null allocation.
- Collection is nondeterministic and may be delayed by conservative false roots.
- A finalizer may run later than the object becomes unreachable, and finalizer order is unspecified.
- Finalizers must be registered at most once per allocation/callback policy and must claim their
  destructor atomically if explicit cleanup can also invoke it.
- `fusion_mem_free` on BDWGC storage does not promise immediate reclamation.
- `defer` is independent of collection. Its normative registration, LIFO, exactly-once, scope-exit,
  and cleanup-failure rules are specified in [`defer-semantics.md`](defer-semantics.md).
- The selected panic/unwind policy attempts all remaining actions and treats a cleanup failure
  during an existing unwind as fatal after the cleanup sequence. GC finalizers are never a fallback
  for skipped `defer` execution.

## 7. Current implementation gaps

The supplied source snapshot already has:
- a Fusion-owned C memory header with init, scanned/atomic allocation, free, collection,
  finalizer registration, and backend identification;
- system and BDWGC backend implementations;
- native finalizer integration tests and generated aggregate/container destructors;
- a first-pass native allocation inventory.

It does **not** yet establish full compliance with this contract:
- finalizer registration has no failure result;
- thread registration and explicit root-range tokens are not in the public memory ABI;
- tuple/array pointer-like slots are still integer-encoded and require a representation migration;
- the native allocator/LLVM integration still has transitional arena and ownership behavior;
- all writable globals, optimized stack/register roots, and foreign-retained pointer paths have not
  been validated across supported platforms;
- interpreter and native allocation representations remain different by design;
- native `defer` cleanup-CFG lowering remains outstanding.

The BDWGC backend currently contains temporary `REGISTER finalizer` diagnostic output. Remove it
before treating the backend as production-ready; diagnostics belong behind an explicit debug option.

## 8. Phase B1 exit criteria

Phase B1 is complete when:

- [ ] This contract is reviewed and accepted.
- [ ] Every native allocation family is classified and its pointer-bearing layout is specified.
- [ ] The public memory ABI's error, alignment, zero-size, collection, finalizer, thread, and root
  semantics are stable.
- [ ] The tuple/array integer-encoded pointer mismatch has an approved migration design.
- [ ] Stack/register, global, closure, task, and foreign root requirements are documented.
- [ ] Foreign pointer ownership and finalizer restrictions are consistent with the existing
  `ForeignPointerContract` model.
- [x] `defer` exit and panic/unwind semantics are specified in [`defer-semantics.md`](defer-semantics.md).
- [x] The fixed-width integer-overflow policy is specified in [`integer-overflow-policy.md`](integer-overflow-policy.md).
- [ ] The cross-backend conformance suite and collector-specific stress suite are clearly separated.

B1 is an architecture phase. It does not claim that B2 runtime integration is complete.
