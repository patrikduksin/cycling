#include "board.h"
#include "manifest.h"

#include <string.h>

#include "driver/usb_serial_jtag.h"
#include "esp_heap_caps.h"
#include "esp_ota_ops.h"
#include "esp_random.h"
#include "esp_system.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"

_Static_assert(sizeof(void *) == 4 && sizeof(size_t) == 4, "Xtensa ILP32");
_Static_assert(_Alignof(uint16_t) == 2, "native RGB565");
_Static_assert(CONFIG_ESP_MAIN_TASK_STACK_SIZE == C606_APP_STACK, "device.toml stack");
_Static_assert(CONFIG_ESP_COREDUMP_ENABLE_TO_NONE, "crash and intent share the coredump partition");
_Static_assert(CONFIG_SPIRAM_USE_MALLOC && CONFIG_SPIRAM_MALLOC_ALWAYSINTERNAL <= 16384,
               "large Blood allocations must prefer PSRAM");

uint32_t board_open(void)
{
    usb_serial_jtag_driver_config_t config = {.rx_buffer_size = 2048, .tx_buffer_size = 2048};
    return usb_serial_jtag_driver_install(&config);
}

uint64_t board_micros(void)
{
    return esp_timer_get_time();
}

void board_wait(uint32_t ms)
{
    vTaskDelay(pdMS_TO_TICKS(ms));
}

uint32_t board_slot(void)
{
    const esp_partition_t *app = esp_ota_get_running_partition();
    return app ? app->subtype : 0;
}

static uint32_t copy_field(const char *text, uint8_t *out, size_t capacity)
{
    size_t n = strlen(text);
    if (capacity < n) return 0;
    memcpy(out, text, n);
    return n;
}

uint32_t board_revision(uint8_t *out, size_t capacity)
{
    return copy_field(c606_revision, out, capacity);
}

uint32_t board_fitted(uint8_t *out, size_t capacity)
{
    return copy_field(c606_fitted, out, capacity);
}

uint32_t board_product(uint8_t *out, size_t capacity, uint16_t *fit_id)
{
    *fit_id = C606_FIT_PRODUCT;
    return copy_field(C606_PRODUCT, out, capacity);
}

uint32_t board_stack(void)
{
    return uxTaskGetStackHighWaterMark(NULL);
}

uint32_t board_heap(void)
{
    return heap_caps_get_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT);
}

uint32_t board_low_heap(void)
{
    return heap_caps_get_minimum_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT);
}

uint32_t board_psram(void)
{
    return heap_caps_get_free_size(MALLOC_CAP_SPIRAM);
}

uint32_t board_largest(void)
{
    return heap_caps_get_largest_free_block(MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
}

uint32_t board_random(void)
{
    return esp_random();
}

int32_t board_read(uint8_t *out, size_t capacity)
{
    return usb_serial_jtag_read_bytes(out, capacity, 0);
}

int32_t board_send(const uint8_t *bytes, size_t count)
{
    return usb_serial_jtag_write_bytes(bytes, count, pdMS_TO_TICKS(40));
}

void board_restart(void)
{
    usb_serial_jtag_wait_tx_done(pdMS_TO_TICKS(100));
    esp_restart();
}
