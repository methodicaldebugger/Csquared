#include "fusion_memory.h"

#include <stdlib.h>
#include <stdint.h>
#if defined(_MSC_VER)
#  define WIN32_LEAN_AND_MEAN
#  include <windows.h>
#  define FUSION_THREAD_LOCAL __declspec(thread)
static PVOID volatile fusion_managed_thread;
#else
#  include <stdatomic.h>
#  define FUSION_THREAD_LOCAL _Thread_local
static _Atomic(uintptr_t) fusion_managed_thread;
#endif

static FUSION_THREAD_LOCAL unsigned char fusion_thread_token;
static FUSION_THREAD_LOCAL FusionRootFrame *fusion_root_top;

static uintptr_t current_thread_token(void) {
    return (uintptr_t)&fusion_thread_token;
}


static int claim_managed_thread(uintptr_t current) {
#if defined(_MSC_VER)
    PVOID current_pointer = (PVOID)current;
    PVOID prior = InterlockedCompareExchangePointer(
        &fusion_managed_thread, current_pointer, NULL);
    return prior == NULL || prior == current_pointer;
#else
    uintptr_t expected = 0;
    return atomic_compare_exchange_strong(&fusion_managed_thread,
                                          &expected, current) ||
           expected == current;
#endif
}

static uintptr_t load_managed_thread(void) {
#if defined(_MSC_VER)
    return (uintptr_t)InterlockedCompareExchangePointer(
        &fusion_managed_thread, NULL, NULL);
#else
    return atomic_load(&fusion_managed_thread);
#endif
}

void fusion_mem_init(void) {
    if (!claim_managed_thread(current_thread_token())) {
        abort();
    }
}

static void require_managed_thread(void) {
    fusion_mem_init();
    if (!fusion_mem_is_managed_thread()) {
        abort();
    }
}

int fusion_mem_is_managed_thread(void) {
    return load_managed_thread() == current_thread_token();
}

void fusion_mem_root_push(FusionRootFrame *frame, void ***slots, size_t slot_count) {
    size_t i;
    require_managed_thread();
    if (frame == NULL || (slot_count != 0 && slots == NULL) || frame->active) {
        abort();
    }
    for (i = 0; i < slot_count; ++i) {
        if (slots[i] == NULL) {
            abort();
        }
    }
    frame->previous = fusion_root_top;
    frame->slots = slots;
    frame->slot_count = slot_count;
    frame->owner_thread = current_thread_token();
    frame->active = 1;
    fusion_root_top = frame;
}

void fusion_mem_root_pop(FusionRootFrame *frame) {
    require_managed_thread();
    if (frame == NULL || !frame->active ||
        frame->owner_thread != current_thread_token() ||
        fusion_root_top != frame) {
        abort();
    }
    fusion_root_top = frame->previous;
    frame->previous = NULL;
    frame->slots = NULL;
    frame->slot_count = 0;
    frame->owner_thread = 0;
    frame->active = 0;
}

void *fusion_mem_alloc(size_t bytes) {
    require_managed_thread();
    return calloc(1, bytes == 0 ? 1 : bytes);
}

void *fusion_mem_alloc_atomic(size_t bytes) {
    require_managed_thread();
    /*
     * The system backend has no tracing collector, so scanned and atomic
     * allocations share the same zero-initialized allocator.
     */
    return calloc(1, bytes == 0 ? 1 : bytes);
}

void fusion_mem_free(void *memory) {
    require_managed_thread();
    free(memory);
}

void fusion_mem_register_finalizer(void *object, fusion_mem_finalizer_fn finalizer) {
    require_managed_thread();
    /* The system allocator has no collector-driven finalization. */
    (void)object;
    (void)finalizer;
}

void fusion_mem_collect(void) {
    require_managed_thread();
    /* No collection is available in the system allocator backend. */
}

const char *fusion_mem_backend_name(void) {
    return "system";
}
