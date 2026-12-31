#pragma once

#include <stddef.h>
#include <stdint.h>

// Read-only C606 eMMC block access. One task owns the card for the boot.
// Opens the eMMC user data volume in 4-bit SDR mode without mounting or writing.
// Returns the total 512-byte sector count, or 0 on failure.
uint32_t card_open(void);

// Read one 512-byte sector into out. count must be exactly 512.
// Returns 0 on success, or a non-zero error code; out is untouched on error.
uint32_t card_read(uint32_t sector, uint8_t *out, size_t count);
