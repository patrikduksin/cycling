#include <assert.h>
#include <stdio.h>
#include "driver.h"

#define CONFIG_SPIRAM_ALLOW_NOINIT_SEG_EXTERNAL_MEMORY 1
#define EXT_RAM_NOINIT_ATTR
#define RTC_NOINIT_ATTR
#define ESP_CACHE_MSYNC_FLAG_DIR_C2M 4
#define ESP_CACHE_MSYNC_FLAG_UNALIGNED 2
#define ESP_OK 0

static enum {
    ESP_RST_SW, ESP_RST_PANIC, ESP_RST_INT_WDT, ESP_RST_TASK_WDT, ESP_RST_WDT,
    ESP_RST_POWERON, ESP_RST_BROWNOUT, ESP_RST_UNKNOWN
} reason;
static int esp_reset_reason(void) { return reason; }

static bool fail_sync;
static unsigned syncs;
static int esp_cache_msync(void *addr, size_t count, int flags)
{
    assert(addr && count && flags == (ESP_CACHE_MSYNC_FLAG_DIR_C2M | ESP_CACHE_MSYNC_FLAG_UNALIGNED));
    ++syncs;
    return fail_sync;
}

#include "retained.c"

static void rejected(void)
{
    assert(board_trace_restore(0, 0, 0, 0));
    reason = ESP_RST_SW;
    assert(board_trace_restore(0, 0, 0, 0));
}

int main(void)
{
    assert(board_trace_capacity() == 256 * 1024);
    rejected();
    const uint64_t end = board_trace_record(606, 5);
    assert(end > 35 && syncs == 3);
    for (int r = ESP_RST_SW; r <= ESP_RST_WDT; ++r) {
        reason = r;
        assert(board_trace_restore(606, 0, 0, end));
    }
    board_trace_discard();
    rejected();
    for (int r = ESP_RST_POWERON; r <= ESP_RST_UNKNOWN; ++r) {
        board_trace_record(606, 5);
        reason = r;
        rejected();
    }
    for (size_t i = 0; i < sizeof(kept); ++i) {
        board_trace_record(606, 5);
        ((uint8_t *)&kept)[i] ^= 1;
        rejected();
    }
    for (size_t i = 0; i < end; ++i) {
        board_trace_record(606, 5);
        ring[i] ^= 1;
        rejected();
    }
    board_trace_record(606, 5);
    kept.seal = 0;
    rejected();
    fail_sync = true;
    board_trace_record(606, 5);
    rejected();
    fail_sync = false;
    for (uint8_t fault = 0; fault <= 11; ++fault) {
        board_trace_invalid(fault);
        rejected();
    }
    // Swap in a different complete trace for the same boot, with valid frame CRCs.
    board_trace_record(606, 5);
    uint8_t saved[sizeof(kept)];
    memcpy(saved, &kept, sizeof(kept));
    assert(board_trace_record(606, 6) == end);
    memcpy(&kept, saved, sizeof(kept));
    rejected();
    const uint64_t wrapped = board_trace_wrap();
    assert(board_trace_restore(606, sizeof(ring) - 3, sizeof(ring) + 1, wrapped));
    ring[0] ^= 1;
    rejected();
    puts("retained cursor, cold and warm resets, corruption, writeback failure and wrap passed");
}
