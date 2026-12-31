#include "card.h"

#include <stdbool.h>
#include <string.h>

#include "driver/sdmmc_host.h"
#include "esp_attr.h"
#include "esp_err.h"
#include "sdmmc_cmd.h"
#include "soc/gpio_num.h"

enum { CARD_SECTOR_BYTES = 512 };

// Internal DMA-capable bounce buffer; caller buffers may be unaligned or in PSRAM.
static DMA_ATTR uint8_t sector_buf[CARD_SECTOR_BYTES];
static sdmmc_card_t card;
static uint32_t sectors;
static bool opened;

_Static_assert(sizeof(sector_buf) == CARD_SECTOR_BYTES, "512-byte eMMC sector");
_Static_assert(_Alignof(sector_buf) >= 4, "SDMMC IDMAC requires 4-byte alignment");

static void close_slot(void)
{
    sdmmc_host_deinit_slot(SDMMC_HOST_SLOT_1);
    memset(&card, 0, sizeof(card));
    sectors = 0;
    opened = false;
}

uint32_t card_open(void)
{
    if (opened) return sectors;

    sdmmc_host_t host = SDMMC_HOST_DEFAULT();
    host.slot = SDMMC_HOST_SLOT_1;
    // C606 wires 4-bit SDR at 3.3 V; clear 8-bit and DDR from SDMMC_HOST_DEFAULT.
    host.flags = SDMMC_HOST_FLAG_4BIT | SDMMC_HOST_FLAG_1BIT | SDMMC_HOST_FLAG_DEINIT_ARG;
    host.max_freq_khz = SDMMC_FREQ_DEFAULT;

    // Override ESP32-S3 defaults (which collide with C606 LCD/I2C pins).
    sdmmc_slot_config_t slot = SDMMC_SLOT_CONFIG_DEFAULT();
    slot.width = 4;
    slot.clk = GPIO_NUM_13;
    slot.cmd = GPIO_NUM_14;
    slot.d0 = GPIO_NUM_16;
    slot.d1 = GPIO_NUM_17;
    slot.d2 = GPIO_NUM_18;
    slot.d3 = GPIO_NUM_15;
    slot.d4 = GPIO_NUM_NC;
    slot.d5 = GPIO_NUM_NC;
    slot.d6 = GPIO_NUM_NC;
    slot.d7 = GPIO_NUM_NC;
    slot.cd = SDMMC_SLOT_NO_CD;
    slot.wp = SDMMC_SLOT_NO_WP;
    slot.flags = SDMMC_SLOT_FLAG_INTERNAL_PULLUP;

    if (sdmmc_host_init() != ESP_OK) return 0;
    if (sdmmc_host_init_slot(SDMMC_HOST_SLOT_1, &slot) != ESP_OK) {
        sdmmc_host_deinit();
        return 0;
    }
    if (sdmmc_card_init(&host, &card) != ESP_OK) {
        close_slot();
        return 0;
    }
    if (!card.is_mem || !card.is_mmc || card.csd.sector_size != CARD_SECTOR_BYTES ||
        card.csd.capacity <= 0) {
        close_slot();
        return 0;
    }

    sectors = (uint32_t)card.csd.capacity;
    opened = true;
    return sectors;
}

uint32_t card_read(uint32_t sector, uint8_t *out, size_t count)
{
    if (!opened) return (uint32_t)ESP_ERR_INVALID_STATE;
    if (!out || count != CARD_SECTOR_BYTES || sector >= sectors) {
        return (uint32_t)ESP_ERR_INVALID_ARG;
    }

    esp_err_t err = sdmmc_read_sectors(&card, sector_buf, sector, 1);
    if (err != ESP_OK) return (uint32_t)err;

    memcpy(out, sector_buf, CARD_SECTOR_BYTES);
    return ESP_OK;
}
