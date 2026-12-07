# Native Allocation-Site Inventory

**Source baseline:** `fusion-forchatgpt(9).zip`, file
`forchatgpt/llvm_backend.rs` (490 KB source snapshot).

**Purpose:** classify the native backend's current allocation families before introducing
BDWGC. This is an inventory, not an implementation patch. No allocation behaviour is changed.

## 1. Executive summary

The native backend currently has three physical allocation mechanisms:

1. A `malloc`-backed linked arena (`fusion_heap_alloc`) for nominal aggregates, closure
   environments, and boxed callable pairs. The arena frees all its nodes at program exit.
2. A separate `malloc`-backed linked list (`fusion_tuple_new`) for tuple/array slot storage.
   Its optional generated destructor releases callable and nominal-aggregate references before
   the slot block is freed at program exit.
3. LLVM stack storage (`alloca`) for local variables, ownership flags, foreach state, and
   temporary callable/aggregate slots. These are not heap allocations and rely on normal native
   stack/register root visibility if the collector is conservative.

String literals are emitted as private constant LLVM globals. They are static data, not currently
heap allocations. The backend's source contains three emitted `malloc` call sites: the arena
allocator, tuple allocator, and the arena allocator's own underlying allocation. (The declaration
is a fourth textual occurrence but not a call site.)

There is no BDWGC call or GC allocation API in this snapshot.

## 2. Allocation family table

| Family | Source location | Current physical storage | Payload may contain managed pointers? | Future GC class | Notes |
|---|---|---|---|---|---|
| Arena node | `llvm_backend.rs:888-900` | `malloc(bytes + 16)`; linked through `@fusion_heap_head` | Yes, depending on client | Pointer-containing for all mixed/general nodes; split atomic only if caller proves pointer-free | Central legacy allocator. The 16-byte arena prefix stores the next-node link as an integer-encoded pointer. |
| Closure environment | `:908-917`, call emitted at `:5140-5143` | Arena node with 16-byte refcount/destructor prefix | Yes: captures may include Fusion pointers and callable environment pointers | Pointer-containing | Captures use aligned offsets; callable captures get a generated destructor. Logical refcount zero invokes destructor, but storage remains in arena until exit. |
| Nominal struct object | helper `:488-519`; constructor call sites around `:5298-5329` | Arena node with 16-byte refcount/destructor prefix | Yes, fields can contain nested aggregates, callable pairs, and other pointers | Pointer-containing | Generated type-specific destructor releases callable and nested aggregate fields. |
| Nominal enum object | helper `:488-519`; constructor around `:5363-5375` | Same aggregate arena allocator | Yes: enum contains payload pointer and may contain pointer-bearing data | Pointer-containing | Enum destructor dispatches by discriminant. |
| Enum variant payload | constructor around `:5344-5361` | Arena node via `emit_heap_allocation_for_named_type` | Yes: payload fields may be pointers/callables | Pointer-containing | Currently allocated with a null destructor; the enclosing enum destructor is responsible for active payload cleanup. |
| Tuple/array backing slots | `:1033-1049`; emitted from HIR at `:2738-2817` and AST at `:5219-5283` | Separate raw `malloc`; separate linked list `@fusion_tuple_head`; 3-word header | Yes, but pointer-like values are packed into `i64` slots with `ptrtoint` | Pointer-containing, but representation should be audited | Header stores count, linked-list next pointer encoded as integer, and optional destructor pointer. Slots can encode aggregate pointers and pointers to boxed callable pairs. |
| Boxed callable pair in a container | HIR `:2791-2799`; AST `:5266-5274` | 16-byte `fusion_heap_alloc` node containing `%FusionCallable` | Yes: pair contains entry pointer and environment pointer | Pointer-containing | The entry pointer is code; environment may be a managed heap pointer. Current container slot stores pointer-to-box encoded as `i64`. |
| String literal bytes | `string_ptr` at `:1827-1848`; emitted as `@.strN` constants | LLVM private constant global `[N x i8]` | No managed pointers in the bytes | Static/immortal; no GC allocation | `align 1`; returned value is a pointer into static storage. No heap descriptor is created by this path. |
| Function-local slots | HIR and AST `alloca` emission, e.g. `:1927-1935`, `:3110`, `:3512`, `:3819`, `:4319`, `:4341`, `:4567` | Native stack | May hold managed pointers, callable pairs, or aggregate pointers | Stack roots, not heap allocation | Must be covered by BDWGC stack/register scanning on registered threads. |
| Foreach state | `:2550-2554` | Native stack (`alloca ptr`, `i64`, `i64`) | Collection slot holds tuple/array pointer | Stack roots | Collection pointer must remain visible for the full loop. |
| Temporary SSA values | Throughout emitted LLVM functions | LLVM SSA values/registers/spills | May hold managed pointers | Register/stack roots | Conservative collector must see saved registers and spills at collection points. |

