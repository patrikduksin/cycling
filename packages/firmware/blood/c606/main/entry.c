#include "vana.h"
#include "board.h"
#include "manifest.h"
#include <stdlib.h>

void app_main(void)
{
    const uint8_t bytes[] = {0x1f, 0x00, 0x00, 0xf8};
    uint16_t pixels[2] = {0};
    uint64_t total = UINT64_C(0x100000000) + 606;
    if (vana_abi(-606, total, bytes, 4, pixels, 2) != total - 606 ||
        pixels[0] != 0x001f || pixels[1] != 0xf800 ||
        vana_abi(-606, total, bytes, 3, pixels, 2) != 0) {
        abort();
    }
    if (board_open() != 0 || vana_run(C606_BACK, C606_MOVE, C606_ACT) != 0) abort();
}
