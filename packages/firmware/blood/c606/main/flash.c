#include "board.h"
#include "manifest.h"

#include <stdbool.h>
#include "esp_flash.h"
#include "esp_ota_ops.h"

_Static_assert(C606_CONFIG_SIZE == 8192, "settings layout");
_Static_assert(C606_CONFIG_OFFSET % 4096 == 0, "settings alignment");
_Static_assert(C606_INTENT_SIZE == 8192 && C606_INTENT_OFFSET % 4096 == 0, "intent layout");

_Static_assert(C606_DATA_SIZE % 4096 == 0 && C606_DATA_OFFSET % 4096 == 0, "data layout");
_Static_assert(C606_DATA_SIZE > 0 && C606_DATA_OFFSET + C606_DATA_SIZE <= C606_CONFIG_OFFSET, "data extent");

// IDF protects the whole running partition, including the reserved tail of ota_1.
uint32_t board_flash_writable(void)
{
    const esp_partition_t *app = esp_ota_get_running_partition();
    return app && app->subtype == ESP_PARTITION_SUBTYPE_APP_OTA_0 &&
           (uint64_t)app->address + app->size <= C606_DATA_OFFSET;
}

uint32_t board_config_erase(uint32_t offset)
{
    if ((offset != 0 && offset != 4096) || !board_flash_writable()) return 0;
    return esp_flash_erase_region(NULL, C606_CONFIG_OFFSET + offset, 4096) == ESP_OK;
}

uint32_t board_config_program(uint32_t offset, const uint8_t *bytes, size_t count)
{
    bool body = (offset == 0 || offset == 4096) && count == 324;
    bool commit = (offset == 20 || offset == 4116) && count == 4;
    if (!bytes || !(body || commit) || !board_flash_writable()) return 0;
    return esp_flash_write(NULL, bytes, C606_CONFIG_OFFSET + offset, count) == ESP_OK;
}

uint32_t board_config(uint32_t offset, uint8_t *out, size_t count)
{
    if (!out || count != 512 || offset % 512 || offset > C606_CONFIG_SIZE - count) return 0;
    return esp_flash_read(NULL, out, C606_CONFIG_OFFSET + offset, count) == ESP_OK;
}

uint32_t board_intent(uint32_t offset, uint8_t *out, size_t count)
{
    if (!out || count != 512 || offset % 512 || offset > C606_INTENT_SIZE - count) return 0;
    return esp_flash_read(NULL, out, C606_INTENT_OFFSET + offset, count) == ESP_OK;
}

uint32_t board_data_slots(void) { return C606_DATA_SIZE / 256; }

uint32_t board_data_read(uint32_t index, uint8_t *out, size_t count)
{
    if (!out || count != 256 || index >= board_data_slots()) return 0;
    return esp_flash_read(NULL, out, C606_DATA_OFFSET + index * 256, count) == ESP_OK;
}

uint32_t board_data_program(uint32_t index, uint32_t offset, const uint8_t *bytes, size_t count)
{
    if (!bytes || index >= board_data_slots() || !board_flash_writable()) return 0;
    if (!((offset == 0 && count == 252) || (offset == 252 && count == 4))) return 0;
    return esp_flash_write(NULL, bytes, C606_DATA_OFFSET + index * 256 + offset, count) == ESP_OK;
}
