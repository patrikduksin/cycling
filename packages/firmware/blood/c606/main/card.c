#include "card.h"

#include <stdbool.h>
#include <string.h>

#include "driver/sdmmc_host.h"
#include "esp_attr.h"
#include "esp_err.h"
#include "esp_private/sdmmc_common.h"
#include "esp_timer.h"
#include "sdmmc_cmd.h"
#include "soc/gpio_num.h"

enum { CARD_SECTOR_BYTES = 512, EXT_CSD_CACHE_CTRL = 33, BUSY_TIMEOUT_MS = 500 };

// Internal DMA-capable bounce buffer; caller buffers may be unaligned or in PSRAM.
static DMA_ATTR uint8_t sector_buf[CARD_SECTOR_BYTES];
// Keep the write source stable even if a failed transfer is followed by a read.
static DMA_ATTR uint8_t write_buf[CARD_SECTOR_BYTES];
static enum { WRITE_UNCHECKED, WRITE_READY, WRITE_FAILED } write_state;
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

// IDF's sdmmc_write_sectors hides the first CMD13 error and the R1 error bits.
static esp_err_t send_checked(sdmmc_command_t *cmd)
{
    esp_err_t err = sdmmc_send_cmd(&card, cmd);
    if (err != ESP_OK) return err;
    // Same R1 mask as the C606 Rust driver in sdmmc_probe.rs.
    if (MMC_R1(cmd->response) & 0xfdffe088u) return ESP_ERR_INVALID_RESPONSE;
    return ESP_OK;
}

static esp_err_t transfer_and_wait(uint32_t opcode, uint32_t arg)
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
        .timeout_ms = BUSY_TIMEOUT_MS,
    };
    esp_err_t err = send_checked(&cmd);
    if (err != ESP_OK) return err;

    int64_t deadline = esp_timer_get_time() + BUSY_TIMEOUT_MS * 1000;
    uint32_t delay = SDMMC_READY_POLL_PERIOD_START_US;
    do {
        sdmmc_command_t status = {
            .opcode = MMC_SEND_STATUS,
            .arg = MMC_ARG_RCA(card.rca),
            .flags = SCF_CMD_AC | SCF_RSP_R1,
            .timeout_ms = 150,
        };
        err = send_checked(&status);
        if (err != ESP_OK) return err;
        if (sdmmc_ready_for_data(MMC_R1(status.response))) return ESP_OK;
        sdmmc_poll_delay_and_backoff(&delay);
    } while (esp_timer_get_time() < deadline);
    return ESP_ERR_TIMEOUT;
}

uint32_t card_writable(void)
{
    if (write_state != WRITE_UNCHECKED) return write_state == WRITE_READY;
    write_state = WRITE_FAILED;
    if (!card_open()) return 0;
    if (!(card.ocr & MMC_OCR_SECTOR_MODE) && sectors - 1 > UINT32_MAX / CARD_SECTOR_BYTES) return 0;
    if (transfer_and_wait(MMC_SEND_EXT_CSD, 0) != ESP_OK) return 0;

    // EXT_CSD.SEC_COUNT and the ESP32-S3 are both little-endian.
    uint32_t capacity;
    memcpy(&capacity, &write_buf[EXT_CSD_SEC_COUNT], sizeof(capacity));
    if (capacity != sectors || write_buf[EXT_CSD_CACHE_CTRL] != 0) return 0;
    write_state = WRITE_READY;
    return 1;
}

uint32_t card_write(uint32_t sector, const uint8_t *data, size_t count)
{
    if (write_state != WRITE_READY) return (uint32_t)ESP_ERR_INVALID_STATE;
    if (!data || count != CARD_SECTOR_BYTES || sector < 2 || sector >= sectors) {
        return (uint32_t)ESP_ERR_INVALID_ARG;
    }

    memcpy(write_buf, data, CARD_SECTOR_BYTES);
    uint32_t arg = (card.ocr & MMC_OCR_SECTOR_MODE) ? sector : sector * CARD_SECTOR_BYTES;
    esp_err_t err = transfer_and_wait(MMC_WRITE_BLOCK_SINGLE, arg);
    if (err != ESP_OK) write_state = WRITE_FAILED;
    return (uint32_t)err;
}