Line numbers refer to the unmodified source file in the stated ZIP. They may shift as implementation proceeds.

## 3. Runtime helper details

### 3.1 Legacy arena: `fusion_heap_alloc`

`fusion_heap_alloc(bytes)`:

- Requests `bytes + 16` bytes from C `malloc`.
- Stores the old `@fusion_heap_head` link in the second 8-byte word, encoded as `i64`.
- Publishes the raw allocation as the new list head.
- Returns the user payload at byte offset 16.
- Does not clear the payload.
- Does not physically free individual nodes.
- `fusion_heap_cleanup()` walks the list and calls C `free` on every raw node.

Current clients:
- `fusion_closure_env_alloc` (`:908-917`);
- `fusion_aggregate_alloc` (`:971-980`);
- 16-byte callable-pair boxes emitted at `:2795` and `:5270`.

**GC implication:** do not simply replace `malloc` inside this helper with `GC_malloc` while retaining `fusion_heap_cleanup`'s `free` calls. The ownership and cleanup model must change together. The arena's integer-encoded link is also not a suitable long-term managed-object representation.

### 3.2 Closure environments

The closure environment adds a 16-byte logical header before the capture payload:

- offset -16: atomic reference count;
- offset -8: destructor function pointer;
- offset 0 onward: capture payload.

The allocation is currently made through the arena. Captures are loaded/stored using their LLVM types and offsets computed by closure capture layout. A generated drop function is emitted when callable captures are present (`:5114-5131`), and the environment header receives that destructor (`:5144-5148`).

**GC implication:** the capture payload must be pointer-containing. During a mixed migration, preserve the current logical ownership rules until all captured pointer families have migrated. The code pointer in a callable pair is not a heap root; its environment pointer is.

### 3.3 Structs, enums, and enum payloads

`emit_heap_allocation_for_named_type_with_destructor` computes the LLVM allocation size using a null GEP and allocates through `fusion_aggregate_alloc`. The aggregate allocator initializes the refcount and destructor header.

Struct construction stores each field using the LLVM field type. Enum construction allocates the enum object and, for payload-bearing variants, a separate payload object. The enum stores a pointer to that payload.

**GC implication:** struct objects, enum objects and payload blocks must all be scanned. Payload allocation cannot be atomic. Any future precise-scanning scheme needs type/layout descriptors and must understand the active enum variant.

### 3.4 Tuples and arrays

Both HIR and AST lowering call `fusion_tuple_new`. The allocation layout is:

| Offset from raw allocation | Contents |
|---:|---|
| 0 | `i64` element count |
| 8 | previous tuple-list node, encoded as `i64` |
| 16 | optional destructor function pointer |
| 24 onward | one `i64` slot per element |

The user-visible pointer points at offset 24. Each element is encoded into an `i64` slot:
- `i64`: stored directly;
- `i1`: zero-extended;
- `double`: bitcast to `i64`;
- `ptr`: `ptrtoint` to `i64`;
- `%FusionCallable`: boxed in a separate 16-byte arena node, then the box pointer is converted to `i64`.

The generated tuple destructor releases callable boxes and nominal aggregate references for the recorded slot indices. `fusion_tuple_cleanup` invokes that destructor and then calls `free` on the tuple block.

**GC implication:** this is the most significant representation issue in the current inventory. The backing block is outside the collector, its pointer-bearing slots are integer-encoded, and the list header also integer-encodes a pointer. Before migration, decide whether to:
1. allocate tuple storage as a scanned GC object and remove the separate manual-free list; and
2. change the slot representation to explicit pointer fields or provide a collector-supported scanned layout.

Do not assume conservative scanning of integer-encoded pointer values is a stable contract. Validate the collector's recognition rules and optimization behaviour if the representation is retained temporarily.

The boxed callable pair is another pointer-containing allocation. A simpler eventual layout may store `%FusionCallable` directly in a typed tuple element representation rather than allocating a separate box.

### 3.5 Strings

`string_ptr` interns each literal in `string_ids`, emits a private constant byte array, and returns a GEP into that global. Literal bytes are not GC-managed and have static lifetime.

