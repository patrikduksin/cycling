#include "board.h"
#include "manifest.h"
#include "panel.h"

#include <string.h>

#include "esp_heap_caps.h"

enum { FRAME = C606_WIDTH * C606_HEIGHT * 2, SLOT = 256, SLOTS = 2048 };
static uint8_t *snapshot;
static uint8_t *journal;
static bool capturing;

uint32_t board_memory(void)
{
    snapshot = heap_caps_malloc(FRAME, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    journal = heap_caps_malloc(SLOTS * SLOT, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    if (journal) memset(journal, 0xff, SLOTS * SLOT);
    return snapshot != NULL;
}

uint32_t board_capacity(void)
{
    return journal ? SLOTS : 0;
}

uint32_t board_load(uint32_t index, uint8_t *out, size_t count)
{
    if (index >= board_capacity() || count != SLOT) return 0;
    memcpy(out, journal + SLOT * index, SLOT);
    return 1;
}

uint32_t board_program(uint32_t index, uint32_t offset, const uint8_t *bytes, size_t count)
{
    if (index >= board_capacity() || offset >= SLOT || count > SLOT - offset) return 0;
    uint8_t *target = journal + SLOT * index + offset;
    for (size_t i = 0; i < count; ++i) {
        if ((target[i] & bytes[i]) != bytes[i]) return 0;
    }
    memcpy(target, bytes, count);
    return 1;
}

void board_capture(uint32_t enabled)
{
    capturing = snapshot && enabled;
}

uint32_t board_submit(uint32_t y, const uint16_t *pixels, size_t count)
{
    uint32_t result = panel_write(y, pixels, count);
    if (capturing && result == 0) {
        memcpy(snapshot + y * C606_WIDTH * 2, pixels, count * 2);
    }
    return result;
}

uint32_t board_frame(uint32_t offset, uint8_t *out, size_t count)
{
    if (capturing || !snapshot || offset >= FRAME || count > FRAME - offset) return 0;
    memcpy(out, snapshot + offset, count);
    return 1;
}
