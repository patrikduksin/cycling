cmake_minimum_required(VERSION 3.16)
set(COMPONENTS main)
include($ENV{IDF_PATH}/tools/cmake/project.cmake)
project(${VANA_PRODUCT})
target_sources(${CMAKE_PROJECT_NAME}.elf PRIVATE "${CMAKE_BINARY_DIR}/revision.c")
# The vendor linker matches section wildcards much faster in the C locale.
set_property(TARGET ${CMAKE_PROJECT_NAME}.elf PROPERTY CXX_LINKER_LAUNCHER "${CMAKE_COMMAND};-E;env;LC_ALL=C")
