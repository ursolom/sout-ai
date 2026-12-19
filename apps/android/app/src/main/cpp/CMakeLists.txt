# One small native library: AAudio capture plus the UDP sender.
# AAudio ships with the NDK, so there is no dependency to fetch and
# nothing extra in the APK beyond this module.
cmake_minimum_required(VERSION 3.22)
project(sout_capture)

# CMake defaults to C++14 with the NDK toolchain; capture.cpp uses
# C++17 (if-init statements), so pin the standard explicitly.
set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

add_library(sout_capture SHARED capture.cpp)

# The callback runs every few milliseconds; keep it optimized and
# free of anything that could pause it.
target_compile_options(sout_capture PRIVATE -O3 -Wall -Wextra)

target_link_libraries(sout_capture aaudio log)
