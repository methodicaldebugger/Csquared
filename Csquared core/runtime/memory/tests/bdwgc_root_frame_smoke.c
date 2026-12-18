#include "fusion_memory.h"

#include <assert.h>
#include <string.h>

int main(void) {
    unsigned char *outer = NULL;
    unsigned char *inner = NULL;
    void **outer_slots[] = { (void **)&outer };
    void **inner_slots[] = { (void **)&inner };
    FusionRootFrame outer_frame = FUSION_ROOT_FRAME_INIT;
    FusionRootFrame inner_frame = FUSION_ROOT_FRAME_INIT;
    size_t i;

    fusion_mem_init();
    assert(fusion_mem_is_managed_thread());

    outer = (unsigned char *)fusion_mem_alloc(32);
    assert(outer != NULL);
    memset(outer, 0xA5, 32);
    fusion_mem_root_push(&outer_frame, outer_slots, 1);

    inner = (unsigned char *)fusion_mem_alloc(48);
    assert(inner != NULL);
    memset(inner, 0x5A, 48);
    fusion_mem_root_push(&inner_frame, inner_slots, 1);

    for (i = 0; i < 4; ++i) {
        fusion_mem_collect();
        assert(outer != NULL && inner != NULL);
        assert(outer[0] == 0xA5 && outer[31] == 0xA5);
        assert(inner[0] == 0x5A && inner[47] == 0x5A);
    }

    fusion_mem_root_pop(&inner_frame);
    fusion_mem_root_pop(&outer_frame);
    assert(!inner_frame.active && !outer_frame.active);
    return 0;
}
