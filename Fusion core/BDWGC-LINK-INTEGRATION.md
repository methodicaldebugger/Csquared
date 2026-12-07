# Opt-in BDWGC native link integration

This overlay modifies `main.rs` and `llvm_backend.rs` from the supplied
`fusion-forchatgpt(9).zip` source snapshot.

Set `FUSION_GC_BACKEND=bdwgc` to:
- emit a call to `fusion_mem_init()` at native program entry;
- link the Fusion memory adapter archive and BDWGC import/static library;
- copy the BDWGC runtime DLL next to the produced executable on Windows.

Required environment variables:

- `FUSION_MEMORY_RUNTIME_LIB`: full path to `fusion_memory_bdwgc.lib`
- `FUSION_BDWGC_LIBRARY`: full path to BDWGC's `gc.lib`
- `FUSION_BDWGC_DLL`: full path to `gc.dll` (Windows only)

Set `FUSION_GC_BACKEND=none` or leave it unset to preserve the existing
non-GC link behaviour.

This is initialization and link plumbing only. It does not migrate any
Fusion allocation site to BDWGC. The existing heap arena, tuple allocator,
reference counts and cleanup paths remain unchanged.

No Cargo tests were run while preparing this overlay.
