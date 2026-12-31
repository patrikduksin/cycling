#include "wifi.h"

#include <stdatomic.h>

#include "esp_event.h"
#include "esp_wifi.h"

#if CONFIG_ESP_PHY_CALIBRATION_AND_DATA_STORAGE || CONFIG_ESP_WIFI_NVS_ENABLED
#error "The passive Wi-Fi bench requires RAM-only storage"
#endif

// Keep the raw modes consumed by c606/wifi.blood tied to the S3 SDK.
_Static_assert(WIFI_AUTH_OPEN == 0 && WIFI_AUTH_WPA2_PSK == 3 && WIFI_AUTH_WPA_WPA2_PSK == 4 &&
               WIFI_AUTH_WPA3_PSK == 6 && WIFI_AUTH_WPA2_WPA3_PSK == 7 && WIFI_AUTH_OWE == 9 &&
               WIFI_AUTH_WPA3_EXT_PSK == 11 && WIFI_AUTH_WPA3_EXT_PSK_MIXED_MODE == 12,
               "wifi_auth_mode_t changed");

static atomic_uint events;

static void on_wifi_event(void *arg, esp_event_base_t base, int32_t id, void *data)
{
    if (id == WIFI_EVENT_STA_START) atomic_fetch_or(&events, 1);
    if (id == WIFI_EVENT_STA_STOP) atomic_fetch_or(&events, 2);
    if (id == WIFI_EVENT_SCAN_DONE) {
        const wifi_event_sta_scan_done_t *done = data;
        atomic_fetch_or(&events, done && done->status == 0 ? 4 : 8);
    }
}

uint32_t board_wifi_events(void) { return atomic_exchange(&events, 0); }

int32_t board_wifi_loop(void)
{
    esp_err_t err = esp_event_loop_create_default();
    return err == ESP_ERR_INVALID_STATE ? ESP_OK : err;
}

int32_t board_wifi_listen(void)
{
    return esp_event_handler_instance_register(WIFI_EVENT, ESP_EVENT_ANY_ID, on_wifi_event, NULL, NULL);
}

int32_t board_wifi_init(void)
{
    wifi_init_config_t cfg = WIFI_INIT_CONFIG_DEFAULT();
    cfg.nvs_enable = 0;
    return esp_wifi_init(&cfg);
}

int32_t board_wifi_ram(void) { return esp_wifi_set_storage(WIFI_STORAGE_RAM); }
int32_t board_wifi_station(void) { return esp_wifi_set_mode(WIFI_MODE_STA); }
int32_t board_wifi_start(void) { return esp_wifi_start(); }
int32_t board_wifi_stop(void) { return esp_wifi_stop(); }
int32_t board_wifi_cancel(void) { return esp_wifi_scan_stop(); }
int32_t board_wifi_count(uint16_t *count) { return esp_wifi_scan_get_ap_num(count); }
int32_t board_wifi_clear(void) { return esp_wifi_clear_ap_list(); }

int32_t board_wifi_scan(uint32_t dwell_ms)
{
    const wifi_scan_config_t cfg = {
        .show_hidden = true,
        .scan_type = WIFI_SCAN_TYPE_PASSIVE,
        .scan_time.passive = dwell_ms,
    };
    esp_err_t err = esp_wifi_scan_start(&cfg, false);
    return err == ESP_ERR_WIFI_STATE ? -2 : err;
}

int32_t board_wifi_read(uint8_t *channel, int32_t *rssi, uint32_t *auth)
{
    wifi_ap_record_t ap;
    esp_err_t err = esp_wifi_scan_get_ap_record(&ap);
    if (err == ESP_OK) {
        *channel = ap.primary;
        *rssi = ap.rssi;
        *auth = ap.authmode;
    }
    return err;
}
