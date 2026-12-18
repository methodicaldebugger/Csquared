#include "fusion_memory.h"

#include <assert.h>
#include <stdint.h>

int main(void) {
    FusionRootFrame outer = {0};
    FusionRootFrame inner = {0};
    void *root_a = NULL;
    void *root_b = NULL;
    void **outer_slots[] = { &root_a };
    void **inner_slots[] = { &root_b };

    fusion_mem_init();
    assert(fusion_mem_is_managed_thread());
    root_a = fusion_mem_alloc(32);
    root_b = fusion_mem_alloc_atomic(16);
    assert(root_a != NULL && root_b != NULL);

    fusion_mem_root_push(&outer, outer_slots, 1);
    fusion_mem_root_push(&inner, inner_slots, 1);
    assert(outer.active && inner.active);
    fusion_mem_root_pop(&inner);
    fusion_mem_root_pop(&outer);
    assert(!outer.active && !inner.active);
    return 0;
}
