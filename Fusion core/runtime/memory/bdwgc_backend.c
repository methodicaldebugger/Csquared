#include "fusion_memory.h"

#include <gc.h>

#include <string.h>

void fusion_mem_init(void) {
    /* BDWGC documents initialization as idempotent. */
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

void fusion_mem_collect(void) {
    fusion_mem_init();
    GC_gcollect();
}

const char *fusion_mem_backend_name(void) {
    return "bdwgc";
}
