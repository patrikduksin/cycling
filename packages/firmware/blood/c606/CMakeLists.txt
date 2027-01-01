cmake_minimum_required(VERSION 3.16)
if(VANA_SENSOR_HOST)
    # IDF's generated files would otherwise pull in unrelated component libraries.
    set(CMAKE_ADD_CUSTOM_COMMAND_DEPENDS_EXPLICIT_ONLY ON)
endif()
set(COMPONENTS main)
include($ENV{IDF_PATH}/tools/cmake/project.cmake)
project(${VANA_PRODUCT})
# ccache rewrites the generated vana.h debug path even with IDF's prefix maps.
set_property(TARGET __idf_main PROPERTY RULE_LAUNCH_COMPILE "")
if(VANA_SENSOR_HOST)
    # Keep IDF's compilation rules but leave the controller in the phone image.
    set(host "$<FILTER:$<TARGET_OBJECTS:__idf_bt>,INCLUDE,/(host/nimble|porting/mem)/>")
    set(archive "${CMAKE_CURRENT_SOURCE_DIR}/sensor_archive.py")
    add_custom_command(OUTPUT libsensor.a
        COMMAND "${PYTHON}" "${archive}" "${CMAKE_LINKER}" "${CMAKE_OBJCOPY}" "${CMAKE_NM}" "${CMAKE_AR}"
                "$<TARGET_OBJECTS:__idf_main>" "${host}"
        DEPENDS "${archive}" "$<TARGET_OBJECTS:__idf_main>" "${host}"
        COMMAND_EXPAND_LISTS VERBATIM)
    add_custom_target(sensor_host DEPENDS libsensor.a)
    return()
endif()
target_sources(${CMAKE_PROJECT_NAME}.elf PRIVATE "${CMAKE_BINARY_DIR}/revision.c")
set_property(TARGET ${CMAKE_PROJECT_NAME}.elf APPEND PROPERTY LINK_DEPENDS "${IDF_TOOLCHAIN_BUILD_DIR}/ldflags")
# The vendor linker matches section wildcards much faster in the C locale.
set_property(TARGET ${CMAKE_PROJECT_NAME}.elf PROPERTY CXX_LINKER_LAUNCHER "${CMAKE_COMMAND};-E;env;LC_ALL=C")
