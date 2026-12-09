#include "fusion_memory.h"

#include <gc.h>

#include <assert.h>
#include <stdint.h>
#include <string.h>

#if defined(_MSC_VER)
#include <windows.h>
typedef volatile LONG fusion_counter_t;
#define COUNTER_LOAD(p) ((unsigned)InterlockedCompareExchange((volatile LONG *)(p), 0, 0))
#define COUNTER_INCREMENT(p) ((void)InterlockedIncrement((volatile LONG *)(p)))
#define POINTER_EXCHANGE(p, value) InterlockedExchangePointer((PVOID volatile *)(p), (PVOID)(value))
#else
#include <stdatomic.h>
typedef _Atomic unsigned fusion_counter_t;
#define COUNTER_LOAD(p) atomic_load_explicit((p), memory_order_relaxed)
#define COUNTER_INCREMENT(p) ((void)atomic_fetch_add_explicit((p), 1, memory_order_relaxed))
#define POINTER_EXCHANGE(p, value) atomic_exchange_explicit((p), (value), memory_order_acq_rel)
#endif

#define MAX_COLLECTION_ATTEMPTS 32
#define CHILD_MARKER UINT64_C(0x71A1E5CA11AB1E01)

typedef void (*fusion_tuple_destructor_fn)(void *data);
#if defined(_MSC_VER)
typedef PVOID volatile fusion_destructor_slot_t;
#define POINTER_STORE(p, value) \
    ((void)InterlockedExchangePointer((PVOID volatile *)(p), (PVOID)(value)))
#else
typedef _Atomic(fusion_tuple_destructor_fn) fusion_destructor_slot_t;
#define POINTER_STORE(p, value) \
    atomic_store_explicit((p), (value), memory_order_release)
#endif
static void * volatile rooted_tuple;
static fusion_counter_t tuple_destructor_calls;
static fusion_counter_t child_finalizer_calls;

/* ABI mirror of fusion_tuple_gc_finalizer in llvm_backend.rs.
 * raw = [count @ +0][legacy link @ +8][destructor @ +16][slots @ +24]. */
static void fusion_tuple_gc_finalizer(void *allocation_base, void *client_data) {
    unsigned char *base = (unsigned char *)allocation_base;
    fusion_destructor_slot_t *slot;
    fusion_tuple_destructor_fn destructor;

    assert(base != NULL);
    assert(client_data == NULL);
    slot = (fusion_destructor_slot_t *)(base + 16);
    destructor = (fusion_tuple_destructor_fn)POINTER_EXCHANGE(slot, NULL);
    if (destructor != NULL) {
        destructor(base + 24);
    }
}

static void child_finalizer(void *allocation_base, void *client_data) {
    uint64_t marker = 0;
    assert(allocation_base != NULL);
    assert(client_data == NULL);
    memcpy(&marker, allocation_base, sizeof(marker));
    assert(marker == CHILD_MARKER);
    COUNTER_INCREMENT(&child_finalizer_calls);
}

static void tuple_destructor(void *data) {
    uint64_t encoded = 0;
    memcpy(&encoded, data, sizeof(encoded));
    /* The pointer bits must still be present in the scanned container slot. */
    assert(encoded != 0);
    COUNTER_INCREMENT(&tuple_destructor_calls);
}

#if defined(_MSC_VER)
#define FUSION_NOINLINE __declspec(noinline)
#elif defined(__GNUC__) || defined(__clang__)
#define FUSION_NOINLINE __attribute__((noinline))
#else
#define FUSION_NOINLINE
#endif

static FUSION_NOINLINE void create_rooted_tuple(void) {
    unsigned char *raw = (unsigned char *)fusion_mem_alloc(32);
    unsigned char *child = (unsigned char *)fusion_mem_alloc(sizeof(uint64_t));
    uint64_t count = 1;
    uint64_t encoded_child;
    uint64_t child_marker = CHILD_MARKER;
    fusion_destructor_slot_t *destructor_slot;
    uint64_t *element_slot;

    assert(raw != NULL && child != NULL);
    memcpy(child, &child_marker, sizeof(child_marker));
    memcpy(raw, &count, sizeof(count));
    /* +8 is deliberately left as the legacy link slot (zero from alloc). */
    destructor_slot = (fusion_destructor_slot_t *)(raw + 16);
    POINTER_STORE(destructor_slot, tuple_destructor);
    element_slot = (uint64_t *)(raw + 24);
    encoded_child = (uint64_t)(uintptr_t)child;
    *element_slot = encoded_child;

    fusion_mem_register_finalizer(child, child_finalizer);
    fusion_mem_register_finalizer(raw, fusion_tuple_gc_finalizer);
    rooted_tuple = raw + 24;
}

static FUSION_NOINLINE void drop_rooted_tuple(void) {
    rooted_tuple = NULL;
}

static void collect_and_run_finalizers(void) {
    (void)GC_clear_stack(NULL);
    fusion_mem_collect();
    while (GC_invoke_finalizers() > 0) {
        /* Drain callbacks made ready by this collection. */
    }
}

static void collect_until_both_finalized(void) {
    unsigned attempt;
    for (attempt = 0;
         attempt < MAX_COLLECTION_ATTEMPTS &&
             (COUNTER_LOAD(&tuple_destructor_calls) == 0 ||
              COUNTER_LOAD(&child_finalizer_calls) == 0);
         ++attempt) {
        collect_and_run_finalizers();
    }
    assert(COUNTER_LOAD(&tuple_destructor_calls) == 1);
    assert(COUNTER_LOAD(&child_finalizer_calls) == 1);
    for (attempt = 0; attempt < 3; ++attempt) {
        collect_and_run_finalizers();
    }
    assert(COUNTER_LOAD(&tuple_destructor_calls) == 1);
    assert(COUNTER_LOAD(&child_finalizer_calls) == 1);
}

int main(void) {
    unsigned attempt;
    fusion_mem_init();
    assert(strcmp(fusion_mem_backend_name(), "bdwgc") == 0);
    GC_set_finalize_on_demand(1);

    create_rooted_tuple();
    for (attempt = 0; attempt < 3; ++attempt) {
        collect_and_run_finalizers();
    }
    assert(rooted_tuple != NULL);
    assert(COUNTER_LOAD(&tuple_destructor_calls) == 0);
    assert(COUNTER_LOAD(&child_finalizer_calls) == 0);

    drop_rooted_tuple();
    collect_until_both_finalized();
    return 0;
}
