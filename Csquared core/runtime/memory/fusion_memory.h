#ifndef FUSION_MEMORY_H
#define FUSION_MEMORY_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/*
 * Fusion-owned memory runtime ABI.
 *
 * The compiler and generated programs depend on these symbols, not on BDWGC
 * headers or GC_* entry points. The initial implementation is the BDWGC
 * adapter. This interface is intentionally small while the object model is
 * being migrated.
 */

/* Initialize the selected memory backend. Safe to call more than once. */
void fusion_mem_init(void);

/*
 * Allocate zero-initialized, pointer-containing storage.
 * A zero-byte request is treated as a one-byte request.
 * Returns NULL if the backend cannot satisfy the allocation.
 */
void *fusion_mem_alloc(size_t bytes);

/*
 * Allocate zero-initialized storage whose contents are guaranteed not to
 * contain managed pointers (for example, raw UTF-8 bytes).
 * Never use this for arrays/objects that may contain Fusion references.
 */
void *fusion_mem_alloc_atomic(size_t bytes);

/*
 * Legacy compatibility release for allocations owned by the system backend.
 * New managed-object code must not call this function. BDWGC-managed storage
 * is reclaimed by the collector and this compatibility entry point is a no-op.
 */
void fusion_mem_free(void *memory);

/*
 * A root frame lists addresses of pointer-valued slots that must remain
 * visible to the collector. Each entry in slots is the address of one slot
 * (a void **), not the managed pointer value itself.
 *
 * Frames are strictly nested and must be pushed/popped on the same thread.
 * Initialize each frame to zero before its first push (for example,
 * FUSION_ROOT_FRAME_INIT). The slots array and every referenced slot must
 * remain alive until pop.
 *
 * With BDWGC, this frame is bookkeeping only; it does not register arbitrary
 * heap or foreign-memory locations as roots. Each pointer-valued slot must
 * reside in memory covered by BDWGC's normal stack/register scanning (normally
 * compiler-generated stack slots).
 *
 * Call fusion_mem_init() on the designated main/runtime thread before
 * starting native threads. The initial runtime supports only that thread;
 * calls from other threads are rejected.
 */
typedef struct FusionRootFrame {
    struct FusionRootFrame *previous;
    void ***slots;
    size_t slot_count;
    uintptr_t owner_thread;
    unsigned int active;
} FusionRootFrame;

#define FUSION_ROOT_FRAME_INIT { NULL, NULL, 0, 0, 0 }

void fusion_mem_root_push(FusionRootFrame *frame,
                          void ***slots,
                          size_t slot_count);
void fusion_mem_root_pop(FusionRootFrame *frame);

/* True only on the thread that initialized the managed runtime. */
int fusion_mem_is_managed_thread(void);

/*
 * Register a collector finalizer for the allocation containing object.
 * The callback receives the allocation base and a NULL client-data pointer.
 * The system backend ignores registrations. Finalizers must be idempotent
 * with respect to explicit resource cleanup; Fusion's generated aggregate
 * destructors enforce this with an atomic destructor-slot exchange.
 */
typedef void (*fusion_mem_finalizer_fn)(void *object, void *client_data);
void fusion_mem_register_finalizer(void *object, fusion_mem_finalizer_fn finalizer);

/* Request a full collection. Intended primarily for tests and diagnostics. */
void fusion_mem_collect(void);

/* Human-readable backend identifier; the returned string has static lifetime. */
const char *fusion_mem_backend_name(void);

#ifdef __cplusplus
}
#endif

#endif /* FUSION_MEMORY_H */
