#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

uint32_t board_trace_capacity(void);
void board_trace_read(uint32_t at, uint8_t *out, size_t count);
bool board_trace_write(uint32_t at, const uint8_t *data, size_t count);
uint32_t board_trace_load(uint8_t *out, size_t count);
void board_trace_publish(const uint8_t *data, size_t count, uint32_t seal);
