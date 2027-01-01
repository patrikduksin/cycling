#include "retained.h"

#include <stdatomic.h>
#include <string.h>

#include "esp_attr.h"
#include "esp_cache.h"
#include "esp_system.h"

#if CONFIG_SPIRAM_ALLOW_NOINIT_SEG_EXTERNAL_MEMORY
static EXT_RAM_NOINIT_ATTR uint8_t ring[256 * 1024] __attribute__((aligned(64)));
static RTC_NOINIT_ATTR struct {
    uint8_t cursor[36];
    volatile uint32_t seal;
} kept;

uint32_t board_trace_capacity(void) { return sizeof(ring); }

void board_trace_read(uint32_t at, uint8_t *out, size_t count)
{
    if (at <= sizeof(ring) && count <= sizeof(ring) - at) memcpy(out, ring + at, count);
}

bool board_trace_write(uint32_t at, const uint8_t *data, size_t count)
{
    if (at > sizeof(ring) || count > sizeof(ring) - at) return false;
    memcpy(ring + at, data, count);
    return esp_cache_msync(ring + at, count,
                          ESP_CACHE_MSYNC_FLAG_DIR_C2M | ESP_CACHE_MSYNC_FLAG_UNALIGNED) == ESP_OK;
}

uint32_t board_trace_load(uint8_t *out, size_t count)
{
    switch (esp_reset_reason()) {
    case ESP_RST_SW:
    case ESP_RST_PANIC:
    case ESP_RST_INT_WDT:
    case ESP_RST_TASK_WDT:
    case ESP_RST_WDT:
        if (count != sizeof(kept.cursor)) return 0;
        memcpy(out, kept.cursor, count);
        return kept.seal;
    default:
        return 0;
    }
}

void board_trace_publish(const uint8_t *data, size_t count, uint32_t seal)
{
    // One writer. A reset during replacement must leave the cursor revoked.
    kept.seal = 0;
    atomic_thread_fence(memory_order_seq_cst);
    if (!seal || count != sizeof(kept.cursor)) return;
    memcpy(kept.cursor, data, count);
    atomic_thread_fence(memory_order_seq_cst);
    kept.seal = seal;
}
#else
// The bench image can boot without PSRAM.
uint32_t board_trace_capacity(void) { return 0; }
void board_trace_read(uint32_t at, uint8_t *out, size_t count) {}
bool board_trace_write(uint32_t at, const uint8_t *data, size_t count) { return false; }
uint32_t board_trace_load(uint8_t *out, size_t count) { return 0; }
void board_trace_publish(const uint8_t *data, size_t count, uint32_t seal) {}
#endif
