#include <assert.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stddef.h>
#include "manifest.h"

typedef int esp_err_t;
enum {
    ESP_OK = 0, ESP_ERR_NOT_ALLOWED, ESP_ERR_NOT_SUPPORTED, ESP_IMAGE_VERIFY_SILENT,
    ESP_PARTITION_TYPE_APP = 0, ESP_PARTITION_SUBTYPE_APP_OTA_0 = 16, ESP_PARTITION_SUBTYPE_APP_OTA_1,
    ESP_PARTITION_TYPE_DATA = 1, ESP_PARTITION_SUBTYPE_DATA_COREDUMP = 3,
    ESP_PARTITION_TYPE_ANY = 255, ESP_PARTITION_SUBTYPE_ANY = 255,
    ESP_PARTITION_TABLE_OFFSET = 0x8000, ESP_PARTITION_TABLE_MAX_LEN = 0xc00,
};
typedef struct {
    void *flash_chip;
    uint32_t type, subtype, address, size, erase_size;
    bool encrypted, readonly;
} esp_partition_t;
typedef esp_partition_t *esp_partition_iterator_t;
typedef struct { uint32_t offset, size; } esp_partition_pos_t;
typedef struct {
    uint32_t start_addr, image_len;
    struct { uint8_t segment_count, hash_appended; } image;
} esp_image_metadata_t;

static int flash;
static void *const esp_flash_default_chip = &flash;
static esp_partition_t partitions[] = {
    {&flash, 0, 16, 0x20000, 0x73a000, 4096, false, false},
    {&flash, 0, 17, 0x760000, 0x73a000, 4096, false, false},
    {&flash, 1, 3, 0x10000, 0x10000, 4096, false, false},
};
static const esp_partition_t *app;
static const esp_partition_t *esp_ota_get_running_partition(void) { return app; }
static esp_partition_iterator_t esp_partition_find(int type, int subtype, const char *label)
{
    assert(type == 255 && subtype == 255 && !label);
    return partitions;
}
static esp_partition_iterator_t esp_partition_next(esp_partition_iterator_t it)
{
    return it == &partitions[2] ? NULL : it + 1;
}
static const esp_partition_t *esp_partition_get(esp_partition_iterator_t it) { return it; }
static void esp_partition_iterator_release(esp_partition_iterator_t it) { assert(it); }

typedef struct { char project_name[32]; } esp_app_desc_t;
static const esp_app_desc_t cycling = {"c606-firmware"};
static bool foreign;
static const esp_app_desc_t *esp_app_get_description(void) { return &cycling; }
static int esp_ota_get_partition_description(const esp_partition_t *slot, esp_app_desc_t *desc)
{
    *desc = foreign && slot == &partitions[1] ? (esp_app_desc_t){"other"} : cycling;
    return ESP_OK;
}

static uint32_t image_size = 0x636000;
static uint8_t segments = 5, hash = 1;
static bool corrupt, interrupt;
static bool xPortInIsrContext(void) { return interrupt; }
static int esp_image_verify(int mode, const esp_partition_pos_t *span, esp_image_metadata_t *image)
{
    assert(mode == ESP_IMAGE_VERIFY_SILENT && span->size == 0x636000);
    assert(span->offset == 0x760000 || span->offset == app->address);
    uint32_t length = span->offset == 0x760000 ? image_size : C606_IMAGE_LIMIT;
    *image = (esp_image_metadata_t){span->offset, length, {segments, hash}};
    return corrupt && span->offset == app->address ? -1 : ESP_OK;
}

