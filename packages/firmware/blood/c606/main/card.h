#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// One task owns the C606 eMMC for the boot.
// Opens the eMMC user data volume in 4-bit SDR mode without mounting or writing.
// Returns the total 512-byte sector count, or 0 on failure.
uint32_t card_open(void);

// Read one 512-byte sector into out. count must be exactly 512.
// Returns 0 on success, or a non-zero error code; out is untouched on error.
uint32_t card_read(uint32_t sector, uint8_t *out, size_t count);

bool card_sector_mode(void);

// Single blocking commands return true when R1 is available.
// Blood checks each R1 and polls CMD13 after EXT_CSD and each write.
bool card_ext_csd(uint8_t *out, size_t count, uint32_t *r1);
bool card_write(uint32_t sector, const uint8_t *data, size_t count, uint32_t *r1);
bool card_replace_table(uint32_t copy, const uint8_t *data, size_t count, uint32_t *r1);
bool card_status(uint32_t *r1);

// Delay once and return the next period. Zero starts the SDK backoff.
uint32_t card_backoff(uint32_t delay_us);
