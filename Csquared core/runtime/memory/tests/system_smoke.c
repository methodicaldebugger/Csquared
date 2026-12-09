#include "fusion_memory.h"

#include <assert.h>
#include <stddef.h>
#include <string.h>

struct test_node {
    struct test_node *child;
    unsigned long value;
};

static unsigned finalizer_calls;

static void count_finalizer(void *object, void *client_data) {
    (void)object;
    (void)client_data;
    ++finalizer_calls;
}

int main(void) {
    struct test_node *root;
    unsigned char *bytes;
    size_t index;

    fusion_mem_init();
    assert(strcmp(fusion_mem_backend_name(), "system") == 0);

    root = (struct test_node *)fusion_mem_alloc(sizeof(struct test_node));
    assert(root != NULL);
    root->child = (struct test_node *)fusion_mem_alloc(sizeof(struct test_node));
    assert(root->child != NULL);
    root->value = 0xF0510u;
    root->child->value = 0xC011EC7u;
    fusion_mem_register_finalizer(root, count_finalizer);

    bytes = (unsigned char *)fusion_mem_alloc_atomic(32);
    assert(bytes != NULL);
    for (index = 0; index < 32; ++index) {
        assert(bytes[index] == 0);
    }
    bytes[0] = 0x5a;

    assert(fusion_mem_alloc(0) != NULL);
    assert(fusion_mem_alloc_atomic(0) != NULL);

    fusion_mem_collect(); /* Defined no-op for this backend. */

    assert(root->value == 0xF0510u);
    assert(root->child->value == 0xC011EC7u);
    assert(bytes[0] == 0x5a);
    assert(finalizer_calls == 0);
    return 0;
}
