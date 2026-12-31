#pragma once

#include <stddef.h>
#include <stdint.h>

// app_main is the only caller. All pointers are borrowed for one call.
uint32_t board_open(void);
uint64_t board_micros(void);
void board_wait(uint32_t ms);
uint32_t board_slot(void);
uint32_t board_revision(uint8_t *out, size_t capacity);
uint32_t board_fitted(uint8_t *out, size_t capacity);
uint32_t board_product(uint8_t *out, size_t capacity, uint16_t *fit_id);
uint32_t board_stack(void);
uint32_t board_heap(void);
uint32_t board_low_heap(void);
uint32_t board_psram(void);
uint32_t board_largest(void);
uint32_t board_random(void);
int32_t board_read(uint8_t *out, size_t capacity);
int32_t board_send(const uint8_t *bytes, size_t count);
void board_restart(void);

uint32_t board_touch_open(void);
uint32_t board_config(uint32_t offset, uint8_t *out, size_t count);
uint32_t board_touch_read(const uint8_t *command, size_t len, uint8_t *out, size_t count, uint32_t ms);
uint32_t board_touch_write(const uint8_t *command, size_t len, uint32_t ms);
uint32_t board_serial_open(void);
int32_t board_gps(uint8_t *out, size_t capacity);
int32_t board_companion(uint8_t *out, size_t capacity);
uint32_t board_command(const uint8_t *bytes, size_t count);
