#include <assert.h>
#include <stdint.h>
#include <stddef.h>

enum { ESP_OK = 0, ESP_PARTITION_SUBTYPE_APP_OTA_0 = 16 };
typedef struct { uint32_t subtype, address, size; } esp_partition_t;

static esp_partition_t running;
static const esp_partition_t *app;
static const esp_partition_t *esp_ota_get_running_partition(void) { return app; }

static unsigned calls;
static uint32_t at;
static size_t length;
static int result;

static int esp_flash_read(void *chip, void *out, uint32_t address, size_t count)
{
    assert(!chip && out);
    at = address;
    length = count;
    ++calls;
    return result;
}

static int esp_flash_write(void *chip, const void *bytes, uint32_t address, size_t count)
{
    assert(!chip && bytes);
    at = address;
    length = count;
    ++calls;
    return result;
}

static int esp_flash_erase_region(void *chip, uint32_t address, size_t count)
{
    assert(!chip && count == 4096);
    at = address;
    ++calls;
    return result;
}

#include "flash.c"

static uint8_t page[512];

static void locked(void)
{
    unsigned before = calls;
    assert(!board_flash_writable());
    assert(!board_config_program(20, page, 4));
    assert(!board_config_erase(0));
    assert(!board_data_program(0, 0, page, 252));
    assert(calls == before);
}

int main(void)
{
    const uint32_t last = board_data_slots() - 1;
    locked();
    app = &running;
    running = (esp_partition_t){17, C606_DATA_OFFSET - 1, 1};
    locked();
    running = (esp_partition_t){16, C606_DATA_OFFSET, 1};
    locked();
    running = (esp_partition_t){16, UINT32_MAX, 2};
    locked();
    assert(board_data_read(last, page, 256));
    assert(at == C606_DATA_OFFSET + C606_DATA_SIZE - 256);
    assert(board_intent(7680, page, 512));
    assert(at == C606_INTENT_OFFSET + 7680);
    assert(board_config(0, page, 512));
    assert(at == C606_CONFIG_OFFSET);

    running = (esp_partition_t){16, 0, C606_DATA_OFFSET};
    assert(board_flash_writable());
    assert(board_data_program(0, 0, page, 252) && at == C606_DATA_OFFSET && length == 252);
    assert(board_data_program(last, 252, page, 4));
    assert(at == C606_DATA_OFFSET + C606_DATA_SIZE - 4 && length == 4);
    assert(board_config_program(4096, page, 324) && at == C606_CONFIG_OFFSET + 4096);
    assert(board_config_program(4116, page, 4) && at == C606_CONFIG_OFFSET + 4116);
    assert(board_config_erase(4096) && at == C606_CONFIG_OFFSET + 4096);

    unsigned before = calls;
    assert(!board_data_program(0, 1, page, 252));
    assert(!board_data_program(0, 252, page, 5));
    assert(!board_data_program(last + 1, 0, page, 252));
    assert(!board_data_program(UINT32_MAX, 252, page, 4));
    assert(!board_data_read(last + 1, page, 256));
    assert(!board_data_read(last, page, 512));
    assert(!board_config_program(4095, page, 324));
    assert(!board_config_erase(8192));
    assert(!board_config(8192, page, 512));
    assert(!board_intent(1, page, 512));
    assert(!board_intent(8192, page, 512));
    assert(calls == before);
    result = -1;
    assert(!board_data_program(last, 252, page, 4));
    assert(!board_data_read(0, page, 256));
    assert(!board_intent(0, page, 512));
    assert(!board_config_erase(0));
    assert(calls == before + 4);
    return 0;
}
