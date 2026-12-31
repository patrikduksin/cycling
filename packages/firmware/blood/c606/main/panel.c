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
static esp_lcd_i80_bus_handle_t bus;

static bool strip_done(esp_lcd_panel_io_handle_t handle, esp_lcd_panel_io_event_data_t *event,
                       void *context)
{
    (void)handle;
    (void)event;
    BaseType_t woken = pdFALSE;
    xSemaphoreGiveFromISR((SemaphoreHandle_t)context, &woken);
    return woken == pdTRUE;
}

uint32_t panel_init(uint32_t clock_hz)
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
        .pclk_hz = clock_hz,
        .flags.pclk_idle_low = 1,
        .dc_levels.dc_data_level = 1,
        // I80 expands each parameter byte to one bus cycle and leaves RGB565 intact.
        .lcd_cmd_bits = 8,
        .lcd_param_bits = 8,
        .trans_queue_depth = 1,
        .on_color_trans_done = strip_done,
        .user_ctx = done,
    };
    err = esp_lcd_new_i80_bus(&wiring, &bus);
    if (err != ESP_OK) return (uint32_t)err;
    esp_lcd_panel_io_handle_t handle;
    err = esp_lcd_new_panel_io_i80(bus, &config, &handle);
    if (err != ESP_OK) {
        esp_lcd_del_i80_bus(bus);
        return (uint32_t)err;
    }
    io = handle;
    return ESP_OK;
}

void board_panel_close(void)
{
    esp_lcd_panel_io_del(io);
    esp_lcd_del_i80_bus(bus);
    io = NULL;
}

void board_panel_wait(uint32_t ms)
{
    vTaskDelay(pdMS_TO_TICKS(ms) + 1);
}

void board_delay_us(uint32_t us)
{
    esp_rom_delay_us(us);
}

uint32_t board_panel_command(uint32_t op, const uint8_t *data, size_t count)
{
    if (!io) return ESP_ERR_INVALID_STATE;
    return esp_lcd_panel_io_tx_param(io, op, data, count);
}

uint32_t panel_brightness(uint32_t duty)
{
    if (!io) return ESP_ERR_INVALID_STATE;
    esp_err_t err = ledc_set_duty(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0, duty);
    if (err != ESP_OK) return err;
    return ledc_update_duty(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0);
}

uint32_t panel_write(uint32_t op, uint32_t timeout_ms, const uint16_t *pixels, size_t count)
{
    if (!io) return ESP_ERR_INVALID_STATE;
    if (!pixels || !count || count > sizeof(strip) / sizeof(*strip)) return ESP_ERR_INVALID_ARG;
    size_t bytes = count * sizeof(*pixels);
    memcpy(strip, pixels, bytes);
    esp_err_t err = esp_lcd_panel_io_tx_color(io, op, strip, bytes);
    if (err != ESP_OK) return (uint32_t)err;
    if (xSemaphoreTake(done, pdMS_TO_TICKS(timeout_ms)) != pdTRUE) {
        // DMA may still own strip. Keep it and its callback alive until reboot.
        io = NULL;
        return ESP_ERR_TIMEOUT;
    }
    return ESP_OK;
}
