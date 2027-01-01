#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

bool board_ble_sensors(void);
int32_t board_sensor_request(uint32_t generation, uint32_t op, uint32_t a, uint32_t b,
                             const uint8_t *peer, size_t length);
int32_t board_sensor_next(uint32_t *fields, size_t count, uint8_t *address, size_t address_len,
                          uint8_t *data, size_t capacity);
int sensor_configure(void);
void sensor_deconfigure(void);
int sensor_active(void);
void sensor_reset(void);
