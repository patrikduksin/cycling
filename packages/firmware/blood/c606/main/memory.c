#include "board.h"
#include "manifest.h"
#include "panel.h"

#include <string.h>

#include "esp_heap_caps.h"

enum { FRAME = C606_WIDTH * C606_HEIGHT * 2 };
static uint8_t *snapshot;
static bool capturing;

uint32_t board_memory(void)
{
    snapshot = heap_caps_malloc(FRAME, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    return snapshot != NULL;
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
