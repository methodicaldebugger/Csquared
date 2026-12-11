#include "fusion_memory.h"

#include <gc.h>
#include <stdio.h>
#include <string.h>

void fusion_mem_init(void) {
    /* BDWGC documents initialization as idempotent. */
    GC_set_all_interior_pointers(1);
    GC_INIT();
}

void *fusion_mem_alloc(size_t bytes) {
    void *memory;

    fusion_mem_init();
    memory = GC_MALLOC(bytes == 0 ? 1 : bytes);
    if (memory != NULL) {
        /* Make Fusion's zero-initialization guarantee explicit. */
        memset(memory, 0, bytes == 0 ? 1 : bytes);
    }
    return memory;
}

void *fusion_mem_alloc_atomic(size_t bytes) {
    void *memory;

    fusion_mem_init();
    memory = GC_MALLOC_ATOMIC(bytes == 0 ? 1 : bytes);
    if (memory != NULL) {
        memset(memory, 0, bytes == 0 ? 1 : bytes);
    }
    return memory;
}

void fusion_mem_free(void *memory) {
    /*
     * BDWGC owns the allocation. Explicitly freeing it would invalidate
     * objects that may still be reachable, so reclamation remains collector-
     * driven. Keep the parameter referenced to avoid compiler warnings.
     */
    (void)memory;
}

void fusion_mem_register_finalizer(void *object, fusion_mem_finalizer_fn finalizer) {
    void *base;

    if (object == NULL || finalizer == NULL) {
        return;
    }

    fusion_mem_init();
    /* Fusion passes an interior pointer to its refcount/destructor header.
     * BDWGC finalizers are registered against the owning allocation base.
     *
     * Use unordered finalization here: Fusion's generated destructors already
     * coordinate parent/child ownership through atomic refcounts and an
     * atomic-exchange of the destructor slot. Ordered finalization can keep a
     * closure environment pending behind an unreachable container/callable
     * chain, even after the container's finalizer has run. All pending
     * callbacks are drained before the next collection, so the allocations
     * remain available while those destructors release their children. */
    base = GC_base(object);
    fprintf(stderr,
        "REGISTER finalizer: object=%p base=%p callback=%p\n",
        object, base, (void *)finalizer);
    if (base != NULL) {
        GC_register_finalizer_no_order(base, finalizer, NULL, NULL, NULL);
    }
}

void fusion_mem_collect(void) {
    fusion_mem_init();
    GC_gcollect();
}

const char *fusion_mem_backend_name(void) {
    return "bdwgc";
}
