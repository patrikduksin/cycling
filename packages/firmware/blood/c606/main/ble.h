#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// app_main only. Acquire before starting a phone/scan (false) or sensor (true).
// Returns 0 when synchronized, 1 while starting or busy, -1 on failure.
bool board_ble_dual(void);
int32_t board_ble_acquire(bool sensor);

// Pump scan until synced (1 pending, 0 started, -1 failed).
int32_t board_ble_scan(uint32_t duration_ms);
// Legacy AD payload (0..31 bytes) and six address bytes in NimBLE order.
// Returns the payload length, -1 empty, -2 complete, -3 failed.
int32_t board_ble_next(uint8_t *out, size_t capacity, uint8_t *address, size_t address_len);
uint32_t board_ble_drops(void);
// Zero if stopped. Queued reports remain readable until the next scan.
int32_t board_ble_cancel(void);

int32_t ble_ready(void);
// Private IDF API. An ACL can exist before the host delivers CONNECT.
uint16_t ble_hs_atomic_first_conn_handle(void);
int phone_configure(void);
int phone_idle_status(void);
void phone_deconfigure(void);
int phone_active(void);
void phone_reset(void);
