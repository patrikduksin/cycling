#pragma once

#include <stddef.h>
#include <stdint.h>

// app_main is the only caller. All pointers are borrowed for one call.
uint32_t board_open(void);
uint64_t board_micros(void);
void board_wait(uint32_t ms);
uint32_t board_slot(void);
uint32_t board_revision(uint8_t *out, size_t capacity);
uint32_t board_stack(void);
uint32_t board_heap(void);
uint32_t board_low_heap(void);
uint32_t board_psram(void);
uint32_t board_random(void);
int32_t board_read(uint8_t *out, size_t capacity);
int32_t board_send(const uint8_t *bytes, size_t count);
