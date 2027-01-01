#include "board.h"
#include "manifest.h"

#include <stdbool.h>
#include <string.h>
#include "esp_flash.h"
#include "esp_image_format.h"
#include "esp_ota_ops.h"
#include "freertos/FreeRTOS.h"

#ifdef CONFIG_SPI_FLASH_DANGEROUS_WRITE_ALLOWED
#error "C606 needs IDF flash protection"
#endif

_Static_assert(C606_CONFIG_SIZE == 8192, "settings layout");
_Static_assert(C606_CONFIG_OFFSET % 4096 == 0, "settings alignment");
_Static_assert(C606_INTENT_SIZE == 8192 && C606_INTENT_OFFSET % 4096 == 0, "intent layout");

_Static_assert(C606_DATA_SIZE % 4096 == 0 && C606_DATA_OFFSET % 4096 == 0, "data layout");
_Static_assert(C606_OTA_1_OFFSET + C606_IMAGE_LIMIT <= C606_DATA_OFFSET, "image extent");
_Static_assert(C606_DATA_SIZE > 0 && C606_DATA_OFFSET + C606_DATA_SIZE == C606_CONFIG_OFFSET, "data extent");
_Static_assert(C606_CONFIG_OFFSET + C606_CONFIG_SIZE <= C606_OTA_1_OFFSET + C606_OTA_SIZE, "settings extent");

static bool image_fits(const esp_partition_t *slot)
{
    const esp_partition_pos_t span = {.offset = slot->address, .size = C606_IMAGE_LIMIT};
    esp_app_desc_t desc;
    esp_image_metadata_t image;
    return esp_ota_get_partition_description(slot, &desc) == ESP_OK &&
           !memcmp(desc.project_name, esp_app_get_description()->project_name, sizeof(desc.project_name)) &&
           esp_image_verify(ESP_IMAGE_VERIFY_SILENT, &span, &image) == ESP_OK &&
           image.start_addr == slot->address && image.image.segment_count && image.image.hash_appended == 1 &&
           image.image_len > 0 && image.image_len <= span.size;
}

static bool journals_owned(const esp_partition_t *app)
{
    const esp_partition_t *a = NULL, *b = NULL;
    bool intent = false;
    esp_partition_iterator_t it = esp_partition_find(ESP_PARTITION_TYPE_ANY, ESP_PARTITION_SUBTYPE_ANY, NULL);
    for (; it; it = esp_partition_next(it)) {
        const esp_partition_t *p = esp_partition_get(it);
        if (p->flash_chip != esp_flash_default_chip) continue;
        if (p->address < C606_INTENT_OFFSET + C606_INTENT_SIZE &&
            (uint64_t)p->address + p->size > C606_INTENT_OFFSET) {
            if (intent || p->type != ESP_PARTITION_TYPE_DATA || p->subtype != ESP_PARTITION_SUBTYPE_DATA_COREDUMP ||
                p->encrypted || p->readonly || p->erase_size != 4096 || p->address > C606_INTENT_OFFSET ||
                (uint64_t)p->address + p->size != C606_INTENT_OFFSET + C606_INTENT_SIZE + 8192) {
                esp_partition_iterator_release(it);
                return false;
            }
            intent = true;
            continue;
        }
        if (p->type == ESP_PARTITION_TYPE_APP && !p->encrypted && !p->readonly &&
            p->size == C606_OTA_SIZE && p->erase_size == 4096) {
            if (!a && p->subtype == ESP_PARTITION_SUBTYPE_APP_OTA_0 && p->address == C606_OTA_0_OFFSET) {
                a = p;
                continue;
            }
            if (!b && p->subtype == ESP_PARTITION_SUBTYPE_APP_OTA_1 && p->address == C606_OTA_1_OFFSET) {
                b = p;
                continue;
            }
        }
        if (p->type == ESP_PARTITION_TYPE_APP ||
            (p->address < C606_OTA_1_OFFSET + C606_OTA_SIZE && (uint64_t)p->address + p->size > C606_OTA_0_OFFSET)) {
            esp_partition_iterator_release(it);
            return false;
        }
    }
    // The journals are in B even when A is running.
    return intent && a && b && (app == a || app == b) && image_fits(b) && (app == b || image_fits(a));
}

