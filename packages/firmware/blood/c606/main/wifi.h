#pragma once

#include <stdint.h>

int32_t board_wifi_loop(void);
int32_t board_wifi_listen(void);
int32_t board_wifi_init(void);
int32_t board_wifi_ram(void);
int32_t board_wifi_station(void);
uint32_t board_wifi_events(void);
int32_t board_wifi_scan(uint32_t dwell_ms);
int32_t board_wifi_read(uint8_t *channel, int32_t *rssi, uint32_t *auth);
