# One small native library: AAudio capture plus the UDP sender.
# AAudio ships with the NDK, so there is no dependency to fetch and
# nothing extra in the APK beyond this module.
cmake_minimum_required(VERSION 3.22)
project(sout_capture)

add_library(sout_capture SHARED capture.cpp)

# The callback runs every few milliseconds; keep it optimized and
# free of anything that could pause it.
target_compile_options(sout_capture PRIVATE -O3 -Wall -Wextra)

target_link_libraries(sout_capture aaudio log)
