#include "fusion_memory.h"

#include <gc.h>
#include <string.h>
#include <stdint.h>
#include <stdlib.h>
#if defined(_MSC_VER)
#  define WIN32_LEAN_AND_MEAN
#  include <windows.h>
#  define FUSION_THREAD_LOCAL __declspec(thread)
static PVOID volatile fusion_managed_thread;
static volatile LONG fusion_initialized;
#else
#  include <stdatomic.h>
#  define FUSION_THREAD_LOCAL _Thread_local
static _Atomic(uintptr_t) fusion_managed_thread;
static _Atomic(int) fusion_initialized;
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

static int load_initialized(void) {
#if defined(_MSC_VER)
    return InterlockedCompareExchange(&fusion_initialized, 0, 0) != 0;
#else
    return atomic_load(&fusion_initialized);
#endif
}

static void store_initialized(void) {
#if defined(_MSC_VER)
    InterlockedExchange(&fusion_initialized, 1);
#else
    atomic_store(&fusion_initialized, 1);
#endif
}

void fusion_mem_init(void) {
    uintptr_t current = current_thread_token();

    /* The runtime is initialized once, by the designated managed thread. */
    if (!claim_managed_thread(current)) {
        abort();
    }

    if (!load_initialized()) {
        GC_set_all_interior_pointers(1);
        GC_INIT();
        store_initialized();
    }
}

static void require_managed_thread(void) {
    fusion_mem_init();
    if (!fusion_mem_is_managed_thread()) {
        abort();
    }
}

int fusion_mem_is_managed_thread(void) {
    return load_initialized() &&
           load_managed_thread() == current_thread_token();
}

void fusion_mem_root_push(FusionRootFrame *frame, void ***slots, size_t slot_count) {
    size_t i;
    require_managed_thread();

    if (frame == NULL || (slot_count != 0 && slots == NULL) || frame->active) {
        abort();
    }
    /* Validate the complete frame before changing the root-frame chain. */
    for (i = 0; i < slot_count; ++i) {
        if (slots[i] == NULL) {
            abort();
        }
    }

    /*
     * BDWGC conservatively scans the registered thread's stack and registers.
     * The frame is bookkeeping only: it does not register arbitrary memory
     * ranges as roots. Each pointer-valued slot must therefore be in memory
     * covered by BDWGC's normal stack/register scan.
     */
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
    void *memory;
    require_managed_thread();
    memory = GC_MALLOC(bytes == 0 ? 1 : bytes);
    if (memory != NULL) {
        memset(memory, 0, bytes == 0 ? 1 : bytes);
    }
    return memory;
}

void *fusion_mem_alloc_atomic(size_t bytes) {
    void *memory;
    require_managed_thread();
    memory = GC_MALLOC_ATOMIC(bytes == 0 ? 1 : bytes);
    if (memory != NULL) {
        memset(memory, 0, bytes == 0 ? 1 : bytes);
    }
    return memory;
}

void fusion_mem_free(void *memory) {
    require_managed_thread();
    /* BDWGC owns allocations; reclamation is collector-driven. */
    (void)memory;
}

void fusion_mem_register_finalizer(void *object, fusion_mem_finalizer_fn finalizer) {
    void *base;
    require_managed_thread();

    if (object == NULL || finalizer == NULL) {
        return;
    }
    /* Finalizers are registered against the owning allocation base. */
    base = GC_base(object);
    if (base != NULL) {
        GC_register_finalizer_no_order(base, finalizer, NULL, NULL, NULL);
    }
}

void fusion_mem_collect(void) {
    require_managed_thread();
    GC_gcollect();
}

const char *fusion_mem_backend_name(void) {
    return "bdwgc";
}
