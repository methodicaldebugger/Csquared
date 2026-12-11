
#include "fusion_memory.h"

#include <stdio.h>
#include <assert.h>
#include <gc.h>
#include <gc/gc_mark.h>

#define MAX_COLLECTION_ATTEMPTS 64

static volatile unsigned aggregate_destructor_calls;
static volatile unsigned closure_destructor_calls;
static volatile unsigned tuple_destructor_calls[3] = {0, 0, 0};

static void * volatile rooted_containers[2] = {NULL, NULL};
static unsigned rooted_container_count = 0;

void fusion_test_note_aggregate_drop(void) {
    ++aggregate_destructor_calls;
}

void fusion_test_note_closure_drop(void) {
    ++closure_destructor_calls;
}

void fusion_test_note_tuple_drop_0(void) {
    ++tuple_destructor_calls[0];
}

void fusion_test_note_tuple_drop_1(void) {
    ++tuple_destructor_calls[1];
}

void fusion_test_note_tuple_drop_2(void) {
    ++tuple_destructor_calls[2];
}

static unsigned total_tuple_destructor_calls(void) {
    return tuple_destructor_calls[0]
         + tuple_destructor_calls[1]
         + tuple_destructor_calls[2];
}

void fusion_test_collect_while_rooted(void * volatile root) {
    unsigned attempt;
    unsigned index;

    assert(root != NULL && "expected a live container root");
    assert(rooted_container_count < 2);

    index = rooted_container_count;
    rooted_containers[index] = GC_base(root);
    assert(rooted_containers[index] != NULL &&
           "root is not a BDWGC allocation");

    rooted_container_count++;

    GC_set_finalize_on_demand(1);

    for (attempt = 0; attempt < 4; ++attempt) {
        (void)GC_clear_stack(NULL);
        fusion_mem_collect();

        while (GC_invoke_finalizers() > 0) {
        }

        for (index = 0; index < rooted_container_count; ++index) {
            assert(rooted_containers[index] != NULL);
            assert(GC_base(rooted_containers[index]) == rooted_containers[index]);
            GC_reachable_here(rooted_containers[index]);

            if (index == 0) {
                assert(tuple_destructor_calls[0] == 0);
            } else {
                assert(tuple_destructor_calls[2] == 0);
            }
        }
    }

    assert(aggregate_destructor_calls == 0);
    assert(closure_destructor_calls == 0);
    GC_reachable_here(root);
root = NULL;
(void)GC_clear_stack(NULL);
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
             (aggregate_destructor_calls == 0 ||
              closure_destructor_calls == 0 ||
              total_tuple_destructor_calls() < 3);
         ++attempt) {
        (void)GC_clear_stack(NULL);
        fusion_mem_collect();

        while (GC_invoke_finalizers() > 0) {
        }

        fprintf(stderr,
                "GC attempt %u: aggregates=%u closures=%u tuples=%u "
                "[%u, %u, %u]\n",
                attempt,
                aggregate_destructor_calls,
                closure_destructor_calls,
                total_tuple_destructor_calls(),
                tuple_destructor_calls[0],
                tuple_destructor_calls[1],
                tuple_destructor_calls[2]);
    }

    assert(aggregate_destructor_calls == 1);
    assert(closure_destructor_calls == 1);
    assert(total_tuple_destructor_calls() == 3);

    for (attempt = 0; attempt < 3; ++attempt) {
        (void)GC_clear_stack(NULL);
        fusion_mem_collect();

        while (GC_invoke_finalizers() > 0) {
        }
    }

    assert(aggregate_destructor_calls == 1);
    assert(closure_destructor_calls == 1);
    assert(total_tuple_destructor_calls() == 3);
}
