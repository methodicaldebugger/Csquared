# CMake generated Testfile for 
# Source directory: C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory
# Build directory: C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/build
# 
# This file includes the relevant testing commands required for 
# testing this directory and lists subdirectories to be tested as well.
if(CTEST_CONFIGURATION_TYPE MATCHES "^([Dd][Ee][Bb][Uu][Gg])$")
  add_test("fusion_memory_smoke" "C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/build/Debug/fusion_memory_smoke.exe")
  set_tests_properties("fusion_memory_smoke" PROPERTIES  _CMAKE_TEST_BUILD_DEPENDS "C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/build/Debug/fusion_memory_smoke.exe" _BACKTRACE_TRIPLES "C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/CMakeLists.txt;58;add_test;C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/CMakeLists.txt;0;")
elseif(CTEST_CONFIGURATION_TYPE MATCHES "^([Rr][Ee][Ll][Ee][Aa][Ss][Ee])$")
  add_test("fusion_memory_smoke" "C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/build/Release/fusion_memory_smoke.exe")
  set_tests_properties("fusion_memory_smoke" PROPERTIES  _CMAKE_TEST_BUILD_DEPENDS "C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/build/Release/fusion_memory_smoke.exe" _BACKTRACE_TRIPLES "C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/CMakeLists.txt;58;add_test;C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/CMakeLists.txt;0;")
elseif(CTEST_CONFIGURATION_TYPE MATCHES "^([Mm][Ii][Nn][Ss][Ii][Zz][Ee][Rr][Ee][Ll])$")
  add_test("fusion_memory_smoke" "C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/build/MinSizeRel/fusion_memory_smoke.exe")
  set_tests_properties("fusion_memory_smoke" PROPERTIES  _CMAKE_TEST_BUILD_DEPENDS "C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/build/MinSizeRel/fusion_memory_smoke.exe" _BACKTRACE_TRIPLES "C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/CMakeLists.txt;58;add_test;C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/CMakeLists.txt;0;")
elseif(CTEST_CONFIGURATION_TYPE MATCHES "^([Rr][Ee][Ll][Ww][Ii][Tt][Hh][Dd][Ee][Bb][Ii][Nn][Ff][Oo])$")
  add_test("fusion_memory_smoke" "C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/build/RelWithDebInfo/fusion_memory_smoke.exe")
  set_tests_properties("fusion_memory_smoke" PROPERTIES  _CMAKE_TEST_BUILD_DEPENDS "C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/build/RelWithDebInfo/fusion_memory_smoke.exe" _BACKTRACE_TRIPLES "C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/CMakeLists.txt;58;add_test;C:/Users/zapla/OneDrive/Namizje/programming/rust/fusion/Fusion core/runtime/memory/CMakeLists.txt;0;")
else()
  add_test("fusion_memory_smoke" NOT_AVAILABLE)
endif()
