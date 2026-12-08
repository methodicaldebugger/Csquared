#include "fusion_memory.h"

#include <gc.h>
#include <gc/gc_mark.h>
#include <assert.h>

#define MAX_COLLECTION_ATTEMPTS 64

static volatile unsigned aggregate_destructor_calls;
static volatile unsigned closure_destructor_calls;

void fusion_test_note_aggregate_drop(void) {
    ++aggregate_destructor_calls;
}

void fusion_test_note_closure_drop(void) {
    ++closure_destructor_calls;
}

void fusion_test_collect_and_assert(void) {
    unsigned attempt;

    GC_set_finalize_on_demand(1);

    for (attempt = 0;
         attempt < MAX_COLLECTION_ATTEMPTS &&
             (aggregate_destructor_calls == 0 || closure_destructor_calls == 0);
         ++attempt) {
        /* The Fusion factory frames have returned. Clear stale conservative
         * stack words before collecting their now-unreachable allocations. */
        (void)GC_clear_stack(NULL);
        fusion_mem_collect();
        while (GC_invoke_finalizers() > 0) {
            /* Drain callbacks made ready by this collection. */
        }
    }

    assert(aggregate_destructor_calls == 1);
    assert(closure_destructor_calls == 1);

    /* The generated destructor must not be invoked again by later collections. */
    for (attempt = 0; attempt < 3; ++attempt) {
        (void)GC_clear_stack(NULL);
        fusion_mem_collect();
        while (GC_invoke_finalizers() > 0) {
        }
    }

    assert(aggregate_destructor_calls == 1);
    assert(closure_destructor_calls == 1);
}
