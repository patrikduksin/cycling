#include "panel.h"
#include "manifest.h"

#include <string.h>

#include "driver/gpio.h"
#include "driver/ledc.h"
#include "esp_attr.h"
#include "esp_lcd_panel_io.h"
#include "esp_rom_sys.h"
#include "freertos/FreeRTOS.h"
#include "freertos/semphr.h"
#include "freertos/task.h"

enum { STRIP_ROWS = 16 };
static DMA_ATTR uint16_t strip[STRIP_ROWS * C606_WIDTH];
static esp_lcd_panel_io_handle_t io;
static SemaphoreHandle_t done;
static size_t next_y = C606_HEIGHT;
static uint32_t brightness = 100;
static bool lit;

static bool strip_done(esp_lcd_panel_io_handle_t handle, esp_lcd_panel_io_event_data_t *event,
                       void *context)
{
    (void)handle;
    (void)event;
    BaseType_t woken = pdFALSE;
    xSemaphoreGiveFromISR((SemaphoreHandle_t)context, &woken);
    return woken == pdTRUE;
}

static esp_err_t configure_panel(esp_lcd_panel_io_handle_t handle)
{
    static const struct {
        uint8_t command;
        uint8_t length;
        uint8_t data[14];
    } init[] = {
        {0x36, 1, {0}},
        {0x3a, 1, {0x55}},
        {0xb2, 5, {0x0c, 0x0c, 0, 0x33, 0x33}},
        {0xb7, 1, {0x74}},
        {0xbb, 1, {0x1e}},
        {0xc0, 1, {0x2c}},
        {0xc2, 1, {1}},
        {0xc3, 1, {0x10}},
        {0xc4, 1, {0x20}},
        {0xc6, 1, {0x0f}},
        {0xd0, 2, {0xa4, 0xa1}},
        {0xe0, 14, {0xf0, 6, 0x0b, 6, 7, 0x25, 0x34, 0x44, 0x4a, 0x38, 0x14, 0x13, 0x2e, 0x34}},
        {0xe1, 14, {0xf0, 0x0c, 0x10, 0x0a, 9, 6, 0x33, 0x43, 0x49, 0x36, 0x12, 0x14, 0x2a, 0x32}},
        {0xe9, 3, {0x11, 0x11, 3}},
        {0x21, 0, {0}},
        {0x29, 0, {0}},
    };

    esp_err_t err = esp_lcd_panel_io_tx_param(handle, 0x01, NULL, 0);
    if (err != ESP_OK) return err;
    vTaskDelay(pdMS_TO_TICKS(150) + 1);
    err = esp_lcd_panel_io_tx_param(handle, 0x11, NULL, 0);
    if (err != ESP_OK) return err;
    vTaskDelay(pdMS_TO_TICKS(120) + 1);
    for (size_t i = 0; i < sizeof(init) / sizeof(init[0]); ++i) {
        err = esp_lcd_panel_io_tx_param(handle, init[i].command, init[i].data, init[i].length);
        if (err != ESP_OK) return err;
        esp_rom_delay_us(2000);
    }

    const uint8_t columns[] = {0, 0, (C606_WIDTH - 1) >> 8, (uint8_t)(C606_WIDTH - 1)};
    return esp_lcd_panel_io_tx_param(handle, 0x2a, columns, sizeof(columns));
}

