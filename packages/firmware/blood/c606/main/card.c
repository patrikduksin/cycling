#include "card.h"

#include <string.h>

#include "driver/sdmmc_host.h"
#include "esp_attr.h"
#include "esp_err.h"
#include "esp_private/sdmmc_common.h"
#include "sdmmc_cmd.h"
#include "soc/gpio_num.h"

enum { CARD_SECTOR_BYTES = 512 };

// Internal DMA-capable bounce buffer; caller buffers may be unaligned or in PSRAM.
static DMA_ATTR uint8_t sector_buf[CARD_SECTOR_BYTES];
static DMA_ATTR uint8_t write_buf[CARD_SECTOR_BYTES];
static sdmmc_card_t card;
static uint32_t sectors;

_Static_assert(_Alignof(sector_buf) >= 4 && _Alignof(write_buf) >= 4, "SDMMC IDMAC requires 4-byte alignment");

uint32_t card_open(void)
{
    if (sectors) return sectors;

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
    if (sdmmc_card_init(&host, &card) != ESP_OK || !card.is_mem || !card.is_mmc ||
        card.csd.sector_size != CARD_SECTOR_BYTES || card.csd.capacity <= 0) {
        sdmmc_host_deinit_slot(SDMMC_HOST_SLOT_1);
        memset(&card, 0, sizeof(card));
        return 0;
    }

    sectors = (uint32_t)card.csd.capacity;
    return sectors;
}

uint32_t card_read(uint32_t sector, uint8_t *out, size_t count)
{
    if (!sectors) return (uint32_t)ESP_ERR_INVALID_STATE;
    if (!out || count != CARD_SECTOR_BYTES || sector >= sectors) {
        return (uint32_t)ESP_ERR_INVALID_ARG;
    }

    esp_err_t err = sdmmc_read_sectors(&card, sector_buf, sector, 1);
    if (err != ESP_OK) return (uint32_t)err;

    memcpy(out, sector_buf, CARD_SECTOR_BYTES);
    return ESP_OK;
}

bool card_sector_mode(void)
{
    return (card.ocr & MMC_OCR_SECTOR_MODE) != 0;
}

// IDF's sdmmc_write_sectors hides the first CMD13 error and the R1 error bits.
static bool send_r1(sdmmc_command_t *cmd, uint32_t *r1)
{
    if (!sectors || !r1 || sdmmc_send_cmd(&card, cmd) != ESP_OK) return false;
    *r1 = MMC_R1(cmd->response);
    return true;
}

static bool transfer(uint32_t opcode, uint32_t arg, uint32_t *r1)
{
    sdmmc_command_t cmd = {
        .opcode = opcode,
        .arg = arg,
        .flags = SCF_CMD_ADTC | SCF_RSP_R1 |
                 (opcode == MMC_SEND_EXT_CSD ? SCF_CMD_READ : SCF_WAIT_BUSY),
        .data = write_buf,
        .blklen = sizeof(write_buf),
        .datalen = sizeof(write_buf),
        .buflen = sizeof(write_buf),
        .timeout_ms = 500,
    };
    return send_r1(&cmd, r1);
}

bool card_ext_csd(uint8_t *out, size_t count, uint32_t *r1)
{
    if (!out || count != sizeof(write_buf) || !transfer(MMC_SEND_EXT_CSD, 0, r1)) return false;
    memcpy(out, write_buf, sizeof(write_buf));
    return true;
}

static bool program(uint32_t sector, const uint8_t *data, size_t count, uint32_t *r1)
{
    if (!data || count != sizeof(write_buf) || sector >= sectors) return false;
    uint64_t arg = card_sector_mode() ? sector : (uint64_t)sector * CARD_SECTOR_BYTES;
    if (arg > UINT32_MAX) return false;
    memcpy(write_buf, data, sizeof(write_buf));
    return transfer(MMC_WRITE_BLOCK_SINGLE, (uint32_t)arg, r1);
}

bool card_write(uint32_t sector, const uint8_t *data, size_t count, uint32_t *r1)
{
    return sector >= 2 && program(sector, data, count, r1);
}

bool card_replace_table(uint32_t copy, const uint8_t *data, size_t count, uint32_t *r1)
{
    return copy < 2 && program(copy, data, count, r1);
}

bool card_status(uint32_t *r1)
{
    sdmmc_command_t cmd = {
        .opcode = MMC_SEND_STATUS,
        .arg = MMC_ARG_RCA(card.rca),
        .flags = SCF_CMD_AC | SCF_RSP_R1,
        .timeout_ms = 150,
    };
    return send_r1(&cmd, r1);
}

uint32_t card_backoff(uint32_t delay_us)
{
    if (!delay_us) delay_us = SDMMC_READY_POLL_PERIOD_START_US;
    sdmmc_poll_delay_and_backoff(&delay_us);
    return delay_us;
}