bool __wrap_esp_partition_main_flash_region_safe(size_t, size_t);
typedef struct { bool no_protect; } app_func_arg_t;
static app_func_arg_t main_flash_arg;
#if __has_include("idf.h")
#include "idf.h"
#else
// The host-only shell has no ESP-IDF checkout.
bool __real_esp_partition_main_flash_region_safe(size_t address, size_t size)
{
    return address > 0x8c00 && (address >= app->address + app->size || address + size <= app->address);
}
static int main_flash_region_protected(void *arg, size_t address, size_t size)
{
    assert(arg == &main_flash_arg);
    if (partitions[1].readonly) return ESP_ERR_NOT_ALLOWED;
    return __wrap_esp_partition_main_flash_region_safe(address, size) ? ESP_OK : ESP_ERR_NOT_SUPPORTED;
}
#endif

static unsigned calls;
static uint32_t at;
static size_t length;
static int result;
static int protection(size_t address, size_t count)
{
    return main_flash_region_protected(&main_flash_arg, address, count);
}
static void *other_task(void *arg)
{
    assert(!arg && protection(at, length) == ESP_ERR_NOT_SUPPORTED);
    return NULL;
}
static int mutation(uint32_t address, size_t count)
{
    at = address;
    length = count;
    ++calls;
    if (partitions[1].readonly) return protection(at, length);
    assert(protection(0, 4096) == ESP_ERR_NOT_SUPPORTED);
    assert(protection(0x8000, 4096) == ESP_ERR_NOT_SUPPORTED);
    assert(protection(app->address, 4) == ESP_ERR_NOT_SUPPORTED);
    bool tail = app == &partitions[1] && at >= C606_DATA_OFFSET;
    if (tail) {
        assert(protection(0xd96000, 4096) == ESP_ERR_NOT_SUPPORTED);
        assert(protection(at - 1, length) == ESP_ERR_NOT_SUPPORTED);
        assert(protection(at, length + 1) == ESP_ERR_NOT_SUPPORTED);
        interrupt = true;
        assert(protection(at, length) == ESP_ERR_NOT_SUPPORTED);
        interrupt = false;
        pthread_t thread;
        assert(!pthread_create(&thread, NULL, other_task, NULL));
        assert(!pthread_join(thread, NULL));
    }
    assert(protection(at, length) == ESP_OK);
    if (tail) assert(protection(at, length) == ESP_ERR_NOT_SUPPORTED);
    return result;
}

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
    return mutation(address, count);
}

static int esp_flash_erase_region(void *chip, uint32_t address, size_t count)
{
    assert(!chip && count == 4096);
    return mutation(address, count);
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
    assert(!board_data_erase(0));
    assert(!board_intent_erase(0));
    assert(!board_intent_program(20, page, 4));
    assert(calls == before);
}

