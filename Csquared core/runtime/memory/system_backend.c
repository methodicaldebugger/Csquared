#include "fusion_memory.h"

#include <stdlib.h>

void fusion_mem_init(void) {
    /* The system allocator requires no process-wide initialization. */
}

void *fusion_mem_alloc(size_t bytes) {
    return calloc(1, bytes == 0 ? 1 : bytes);
}

void *fusion_mem_alloc_atomic(size_t bytes) {
    /*
     * The system backend has no tracing collector, so scanned and atomic
     * allocations share the same zero-initialized allocator.
     */
    return calloc(1, bytes == 0 ? 1 : bytes);
}

void fusion_mem_free(void *memory) {
    free(memory);
}

void fusion_mem_register_finalizer(void *object, fusion_mem_finalizer_fn finalizer) {
    /* The system allocator has no collector-driven finalization. */
    (void)object;
    (void)finalizer;
}

void fusion_mem_collect(void) {
    /* No collection is available in the system allocator backend. */
}

const char *fusion_mem_backend_name(void) {
    return "system";
}
