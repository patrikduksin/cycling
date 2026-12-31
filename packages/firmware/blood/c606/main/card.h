#pragma once

#include <stddef.h>
#include <stdint.h>

// One task owns the C606 eMMC for the boot.
// Opens the eMMC user data volume in 4-bit SDR mode without mounting or writing.
// Returns the total 512-byte sector count, or 0 on failure.
uint32_t card_open(void);

// Read one 512-byte sector into out. count must be exactly 512.
// Returns 0 on success, or a non-zero error code; out is untouched on error.
uint32_t card_read(uint32_t sector, uint8_t *out, size_t count);

// Open and probe once without changing the cache setting. Returns 1 only
// for a ready card with verified capacity and disabled cache, otherwise 0.
uint32_t card_writable(void);

// Requires card_writable() == 1, sector >= 2 and exactly 512 bytes.
// Returns 0 after programming and CMD13 READY_FOR_DATA in TRAN. The caller
// must read back and compare the sector. A transfer error blocks further
// writes until reboot.
uint32_t card_write(uint32_t sector, const uint8_t *data, size_t count);
