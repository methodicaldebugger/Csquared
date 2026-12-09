#include "fusion_memory.h"

#include <gc.h>

#include <assert.h>
#include <stdint.h>
#include <string.h>

typedef void (*fusion_destructor_fn)(void *payload);

#if defined(_MSC_VER)
#include <windows.h>
typedef volatile LONG fusion_counter_t;
typedef volatile LONG64 fusion_refcount_t;
typedef PVOID volatile fusion_destructor_slot_t;
#define FUSION_COUNTER_LOAD(p) \
    ((unsigned)InterlockedCompareExchange((volatile LONG *)(p), 0, 0))
#define FUSION_COUNTER_INCREMENT(p) \
    ((void)InterlockedIncrement((volatile LONG *)(p)))
#define FUSION_REFCOUNT_STORE(p, value) \
    ((void)InterlockedExchange64((volatile LONG64 *)(p), (LONG64)(value)))
#define FUSION_DESTRUCTOR_STORE(p, value) \
    ((void)InterlockedExchangePointer((PVOID volatile *)(p), (PVOID)(value)))
#define FUSION_DESTRUCTOR_EXCHANGE(p) \
    ((fusion_destructor_fn)InterlockedExchangePointer( \
        (PVOID volatile *)(p), NULL))
#else
#include <stdatomic.h>
typedef _Atomic unsigned fusion_counter_t;
typedef _Atomic uint64_t fusion_refcount_t;
typedef _Atomic(fusion_destructor_fn) fusion_destructor_slot_t;
#define FUSION_COUNTER_LOAD(p) \
    atomic_load_explicit((p), memory_order_relaxed)
#define FUSION_COUNTER_INCREMENT(p) \
    ((void)atomic_fetch_add_explicit((p), 1, memory_order_relaxed))
#define FUSION_REFCOUNT_STORE(p, value) \
    atomic_store_explicit((p), (value), memory_order_release)
#define FUSION_DESTRUCTOR_STORE(p, value) \
    atomic_store_explicit((p), (value), memory_order_release)
#define FUSION_DESTRUCTOR_EXCHANGE(p) \
    atomic_exchange_explicit((p), NULL, memory_order_acq_rel)
#endif

#define FUSION_HEAP_PREFIX_BYTES 16
#define FUSION_HEADER_BYTES 16
#define MAX_COLLECTION_ATTEMPTS 32

#if defined(_MSC_VER)
#define FUSION_NOINLINE __declspec(noinline)
#elif defined(__GNUC__) || defined(__clang__)
#define FUSION_NOINLINE __attribute__((noinline))
#else
#define FUSION_NOINLINE
#endif

/* The object itself is an interior pointer into a scanned allocation. */
static void * volatile rooted_aggregate;
static fusion_counter_t aggregate_destructor_calls;
static fusion_counter_t closure_destructor_calls;
static const uint64_t AGGREGATE_MARKER = UINT64_C(0xF0510A661EAA0001);
static const uint64_t CLOSURE_MARKER = UINT64_C(0xC105A2E000000002);

/* ABI mirror of @fusion_heap_gc_finalizer in llvm_backend.rs:
 * allocation base + 16 -> [atomic refcount][atomic destructor][payload]. */
static void fusion_heap_gc_finalizer(void *allocation_base, void *client_data) {
    unsigned char *header;
    fusion_destructor_slot_t *destructor_slot;
    fusion_destructor_fn destructor;

    assert(allocation_base != NULL);
    assert(client_data == NULL);

    header = (unsigned char *)allocation_base + FUSION_HEAP_PREFIX_BYTES;
    destructor_slot = (fusion_destructor_slot_t *)(header + 8);
    destructor = FUSION_DESTRUCTOR_EXCHANGE(destructor_slot);

    if (destructor != NULL) {
        destructor(header + FUSION_HEADER_BYTES);
    }
}

static void aggregate_destructor(void *payload) {
    uint64_t marker = 0;
    memcpy(&marker, payload, sizeof(marker));
    assert(marker == AGGREGATE_MARKER);
    FUSION_COUNTER_INCREMENT(&aggregate_destructor_calls);
}

static void closure_destructor(void *payload) {
    uint64_t marker = 0;
    memcpy(&marker, payload, sizeof(marker));
    assert(marker == CLOSURE_MARKER);
    FUSION_COUNTER_INCREMENT(&closure_destructor_calls);
}

static FUSION_NOINLINE void *create_fusion_heap_object(
    uint64_t marker, fusion_destructor_fn destructor) {
    unsigned char *base = (unsigned char *)fusion_mem_alloc(
        FUSION_HEAP_PREFIX_BYTES + FUSION_HEADER_BYTES + sizeof(marker));
    unsigned char *header;
    unsigned char *payload;
    fusion_refcount_t *refcount;
    fusion_destructor_slot_t *destructor_slot;

    assert(base != NULL);
    header = base + FUSION_HEAP_PREFIX_BYTES;
    payload = header + FUSION_HEADER_BYTES;
    refcount = (fusion_refcount_t *)header;
    destructor_slot = (fusion_destructor_slot_t *)(header + 8);

    FUSION_REFCOUNT_STORE(refcount, 1);
    FUSION_DESTRUCTOR_STORE(destructor_slot, destructor);
    memcpy(payload, &marker, sizeof(marker));

    /* Register the same interior header pointer as Fusion's LLVM runtime. */
    fusion_mem_register_finalizer(header, fusion_heap_gc_finalizer);
    return payload;
}

static FUSION_NOINLINE void root_aggregate(void) {
    rooted_aggregate = create_fusion_heap_object(
        AGGREGATE_MARKER, aggregate_destructor);
}

static FUSION_NOINLINE void unroot_aggregate(void) {
    rooted_aggregate = NULL;
}

static FUSION_NOINLINE void create_unrooted_closure_environment(void) {
    (void)create_fusion_heap_object(CLOSURE_MARKER, closure_destructor);
}

static void collect_and_invoke_finalizers(void) {
    (void)GC_clear_stack(NULL);
    fusion_mem_collect();
    while (GC_invoke_finalizers() > 0) {
        /* Drain finalizers made ready by this collection. */
    }
}

static void collect_until(fusion_counter_t *counter) {
    unsigned attempt;
    for (attempt = 0;
         attempt < MAX_COLLECTION_ATTEMPTS && FUSION_COUNTER_LOAD(counter) == 0;
         ++attempt) {
        collect_and_invoke_finalizers();
    }
    assert(FUSION_COUNTER_LOAD(counter) == 1);

    for (attempt = 0; attempt < 3; ++attempt) {
        collect_and_invoke_finalizers();
    }
    assert(FUSION_COUNTER_LOAD(counter) == 1);
}

int main(void) {
    unsigned attempt;

    fusion_mem_init();
    assert(strcmp(fusion_mem_backend_name(), "bdwgc") == 0);
    GC_set_finalize_on_demand(1);

    /* A reachable Fusion aggregate must not run its destructor. */
    root_aggregate();
    for (attempt = 0; attempt < 3; ++attempt) {
        collect_and_invoke_finalizers();
    }
    assert(rooted_aggregate != NULL);
    assert(FUSION_COUNTER_LOAD(&aggregate_destructor_calls) == 0);

    /* An unreachable closure environment is finalized exactly once. */
    create_unrooted_closure_environment();
    collect_until(&closure_destructor_calls);

    /* Removing the aggregate's final root makes it eligible for finalization. */
    unroot_aggregate();
    collect_until(&aggregate_destructor_calls);

    return 0;
}