uint32_t board_flash_writable(void)
{
    // Only app_main calls this adapter. Images and partitions cannot change before reset.
    static const esp_partition_t *verified;
    const esp_partition_t *app = esp_ota_get_running_partition();
    if (!verified && app && journals_owned(app)) verified = app;
    return app && app == verified;
}

// IDF checks read-only flags before this predicate. Only the synchronous
// callback for this task's exact journal operation may use the tail of B.
static _Thread_local struct { size_t address, size; } pending;

bool __real_esp_partition_main_flash_region_safe(size_t address, size_t size);
bool __wrap_esp_partition_main_flash_region_safe(size_t address, size_t size)
{
    if (__real_esp_partition_main_flash_region_safe(address, size)) return true;
    const size_t end = C606_CONFIG_OFFSET + C606_CONFIG_SIZE;
    if (address < C606_DATA_OFFSET || address >= end || !size || size > end - address) return false;
    if (xPortInIsrContext() || size != pending.size || address != pending.address) return false;
    pending.size = 0;
    return true;
}

static uint32_t journal_write(uint32_t address, const uint8_t *bytes, size_t count)
{
    if (!board_flash_writable()) return 0;
    if (esp_ota_get_running_partition()->subtype == ESP_PARTITION_SUBTYPE_APP_OTA_1) {
        pending.address = address;
        pending.size = count;
    }
    esp_err_t result = bytes ? esp_flash_write(NULL, bytes, address, count)
                             : esp_flash_erase_region(NULL, address, count);
    pending.size = 0;
    return result == ESP_OK;
}

uint32_t board_config_erase(uint32_t offset)
{
    if (offset != 0 && offset != 4096) return 0;
    return journal_write(C606_CONFIG_OFFSET + offset, NULL, 4096);
}

uint32_t board_config_program(uint32_t offset, const uint8_t *bytes, size_t count)
{
    bool body = (offset == 0 || offset == 4096) && count == 324;
    bool commit = (offset == 20 || offset == 4116) && count == 4;
    if (!bytes || !(body || commit)) return 0;
    return journal_write(C606_CONFIG_OFFSET + offset, bytes, count);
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

uint32_t board_intent_erase(uint32_t offset)
{
    if ((offset != 0 && offset != 4096) || !board_flash_writable()) return 0;
    return esp_flash_erase_region(NULL, C606_INTENT_OFFSET + offset, 4096) == ESP_OK;
}

uint32_t board_intent_program(uint32_t offset, const uint8_t *bytes, size_t count)
{
    bool body = (offset == 0 || offset == 4096) && count == 28;
    bool commit = (offset == 20 || offset == 4116) && count == 4;
    if (!bytes || !(body || commit) || !board_flash_writable()) return 0;
    return esp_flash_write(NULL, bytes, C606_INTENT_OFFSET + offset, count) == ESP_OK;
}

uint32_t board_data_erase(uint32_t sector)
{
    if (sector >= C606_DATA_SIZE / 4096) return 0;
    return journal_write(C606_DATA_OFFSET + sector * 4096, NULL, 4096);
}

uint32_t board_data_read(uint32_t index, uint8_t *out, size_t count)
{
    if (!out || count != 256 || index >= board_data_slots()) return 0;
    return esp_flash_read(NULL, out, C606_DATA_OFFSET + index * 256, count) == ESP_OK;
}

uint32_t board_data_program(uint32_t index, uint32_t offset, const uint8_t *bytes, size_t count)
{
    if (!bytes || index >= board_data_slots()) return 0;
    if (!((offset == 0 && count == 252) || (offset == 252 && count == 4))) return 0;
    return journal_write(C606_DATA_OFFSET + index * 256 + offset, bytes, count);
}
