idf_component_register(SRCS "entry.c" "panel.c" "board.c"
    INCLUDE_DIRS "." "${CMAKE_BINARY_DIR}"
    PRIV_REQUIRES app_update espcoredump esp_psram esp_timer esp_lcd esp_driver_gpio esp_driver_ledc
        esp_driver_uart esp_driver_i2c esp_driver_usb_serial_jtag bt esp_wifi esp_netif lwip)
add_prebuilt_library(vana "${CMAKE_BINARY_DIR}/libvana.a")
target_link_libraries(${COMPONENT_LIB} PRIVATE vana)
