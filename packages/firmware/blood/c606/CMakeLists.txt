cmake_minimum_required(VERSION 3.16)
set(COMPONENTS main)
include($ENV{IDF_PATH}/tools/cmake/project.cmake)
project(${VANA_PRODUCT})
target_sources(${CMAKE_PROJECT_NAME}.elf PRIVATE "${CMAKE_BINARY_DIR}/revision.c")
set_property(TARGET ${CMAKE_PROJECT_NAME}.elf APPEND PROPERTY LINK_DEPENDS "${IDF_TOOLCHAIN_BUILD_DIR}/ldflags")
# The vendor linker matches section wildcards much faster in the C locale.
set_property(TARGET ${CMAKE_PROJECT_NAME}.elf PROPERTY CXX_LINKER_LAUNCHER "${CMAKE_COMMAND};-E;env;LC_ALL=C")
