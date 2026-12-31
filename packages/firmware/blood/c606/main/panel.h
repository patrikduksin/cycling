#pragma once

#include <stddef.h>
#include <stdint.h>

// One task owns the panel for the boot. All calls return zero on success.
uint32_t panel_init(void);
uint32_t panel_brightness(uint32_t percent);

// Borrow count native RGB565 words for 1 to 16 full rows starting at y.
// The caller can reuse pixels on return, including after a transfer error.
uint32_t panel_write(uint32_t y, const uint16_t *pixels, size_t count);
