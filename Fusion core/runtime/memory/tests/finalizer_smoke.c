#include "fusion_memory.h"

#include <gc.h>
#include <gc/gc_mark.h>

#include <assert.h>
#include <stdint.h>
#include <string.h>

#define ROOTED_MARKER UINT64_C(0xF0510A11CE55AA01)
#define ATOMIC_MARKER UINT64_C(0xA70C1C5EED123456)
#define HEADER_BYTES 16
#define MAX_COLLECTION_ATTEMPTS 32

#if defined(_MSC_VER)
#define FUSION_NOINLINE __declspec(noinline)
#elif defined(__GNUC__) || defined(__clang__)
#define FUSION_NOINLINE __attribute__((noinline))
#else
#define FUSION_NOINLINE
#endif

/* An interior pointer is intentional: generated Fusion objects register the
 * finalizer using their logical header pointer, not the GC allocation base. */
static void * volatile rooted_object;
static void * volatile atomic_holder_root;
static volatile unsigned rooted_finalizer_calls;
static volatile unsigned atomic_hidden_finalizer_calls;

static void rooted_object_finalizer(void *allocation_base, void *client_data) {
    uint64_t marker = 0;

    assert(allocation_base != NULL);
    assert(client_data == NULL);
    memcpy(&marker, (const unsigned char *)allocation_base + HEADER_BYTES,
           sizeof(marker));
    assert(marker == ROOTED_MARKER);
    ++rooted_finalizer_calls;
}

static void atomic_hidden_object_finalizer(void *allocation_base,
                                           void *client_data) {
    uint64_t marker = 0;

    assert(allocation_base != NULL);
    assert(client_data == NULL);
    memcpy(&marker, (const unsigned char *)allocation_base + HEADER_BYTES,
           sizeof(marker));
    assert(marker == ATOMIC_MARKER);
    ++atomic_hidden_finalizer_calls;
}

static FUSION_NOINLINE void create_rooted_object(void) {
    unsigned char *allocation =
        (unsigned char *)fusion_mem_alloc(HEADER_BYTES + sizeof(uint64_t));
    uint64_t marker = ROOTED_MARKER;

    assert(allocation != NULL);
    memcpy(allocation + HEADER_BYTES, &marker, sizeof(marker));
    fusion_mem_register_finalizer(allocation + HEADER_BYTES,
                                  rooted_object_finalizer);
    rooted_object = allocation + HEADER_BYTES;
}

static FUSION_NOINLINE void drop_rooted_object(void) {
    rooted_object = NULL;
}

/* The only remaining reference to the target is stored as pointer bits inside
 * an atomic allocation. BDWGC must not scan that storage as a pointer graph. */
static FUSION_NOINLINE void create_atomic_hidden_reference(void) {
    unsigned char *allocation =
        (unsigned char *)fusion_mem_alloc(HEADER_BYTES + sizeof(uint64_t));
    void *logical_object;
    void *holder;
    uint64_t marker = ATOMIC_MARKER;

    assert(allocation != NULL);
    memcpy(allocation + HEADER_BYTES, &marker, sizeof(marker));
    logical_object = allocation + HEADER_BYTES;
    fusion_mem_register_finalizer(logical_object,
                                  atomic_hidden_object_finalizer);

    holder = fusion_mem_alloc_atomic(sizeof(logical_object));
    assert(holder != NULL);
    memcpy(holder, &logical_object, sizeof(logical_object));
    atomic_holder_root = holder;
}

static void collect_and_run_finalizers(void) {
    /* Clear stale conservative stack words left by the no-inline factories. */
    (void)GC_clear_stack(NULL);
    fusion_mem_collect();
    while (GC_invoke_finalizers() > 0) {
        /* Drain all callbacks made ready by this collection. */
    }
}

static void collect_until_finalized(volatile unsigned *counter) {
    unsigned attempt;

    for (attempt = 0;
         attempt < MAX_COLLECTION_ATTEMPTS && *counter == 0;
         ++attempt) {
        collect_and_run_finalizers();
    }
    assert(*counter == 1);

    /* A finalized object must not have its callback invoked a second time. */
    for (attempt = 0; attempt < 3; ++attempt) {
        collect_and_run_finalizers();
    }
    assert(*counter == 1);
}

int main(void) {
    unsigned attempt;

    fusion_mem_init();
    assert(strcmp(fusion_mem_backend_name(), "bdwgc") == 0);

    /* Make finalizer execution deterministic for this single-threaded test. */
    GC_set_finalize_on_demand(1);

    /* A global interior pointer must keep its allocation alive. */
    create_rooted_object();
    for (attempt = 0; attempt < 3; ++attempt) {
        collect_and_run_finalizers();
    }
    assert(rooted_object != NULL);
    assert(rooted_finalizer_calls == 0);

    /* Once the root is cleared, its finalizer should run exactly once. */
    drop_rooted_object();
    collect_until_finalized(&rooted_finalizer_calls);

    /* Pointer-looking bytes in atomic storage must not retain the target. */
    create_atomic_hidden_reference();
    assert(atomic_holder_root != NULL);
    collect_until_finalized(&atomic_hidden_finalizer_calls);

    return 0;
}
