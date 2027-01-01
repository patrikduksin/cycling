#pragma once

#include <stddef.h>
#include <stdint.h>
#include <stdbool.h>

// app_main only. Poll until advertising (0, six address bytes MSB first),
// starting or draining the previous link (1), refused (-1), or blocked until reboot (-2).
// Stop on every exit. Only a new start can advertise again.
// Mode 0 is temporary, 1 enrolls and 2 reconnects. Only mode 2 takes a bond.
int32_t board_phone_start(uint32_t revision, uint64_t pair_by, uint64_t close_at, uint8_t *peer, size_t capacity,
                          uint32_t mode, const uint8_t *bond, size_t length);
// A 40-byte bond holds the address type and 6 bytes, IRK flag and 16 bytes, and the 16-byte LTK.
// Returns 1 on reconnect, 2 after writing a new bond, 0 while pending or temporary, -1 on failure.
int32_t board_phone_bond(uint8_t *record, size_t length);
int32_t board_phone_passkey(void); // -1 or a pending comparison (0..999999).
int32_t board_phone_confirm(uint32_t number); // 0 accepted, mismatch ends the link.
bool board_phone_subscription(uint32_t *acked);
int32_t board_phone_notify(void); // 0 sent, 1 subscription or link changed, -1 failed.
// Pump TX and take one RX piece (cap >= 256, or 0 to defer RX). 0 idle, -1 failed, -2 link lost,
// -3 authenticated channel opened, -4 channel closed.
int32_t board_phone_next(uint8_t *out, size_t cap, uint16_t *mtu, uint16_t *mps);
int32_t board_phone_send(const uint8_t *frame, size_t length); // 0 copied, 1 busy, -1 failed.
void board_phone_stop(void);
uint32_t board_phone_stack(void); // Minimum free host stack in bytes, or 0.
