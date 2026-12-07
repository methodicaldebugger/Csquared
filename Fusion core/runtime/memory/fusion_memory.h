#ifndef FUSION_MEMORY_H
#define FUSION_MEMORY_H

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

/*
 * Fusion-owned memory runtime ABI.
 *
 * The compiler and generated programs depend on these symbols, not on BDWGC
 * headers or GC_* entry points. The initial implementation is the BDWGC
 * adapter. This interface is intentionally small while the object model is
 * being migrated.
 */

/* Initialize the selected memory backend. Safe to call more than once. */
void fusion_mem_init(void);

/*
 * Allocate zero-initialized, pointer-containing storage.
 * A zero-byte request is treated as a one-byte request.
 * Returns NULL if the backend cannot satisfy the allocation.
 */
void *fusion_mem_alloc(size_t bytes);

/*
 * Allocate zero-initialized storage whose contents are guaranteed not to
 * contain managed pointers (for example, raw UTF-8 bytes).
 * Never use this for arrays/objects that may contain Fusion references.
 */
void *fusion_mem_alloc_atomic(size_t bytes);

/* Request a full collection. Intended primarily for tests and diagnostics. */
void fusion_mem_collect(void);

/* Human-readable backend identifier; the returned string has static lifetime. */
const char *fusion_mem_backend_name(void);

#ifdef __cplusplus
}
#endif

#endif /* FUSION_MEMORY_H */
