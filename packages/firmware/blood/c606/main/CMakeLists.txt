if(VANA_SENSOR_HOST)
    idf_component_register(SRCS "sensor_host.c" "sensor.c" INCLUDE_DIRS "." PRIV_REQUIRES bt)
    target_compile_definitions(${COMPONENT_LIB} PRIVATE VANA_SENSOR_HOST=1)
    return()
endif()
if(CONFIG_BT_NIMBLE_ROLE_CENTRAL)
    set(role "sensor.c")
else()
    set(role "phone.c")
endif()
idf_component_register(WHOLE_ARCHIVE SRCS "entry.c" "retained.c" "panel.c" "board.c" "ports.c" "flash.c" "card.c" "ble.c" "${role}" "wifi.c" "ntp.c" "tcp.c"
    INCLUDE_DIRS "." "${CMAKE_BINARY_DIR}"
    PRIV_REQUIRES app_update bootloader_support espcoredump esp_mm esp_psram esp_hw_support esp_timer esp_lcd esp_driver_gpio esp_driver_ledc spi_flash
        esp_driver_sdmmc sdmmc esp_driver_uart esp_driver_i2c esp_driver_usb_serial_jtag bt esp_wifi esp_netif lwip)
add_prebuilt_library(vana "${CMAKE_BINARY_DIR}/libvana.a")
set(rt "$ENV{ESP_CLANG}/../lib/clang-runtimes/xtensa-esp-unknown-elf/esp32s3/lib")
target_link_libraries(${COMPONENT_LIB} PRIVATE vana "${rt}/libclang_rt.builtins.a")
if(VANA_SENSOR_ARCHIVE)
    add_prebuilt_library(sensor_host "${VANA_SENSOR_ARCHIVE}")
    target_link_libraries(${COMPONENT_LIB} PRIVATE sensor_host)
    target_compile_definitions(${COMPONENT_LIB} PRIVATE VANA_DUAL_BLE=1)
endif()
target_link_options(${COMPONENT_LIB} INTERFACE "-Wl,--wrap=esp_partition_main_flash_region_safe")
if(NOT CONFIG_BT_NIMBLE_ROLE_CENTRAL)
    # The pinned host has no GAP callback to veto Just Works or a peer's SC debug key.
    target_link_options(${COMPONENT_LIB} INTERFACE
        "-Wl,--wrap=ble_sm_sc_io_action" "-Wl,--wrap=ble_sm_alg_gen_dhkey")
endif()