int main(int argc, char **argv)
{
    assert(argc == 2);
    const uint32_t last = board_data_slots() - 1;
    locked();
    esp_partition_t wrong = partitions[1];
    app = &wrong;
    locked();
    app = &partitions[argv[1][0] == 'B'];
    esp_partition_t *b = &partitions[1];
    const esp_partition_t valid = *b;
    partitions[2].readonly = true;
    locked();
    partitions[2].readonly = false;
    partitions[2].subtype = 2;
    locked();
    partitions[2].subtype = ESP_PARTITION_SUBTYPE_DATA_COREDUMP;
    b->subtype = 16;
    locked();
    *b = valid;
    b->address = UINT32_MAX;
    locked();
    *b = valid;
    b->size = C606_IMAGE_LIMIT;
    locked();
    b->size = UINT32_MAX;
    locked();
    *b = valid;
    b->type = 1;
    locked();
    *b = valid;
    b->readonly = true;
    locked();
    *b = valid;
    b->encrypted = true;
    locked();
    *b = valid;
    partitions[2].address = C606_CONFIG_OFFSET;
    locked();
    partitions[2].address = 0x10000;
    partitions[0].address = C606_OTA_1_OFFSET;
    locked();
    partitions[0].address = C606_OTA_0_OFFSET;
    foreign = true;
    locked();
    foreign = false;
    corrupt = true;
    locked();
    corrupt = false;
    segments = 0;
    locked();
    segments = 5;
    hash = 0;
    locked();
    hash = 1;
    image_size = 0;
    locked();
    image_size = C606_IMAGE_LIMIT + 1;
    locked();
    image_size = UINT32_MAX;
    locked();
    image_size = C606_IMAGE_LIMIT;
    assert(board_data_read(last, page, 256));
    assert(at == C606_DATA_OFFSET + C606_DATA_SIZE - 256);
    assert(board_intent(7680, page, 512));
    assert(at == C606_INTENT_OFFSET + 7680);
    assert(board_config(0, page, 512));
    assert(at == C606_CONFIG_OFFSET);

    assert(board_flash_writable());
    assert(protection(0x10000, 4096) == ESP_OK);
    if (app == b) assert(protection(C606_CONFIG_OFFSET, 4096) == ESP_ERR_NOT_SUPPORTED);
    assert(board_data_program(0, 0, page, 252) && at == C606_DATA_OFFSET && length == 252);
    assert(board_data_program(last, 252, page, 4));
    assert(at == C606_DATA_OFFSET + C606_DATA_SIZE - 4 && length == 4);
    assert(board_data_erase(last / 16) && at == C606_CONFIG_OFFSET - 4096);
    for (uint32_t sector = 0; sector < C606_INTENT_SIZE; sector += 4096) {
        assert(board_intent_erase(sector) && at == C606_INTENT_OFFSET + sector);
        assert(board_intent_program(sector, page, 28) && at == C606_INTENT_OFFSET + sector && length == 28);
        assert(board_intent_program(sector + 20, page, 4) && at == C606_INTENT_OFFSET + sector + 20 && length == 4);
    }
    for (uint32_t sector = 0; sector < C606_CONFIG_SIZE; sector += 4096) {
        assert(board_config_erase(sector) && at == C606_CONFIG_OFFSET + sector);
        assert(board_config_program(sector, page, 324) && at == C606_CONFIG_OFFSET + sector && length == 324);
        assert(board_config_program(sector + 20, page, 4) && at == C606_CONFIG_OFFSET + sector + 20 && length == 4);
    }
    b->readonly = true;
    assert(!board_config_erase(0));
    b->readonly = false;
    if (app == b) assert(protection(C606_CONFIG_OFFSET, 4096) == ESP_ERR_NOT_SUPPORTED);

    unsigned before = calls;
    assert(!board_data_program(0, 1, page, 252));
    assert(!board_data_program(0, 252, page, 5));
    assert(!board_data_program(last + 1, 0, page, 252));
    assert(!board_data_program(UINT32_MAX, 252, page, 4));
    assert(!board_data_program(0, UINT32_MAX, page, 4));
    assert(!board_data_program(0, 0, NULL, 252));
    assert(!board_data_read(last + 1, page, 256));
    assert(!board_data_read(last, page, 512));
    assert(!board_config_program(4095, page, 324));
    assert(!board_config_program(UINT32_MAX, page, 4));
    assert(!board_config_program(0, page, SIZE_MAX));
    assert(!board_config_program(20, NULL, 4));
    assert(!board_config_erase(8192));
    assert(!board_config_erase(UINT32_MAX));
    assert(!board_config(8192, page, 512));
    assert(!board_intent(1, page, 512));
    assert(!board_intent(8192, page, 512));
    assert(!board_intent_erase(8192));
    assert(!board_intent_program(8192, page, 28));
    assert(!board_intent_program(20, page, 28));
    assert(!board_intent_program(4096, page, 4));
    assert(!board_intent_program(0, NULL, 28));
    assert(!board_data_erase(last / 16 + 1));
    assert(!board_data_erase(UINT32_MAX));
    assert(calls == before);
    result = -1;
    assert(!board_data_program(last, 252, page, 4));
    assert(!board_data_read(0, page, 256));
    assert(!board_intent(0, page, 512));
    assert(!board_config_erase(0));
    assert(calls == before + 4);
    return 0;
}