This inventory does not establish how dynamically produced strings are represented: that requires following standard-library/runtime string operations outside `string_ptr` and is a separate required audit before string allocation migration.

## 4. Globals and roots

The backend emits:
- `@fusion_heap_head` and `@fusion_tuple_head`, both mutable global pointers for legacy allocation lists;
- interned string literals as private constant globals;
- supported Fusion global constants as LLVM `constant` definitions (initializer handling around `:1130-1176`).

The global constant path shown in this snapshot does not allocate mutable Fusion heap objects. `@fusion_heap_head` and `@fusion_tuple_head` are legacy bookkeeping roots, not a substitute for registering all Fusion globals.

Before enabling collection:
- inventory every global that can hold a managed pointer, including future mutable statics;
- determine whether BDWGC's platform data-segment scanning covers the generated executable and any relevant shared-library globals;
- explicitly register roots where automatic scanning does not cover them;
- remove or redesign the legacy linked-list roots when their allocations migrate.

## 5. Stack and temporary roots

The backend emits `alloca` for local slots and loop state. Managed pointers may also be present only in LLVM SSA values and machine registers between calls.

For conservative BDWGC integration, the runtime must validate:
- stack bounds and register capture on Windows/MSVC x64 first;
- thread registration for any runtime-created native thread;
- that collection can occur from allocation helpers without losing live pointers held in caller frames/registers;
- that compiler optimization does not make required pointers invisible at safepoints.

A stress test should keep an object reachable only through a local variable, force collection in a nested allocation, then use the object afterward. Repeat with closure environments, aggregate fields, foreach collection values and globals.

## 6. Interpreter allocations are out of scope for this native inventory

The interpreter uses Rust-owned `Value` structures and Rust containers/strings. Those allocations are managed by Rust's allocator and ownership model, not by the LLVM runtime helpers inventoried here.

The first BDWGC integration should therefore target native-generated programs only. Do not route interpreter `Vec`, `String`, `HashMap`, `Box`, or `Arc` allocations through BDWGC as part of this milestone.

This is an implementation boundary, not a difference in Fusion's observable language semantics.

## 7. Recommended migration order

The current layout makes a direct "replace every `malloc` with `GC_malloc`" change unsafe. Use the following sequence:

1. **Runtime API and smoke test:** add a Fusion-owned allocator adapter and verify it independently of the compiler.
2. **Pointer-free buffer experiment:** migrate one isolated allocation with no managed references, using atomic allocation only when the payload is provably pointer-free.
3. **Tuple/array redesign:** resolve integer-encoded pointers, linked-list bookkeeping and manual tuple cleanup before making collection backing storage GC-owned.
4. **Nominal aggregates:** migrate struct, enum and enum-payload allocations as scanned objects; preserve layout and destructor semantics during the transition.
5. **Closure environments:** migrate scanned capture environments and test nested/escaping closures.
6. **Callable boxes:** remove or redesign boxed callable pairs once tuple element storage can represent callable pairs directly.
7. **Globals and threads:** validate roots and thread registration on each supported platform.
8. **Remove legacy arena/refcount path:** only after every relevant pointer is collector-visible and conformance/stress tests pass.

The order of steps 3-6 may be adjusted after the tuple representation design is reviewed. Do not mix GC-managed storage with `free` or assume that a logical reference-count decrement physically frees GC storage.

## 8. Inventory gaps to close before migration

- [ ] Audit dynamic string creation and string concatenation in native lowering/runtime helpers.
- [ ] Audit all standard-library and plugin C/Rust allocation boundaries and document which allocator owns each returned pointer.
- [ ] Audit mutable globals/statics and module initialization for managed pointer storage.
- [ ] Record exact LLVM struct layouts, size and alignment for every struct, enum and enum payload type.
- [ ] Confirm whether all aggregate layouts satisfy BDWGC alignment requirements.
- [ ] Decide tuple/array element representation and whether callable boxes can be eliminated.
- [ ] Verify BDWGC's Windows x64 stack/register/thread behaviour with the built MSVC runtime.
- [ ] Specify how GC-managed pointers are held across foreign calls and callbacks.

## 9. Milestone status

This document completes the **source-level first-pass inventory** for the native allocation mechanisms visible in `llvm_backend.rs`. It does not complete Milestone 1.

The remaining items in Section 8, exact layout verification, the standalone BDWGC runtime smoke test, and review of the memory API remain open. No source code was modified and no Cargo tests were run for this documentation-only inventory.
