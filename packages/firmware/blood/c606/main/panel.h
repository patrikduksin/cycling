#pragma once

#include <stddef.h>
#include <stdint.h>

// One task owns the bus. Close only during startup, before any DMA.
uint32_t panel_init(uint32_t clock_hz);
void board_panel_close(void);
void board_panel_wait(uint32_t ms);
void board_delay_us(uint32_t us);
uint32_t board_panel_command(uint32_t op, const uint8_t *data, size_t count);
uint32_t panel_brightness(uint32_t duty);

// Pixels are borrowed only until return, even on timeout.
uint32_t panel_write(uint32_t op, uint32_t timeout_ms, const uint16_t *pixels, size_t count);
