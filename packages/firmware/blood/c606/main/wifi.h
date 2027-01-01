#pragma once

#include <stddef.h>
#include <stdint.h>

int32_t board_wifi_loop(void);
int32_t board_wifi_listen(void);
int32_t board_wifi_init(void);
int32_t board_wifi_ram(void);
int32_t board_wifi_station(void);
int32_t board_wifi_interface(uint8_t ap);
int32_t board_wifi_install(const uint8_t *ssid, size_t n, const uint8_t *password, size_t p, uint8_t wpa3);
int32_t board_wifi_forget(uint8_t ap);
int32_t board_wifi_address(uint8_t ap, uint8_t *out, size_t capacity);
int32_t board_wifi_ap_mode(void);
int32_t board_wifi_configure_ap(const uint8_t *ssid, size_t n, const uint8_t *password, size_t p,
                                uint8_t channel, uint8_t clients);
int32_t board_wifi_rssi(int32_t *dbm);
uint32_t board_wifi_events(void);
int32_t board_wifi_scan(uint32_t dwell_ms);
int32_t board_wifi_read(uint8_t *channel, int32_t *rssi, uint32_t *auth, uint8_t *ssid, size_t capacity);
