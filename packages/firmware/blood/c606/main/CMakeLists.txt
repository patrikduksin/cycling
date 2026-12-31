idf_component_register(WHOLE_ARCHIVE SRCS "entry.c" "panel.c" "board.c" "ports.c" "memory.c" "card.c" "ble.c" "wifi.c"
    INCLUDE_DIRS "." "${CMAKE_BINARY_DIR}"
    PRIV_REQUIRES app_update espcoredump esp_psram esp_timer esp_lcd esp_driver_gpio esp_driver_ledc spi_flash
        esp_driver_sdmmc sdmmc esp_driver_uart esp_driver_i2c esp_driver_usb_serial_jtag bt esp_wifi esp_netif lwip)
add_prebuilt_library(vana "${CMAKE_BINARY_DIR}/libvana.a")
set(rt "$ENV{ESP_CLANG}/../lib/clang-runtimes/xtensa-esp-unknown-elf/esp32s3/lib")
target_link_libraries(${COMPONENT_LIB} PRIVATE vana "${rt}/libclang_rt.builtins.a")
