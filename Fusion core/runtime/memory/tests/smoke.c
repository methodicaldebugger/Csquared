#include "fusion_memory.h"

#include <assert.h>
#include <stddef.h>
#include <string.h>

struct test_node {
    struct test_node *child;
    unsigned long value;
};

/*
 * Keep the graph in a volatile static root. This checks that the collector
 * preserves an object graph reachable from static storage across collection.
 */
static struct test_node * volatile root;

static unsigned finalizer_calls;

static void count_finalizer(void *object, void *client_data) {
    (void)object;
    (void)client_data;
    ++finalizer_calls;
}

int main(void) {
    struct test_node *child;
    unsigned char *bytes;
    size_t index;

    fusion_mem_init();
    assert(strcmp(fusion_mem_backend_name(), "bdwgc") == 0);

    root = (struct test_node *)fusion_mem_alloc(sizeof(struct test_node));
    child = (struct test_node *)fusion_mem_alloc(sizeof(struct test_node));
    assert(root != NULL);
    assert(child != NULL);

    root->value = 0xF0510u;
    child->value = 0xC011EC7u;
    root->child = child;
    fusion_mem_register_finalizer(root, count_finalizer);

    bytes = (unsigned char *)fusion_mem_alloc_atomic(32);
    assert(bytes != NULL);
    for (index = 0; index < 32; ++index) {
        assert(bytes[index] == 0);
    }
    bytes[0] = 0x5a;

    /* Also exercise the defined zero-size allocation behaviour. */
    assert(fusion_mem_alloc(0) != NULL);
    assert(fusion_mem_alloc_atomic(0) != NULL);

    fusion_mem_collect();

    assert(root != NULL);
    assert(root->value == 0xF0510u);
    assert(root->child != NULL);
    assert(root->child->value == 0xC011EC7u);
    assert(bytes[0] == 0x5a);

    assert(finalizer_calls == 0);
    return 0;
}
