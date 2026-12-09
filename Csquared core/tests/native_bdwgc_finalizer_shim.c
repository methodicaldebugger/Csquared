#include "fusion_memory.h"

#include <gc.h>
#include <gc/gc_mark.h>
#include <assert.h>

#define MAX_COLLECTION_ATTEMPTS 64

static volatile unsigned aggregate_destructor_calls;
static volatile unsigned closure_destructor_calls;
static volatile unsigned tuple_destructor_calls;
static void * volatile rooted_containers[2] = {NULL, NULL};
static unsigned rooted_container_count = 0;

void fusion_test_note_aggregate_drop(void) {
    ++aggregate_destructor_calls;
}

void fusion_test_note_closure_drop(void) {
    ++closure_destructor_calls;
}

void fusion_test_note_tuple_drop(void) {
    ++tuple_destructor_calls;
}

/* Called from inside factory functions while their local arrays are still
 * live. Their tuple finalizers and contained object finalizers must not run. */

void fusion_test_collect_while_rooted(void *root) {
    unsigned attempt;
    unsigned index;

    assert(root != NULL && "expected a live container root");
    assert(rooted_container_count < 2);

    index = rooted_container_count;
    rooted_containers[index] = GC_base(root);
    assert(rooted_containers[index] != NULL &&
           "root is not a BDWGC allocation");

    rooted_container_count++;

    GC_add_roots(
        (char *)&rooted_containers[0],
        (char *)&rooted_containers[2]
    );

    GC_set_finalize_on_demand(1);

    for (attempt = 0; attempt < 4; ++attempt) {
        fusion_mem_collect();

        while (GC_invoke_finalizers() > 0) {
        }

        for (index = 0; index < rooted_container_count; ++index) {
            assert(rooted_containers[index] != NULL);
            GC_reachable_here(rooted_containers[index]);
        }
    }

    assert(aggregate_destructor_calls == 0);
    assert(closure_destructor_calls == 0);
    assert(tuple_destructor_calls == 0);
}


void fusion_test_collect_and_assert(void) {
    unsigned attempt;

    GC_set_finalize_on_demand(1);

        /* The rooted-phase checks are complete; allow both containers to be collected. */
    rooted_containers[0] = NULL;
    rooted_containers[1] = NULL;
    rooted_container_count = 0;

    for (attempt = 0;
         attempt < MAX_COLLECTION_ATTEMPTS &&
             (aggregate_destructor_calls == 0 || closure_destructor_calls == 0 ||
              tuple_destructor_calls < 2);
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
    assert(tuple_destructor_calls == 2);

    /* The generated destructor must not be invoked again by later collections. */
    for (attempt = 0; attempt < 3; ++attempt) {
        (void)GC_clear_stack(NULL);
        fusion_mem_collect();
        while (GC_invoke_finalizers() > 0) {
        }
    }

    assert(aggregate_destructor_calls == 1);
    assert(closure_destructor_calls == 1);
    assert(tuple_destructor_calls == 2);
}
