cmake_minimum_required(VERSION 3.20)
project(fusion_memory_bdwgc C)
set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded$<$<CONFIG:Debug>:Debug>")

set(CMAKE_C_STANDARD 11)
set(CMAKE_C_STANDARD_REQUIRED ON)
set(CMAKE_C_EXTENSIONS OFF)

set(BDWGC_ROOT "" CACHE PATH "Root directory of the built BDWGC source tree")

find_path(BDWGC_INCLUDE_DIR
    NAMES gc.h
    HINTS
        "${BDWGC_ROOT}/include"
        "${BDWGC_ROOT}"
)

find_library(BDWGC_LIBRARY
    NAMES gc
    HINTS
        "${BDWGC_ROOT}/build/Release"
        "${BDWGC_ROOT}/build"
        "${BDWGC_ROOT}/lib"
)

if(NOT BDWGC_INCLUDE_DIR)
    message(FATAL_ERROR
        "Could not find gc.h. Set -DBDWGC_ROOT=<path-to-bdwgc>.")
endif()

if(NOT BDWGC_LIBRARY)
    message(FATAL_ERROR
        "Could not find the BDWGC library. Build BDWGC first and set -DBDWGC_ROOT=<path-to-bdwgc>.")
endif()

add_library(fusion_memory_bdwgc STATIC
    bdwgc_backend.c
)

target_include_directories(fusion_memory_bdwgc
    PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}"
    PRIVATE "${BDWGC_INCLUDE_DIR}"
)

target_link_libraries(fusion_memory_bdwgc
    PUBLIC "${BDWGC_LIBRARY}"
)

# Backend-neutral system allocator. This is the compatibility/default
# implementation for native builds that do not enable a tracing collector.
add_library(fusion_memory_system STATIC
    system_backend.c
)
target_include_directories(fusion_memory_system
    PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}"
)

add_executable(fusion_memory_system_smoke
    tests/system_smoke.c
)
target_link_libraries(fusion_memory_system_smoke
    PRIVATE fusion_memory_system
)

add_executable(fusion_memory_smoke
    tests/smoke.c
)

target_link_libraries(fusion_memory_smoke
    PRIVATE fusion_memory_bdwgc
)

# Collector-specific lifecycle tests exercise actual finalizer invocation and
# the distinction between scanned and atomic allocations.
add_executable(fusion_memory_finalizer_smoke
    tests/finalizer_smoke.c
)
target_include_directories(fusion_memory_finalizer_smoke
    PRIVATE "${BDWGC_INCLUDE_DIR}"
)
target_link_libraries(fusion_memory_finalizer_smoke
    PRIVATE fusion_memory_bdwgc
)

# Exercise the exact header offsets and destructor-slot exchange used by
# Fusion's generated aggregate/closure heap finalizer.
add_executable(fusion_heap_finalizer_smoke
    tests/fusion_heap_finalizer_smoke.c
)
target_include_directories(fusion_heap_finalizer_smoke
    PRIVATE "${BDWGC_INCLUDE_DIR}"
)
target_link_libraries(fusion_heap_finalizer_smoke
    PRIVATE fusion_memory_bdwgc
)

# Exercise scanned pointer-to-integer slots, tuple finalization, and container
# reachability independently of the compiler integration test.
add_executable(fusion_tuple_finalizer_smoke
    tests/fusion_tuple_finalizer_smoke.c
)
target_include_directories(fusion_tuple_finalizer_smoke
    PRIVATE "${BDWGC_INCLUDE_DIR}"
)
target_link_libraries(fusion_tuple_finalizer_smoke
    PRIVATE fusion_memory_bdwgc
)

enable_testing()
add_test(NAME fusion_memory_system_smoke COMMAND fusion_memory_system_smoke)
add_test(NAME fusion_memory_smoke COMMAND fusion_memory_smoke)
add_test(NAME fusion_memory_finalizer_smoke COMMAND fusion_memory_finalizer_smoke)
add_test(NAME fusion_heap_finalizer_smoke COMMAND fusion_heap_finalizer_smoke)
add_test(NAME fusion_tuple_finalizer_smoke COMMAND fusion_tuple_finalizer_smoke)

add_executable(fusion_memory_root_frame_smoke
    tests/root_frame_smoke.c
)
target_link_libraries(fusion_memory_root_frame_smoke
    PRIVATE fusion_memory_system
)
add_test(NAME fusion_memory_root_frame_smoke COMMAND fusion_memory_root_frame_smoke)

# This test is deliberately linked to BDWGC, not the system allocator, so it
# exercises conservative stack-root visibility with the collector enabled.
add_executable(fusion_memory_bdwgc_root_frame_smoke
    tests/bdwgc_root_frame_smoke.c
)
target_include_directories(fusion_memory_bdwgc_root_frame_smoke
    PRIVATE "${BDWGC_INCLUDE_DIR}"
)
target_link_libraries(fusion_memory_bdwgc_root_frame_smoke
    PRIVATE fusion_memory_bdwgc
)
add_test(NAME fusion_memory_bdwgc_root_frame_smoke
    COMMAND fusion_memory_bdwgc_root_frame_smoke
)

if(WIN32)
    find_file(BDWGC_RUNTIME_DLL
        NAMES gc.dll
        HINTS
            "${BDWGC_ROOT}/build/Release"
            "${BDWGC_ROOT}/build"
            "${BDWGC_ROOT}/bin"
    )

    if(BDWGC_RUNTIME_DLL)
        add_custom_command(TARGET fusion_memory_smoke POST_BUILD
            COMMAND ${CMAKE_COMMAND} -E copy_if_different
                "${BDWGC_RUNTIME_DLL}"
                "$<TARGET_FILE_DIR:fusion_memory_smoke>"
        )
        add_custom_command(TARGET fusion_memory_finalizer_smoke POST_BUILD
            COMMAND ${CMAKE_COMMAND} -E copy_if_different
                "${BDWGC_RUNTIME_DLL}"
                "$<TARGET_FILE_DIR:fusion_memory_finalizer_smoke>"
        )
        add_custom_command(TARGET fusion_heap_finalizer_smoke POST_BUILD
            COMMAND ${CMAKE_COMMAND} -E copy_if_different
                "${BDWGC_RUNTIME_DLL}"
                "$<TARGET_FILE_DIR:fusion_heap_finalizer_smoke>"
        )
        add_custom_command(TARGET fusion_tuple_finalizer_smoke POST_BUILD
            COMMAND ${CMAKE_COMMAND} -E copy_if_different
                "${BDWGC_RUNTIME_DLL}"
                "$<TARGET_FILE_DIR:fusion_tuple_finalizer_smoke>"
        )
        add_custom_command(TARGET fusion_memory_bdwgc_root_frame_smoke POST_BUILD
            COMMAND ${CMAKE_COMMAND} -E copy_if_different
                "${BDWGC_RUNTIME_DLL}"
                "$<TARGET_FILE_DIR:fusion_memory_bdwgc_root_frame_smoke>"
        )
    else()
        message(FATAL_ERROR
            "Could not find gc.dll. Expected it under BDWGC_ROOT/build/Release.")
    endif()
endif()
