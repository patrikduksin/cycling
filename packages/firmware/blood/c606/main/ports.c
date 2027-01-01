#include "board.h"

#include "driver/i2c_master.h"
#include "driver/uart.h"
#include "hal/uart_ll.h"
#include "freertos/FreeRTOS.h"
#include "freertos/queue.h"

static i2c_master_dev_handle_t touch;
static QueueHandle_t companion_events;
static QueueHandle_t gps_events;

uint32_t board_touch_open(void)
{
    i2c_master_bus_handle_t bus;
    i2c_master_bus_config_t config = {
        .i2c_port = I2C_NUM_0,
        .sda_io_num = GPIO_NUM_21,
        .scl_io_num = GPIO_NUM_12,
        .clk_source = I2C_CLK_SRC_DEFAULT,
        .glitch_ignore_cnt = 7,
        .flags.enable_internal_pullup = true,
    };
    i2c_device_config_t dev = {
        .dev_addr_length = I2C_ADDR_BIT_LEN_7,
        .device_address = 0x5a,
        .scl_speed_hz = 100000,
    };
    if (i2c_new_master_bus(&config, &bus) != ESP_OK) return 0;
    return i2c_master_bus_add_device(bus, &dev, &touch) == ESP_OK;
}

uint32_t board_touch_read(const uint8_t *command, size_t len, uint8_t *out, size_t count, uint32_t ms)
{
    return i2c_master_transmit_receive(touch, command, len, out, count, ms) == ESP_OK;
}

uint32_t board_touch_write(const uint8_t *command, size_t len, uint32_t ms)
{
    return i2c_master_transmit(touch, command, len, ms) == ESP_OK;
}

static bool serial_open(uart_port_t port, int baud, int rx, int tx, QueueHandle_t *events)
{
    const uart_config_t config = {
        .baud_rate = baud,
        .data_bits = UART_DATA_8_BITS,
        .parity = UART_PARITY_DISABLE,
        .stop_bits = UART_STOP_BITS_1,
        .flow_ctrl = UART_HW_FLOWCTRL_DISABLE,
        .source_clk = UART_SCLK_DEFAULT,
    };
    if (uart_param_config(port, &config) != ESP_OK ||
        uart_set_pin(port, tx, rx, UART_PIN_NO_CHANGE, UART_PIN_NO_CHANGE) != ESP_OK) return false;
    return uart_driver_install(port, 8192, 0, 64, events, 0) == ESP_OK;
}

uint32_t board_serial_open(void)
{
    bool companion = serial_open(UART_NUM_2, 115200, 41, 42, &companion_events);
    bool gps = serial_open(UART_NUM_0, 921600, 0, UART_PIN_NO_CHANGE, &gps_events);
    // The receiver holds RX low while starting. A burst of break events can
    // fill the queue before the first sentence. Keep framing and FIFO faults.
    if (gps && (uart_disable_intr_mask(UART_NUM_0, UART_INTR_BRK_DET) != ESP_OK ||
                uart_enable_intr_mask(UART_NUM_0, UART_INTR_FRAM_ERR) != ESP_OK ||
                uart_set_rx_full_threshold(UART_NUM_0, 64) != ESP_OK ||
                uart_set_rx_timeout(UART_NUM_0, 32) != ESP_OK)) {
        uart_driver_delete(UART_NUM_0);
        gps_events = NULL;
        gps = false;
    }
    return (companion ? 1 : 0) | (gps ? 2 : 0);
}

static int32_t drain(uart_port_t port, QueueHandle_t queue, uint8_t *out, size_t capacity)
{
    if (!queue) return -1;
    uart_event_t event;
    int32_t lost = uxQueueSpacesAvailable(queue) == 0;
    while (xQueueReceive(queue, &event, 0)) {
        if (event.type != UART_DATA) lost |= 1 << event.type;
    }
    if (lost) {
        uart_flush_input(port);
        return -lost;
    }
    return uart_read_bytes(port, out, capacity, 0);
}

int32_t board_gps(uint8_t *out, size_t capacity)
{
    return drain(UART_NUM_0, gps_events, out, capacity);
}

int32_t board_companion(uint8_t *out, size_t capacity)
{
    return drain(UART_NUM_2, companion_events, out, capacity);
}

uint32_t board_command(const uint8_t *bytes, size_t count)
{
    if (!companion_events || count != 16) return 0;
    if (uart_write_bytes(UART_NUM_2, bytes, count) != (int)count) return 0;
    return uart_wait_tx_done(UART_NUM_2, pdMS_TO_TICKS(20)) == ESP_OK;
}
