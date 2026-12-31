#pragma once

#include <stddef.h>
#include <stdint.h>

// app_main only. Passive-only 2.4 GHz scan (no probe TX, no association, RAM-only).
// Stays idle until the first call.
// Returns: 0 started, 1 pending (radio starting or prior cancel settling), -2 busy, -1 failed.
int32_t board_wifi_scan(uint32_t dwell_ms);

// Drain one 4-byte privacy-free observation [channel, rssi_i8, auth_class, flags].
// Never exposes SSIDs, BSSIDs, MACs, or credentials.
// Returns: 4 (byte length), -1 pending, -2 drained, -3 failed.
int32_t board_wifi_next(uint8_t *out, size_t capacity);

// Observations lost to bounded queue backpressure during the current scan.
uint32_t board_wifi_drops(void);

// Idempotent stop. Returns 0 if stopped or already idle, -1 if stop failed.
// Cancelling discards any undrained tail and frees driver scan memory.
int32_t board_wifi_cancel(void);