uint32_t panel_init(void)
{
    static StaticSemaphore_t completion;
    if (done) return ESP_ERR_INVALID_STATE;
    done = xSemaphoreCreateBinaryStatic(&completion);

    const ledc_timer_config_t timer = {
        .speed_mode = LEDC_LOW_SPEED_MODE,
        .timer_num = LEDC_TIMER_0,
        .duty_resolution = LEDC_TIMER_10_BIT,
        .freq_hz = 20000,
        .clk_cfg = LEDC_USE_APB_CLK,
    };
    const ledc_channel_config_t light = {
        .gpio_num = GPIO_NUM_45,
        .speed_mode = LEDC_LOW_SPEED_MODE,
        .channel = LEDC_CHANNEL_0,
        .timer_sel = LEDC_TIMER_0,
        .duty = 0,
    };
    esp_err_t err = ledc_timer_config(&timer);
    if (err != ESP_OK) return (uint32_t)err;
    err = ledc_channel_config(&light);
    if (err != ESP_OK) return (uint32_t)err;
    const gpio_config_t read_strobe = {
        .pin_bit_mask = 1ULL << GPIO_NUM_39,
        .mode = GPIO_MODE_OUTPUT,
    };
    err = gpio_set_level(GPIO_NUM_39, 1);
    if (err != ESP_OK) return (uint32_t)err;
    err = gpio_config(&read_strobe);
    if (err != ESP_OK) return (uint32_t)err;

    const esp_lcd_i80_bus_config_t wiring = {
        .dc_gpio_num = GPIO_NUM_40,
        .wr_gpio_num = GPIO_NUM_3,
        .data_gpio_nums = {4, 38, 5, 37, 6, 36, 7, 35, 8, 34, 9, 33, 10, 47, 11, 48},
        .bus_width = 16,
        .max_transfer_bytes = sizeof(strip),
        // IDF truncates the WR divisor. 240 MHz / 2 / 8 gives exactly 15 MHz.
        .clk_src = LCD_CLK_SRC_PLL240M,
    };
    const esp_lcd_panel_io_i80_config_t config = {
        .cs_gpio_num = GPIO_NUM_2,
        .pclk_hz = 15000000,
        .flags.pclk_idle_low = 1,
        .dc_levels.dc_data_level = 1,
        // I80 expands each parameter byte to one bus cycle and leaves RGB565 intact.
        .lcd_cmd_bits = 8,
        .lcd_param_bits = 8,
        .trans_queue_depth = 1,
        .on_color_trans_done = strip_done,
        .user_ctx = done,
    };
    esp_lcd_i80_bus_handle_t bus;
    err = esp_lcd_new_i80_bus(&wiring, &bus);
    if (err != ESP_OK) return (uint32_t)err;
    esp_lcd_panel_io_handle_t handle;
    err = esp_lcd_new_panel_io_i80(bus, &config, &handle);
    if (err != ESP_OK) {
        esp_lcd_del_i80_bus(bus);
        return (uint32_t)err;
    }
    err = configure_panel(handle);
    if (err != ESP_OK) {
        esp_lcd_panel_io_del(handle);
        esp_lcd_del_i80_bus(bus);
        return (uint32_t)err;
    }
    io = handle;
    return ESP_OK;
}

uint32_t panel_brightness(uint32_t percent)
{
    if (!io || percent > 100) return ESP_ERR_INVALID_ARG;
    brightness = percent;
    if (!lit) return ESP_OK;
    esp_err_t err = ledc_set_duty(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0, 1023 * percent / 100);
    if (err != ESP_OK) return err;
    return ledc_update_duty(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0);
}

static esp_err_t light_after_first_frame(size_t y, size_t end)
{
    static bool written[C606_HEIGHT];
    static size_t remaining = C606_HEIGHT;
    if (!remaining) return ESP_OK;
    for (; y < end; ++y) {
        if (!written[y]) {
            written[y] = true;
            --remaining;
        }
    }
    if (remaining) return ESP_OK;
    lit = true;
    return (esp_err_t)panel_brightness(brightness);
}

uint32_t panel_write(uint32_t y, const uint16_t *pixels, size_t count)
{
    if (!io) return ESP_ERR_INVALID_STATE;
    size_t rows = count / C606_WIDTH;
    if (!pixels || !rows || rows > STRIP_ROWS || count % C606_WIDTH || y > C606_HEIGHT - rows) {
        return ESP_ERR_INVALID_ARG;
    }

    // Continue a contiguous run with RAMWRC. A gap starts a new window to the bottom.
    int command = 0x3c;
    if (y != next_y) {
        const uint8_t window[] = {
            (uint8_t)(y >> 8), (uint8_t)y, (C606_HEIGHT - 1) >> 8, (uint8_t)(C606_HEIGHT - 1),
        };
        esp_err_t err = esp_lcd_panel_io_tx_param(io, 0x2b, window, sizeof(window));
        if (err != ESP_OK) return (uint32_t)err;
        command = 0x2c;
    }
    size_t bytes = count * sizeof(*pixels);
    memcpy(strip, pixels, bytes);
    esp_err_t err = esp_lcd_panel_io_tx_color(io, command, strip, bytes);
    if (err != ESP_OK) {
        next_y = C606_HEIGHT;
        return (uint32_t)err;
    }
    if (xSemaphoreTake(done, pdMS_TO_TICKS(100)) != pdTRUE) {
        // DMA may still own strip. Keep it and its callback alive until reboot.
        io = NULL;
        return ESP_ERR_TIMEOUT;
    }
    next_y = y + rows;
    err = light_after_first_frame(y, next_y);
    if (err != ESP_OK) io = NULL;
    return (uint32_t)err;
}
