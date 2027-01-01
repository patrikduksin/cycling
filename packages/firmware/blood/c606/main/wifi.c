#include "wifi.h"

#include <stdatomic.h>
#include <string.h>

#include "esp_event.h"
#include "esp_netif.h"
#include "esp_wifi.h"
#include "esp_wifi_default.h"

#if CONFIG_ESP_PHY_CALIBRATION_AND_DATA_STORAGE || CONFIG_ESP_WIFI_NVS_ENABLED
#error "Wi-Fi configuration must stay in RAM"
#endif

_Static_assert(WIFI_AUTH_OPEN == 0 && WIFI_AUTH_WPA2_PSK == 3 && WIFI_AUTH_WPA_WPA2_PSK == 4 &&
               WIFI_AUTH_WPA3_PSK == 6 && WIFI_AUTH_WPA2_WPA3_PSK == 7 && WIFI_AUTH_OWE == 9 &&
               WIFI_AUTH_WPA3_EXT_PSK == 11 && WIFI_AUTH_WPA3_EXT_PSK_MIXED_MODE == 12,
               "wifi_auth_mode_t changed");

static atomic_uint events;
static esp_netif_t *station, *access_point;

static void on_wifi_event(void *arg, esp_event_base_t base, int32_t id, void *data)
{
    if (id == WIFI_EVENT_AP_START) atomic_fetch_or(&events, 64);
    if (id == WIFI_EVENT_AP_STOP) atomic_fetch_or(&events, 128);
    if (id == WIFI_EVENT_STA_START) atomic_fetch_or(&events, 1);
    if (id == WIFI_EVENT_STA_STOP) atomic_fetch_or(&events, 2);
    if (id == WIFI_EVENT_STA_CONNECTED) atomic_fetch_or(&events, 16);
    if (id == WIFI_EVENT_STA_DISCONNECTED) {
        const wifi_event_sta_disconnected_t *lost = data;
        const unsigned cause = 32u | ((unsigned)(lost ? lost->reason : 0) << 8);
        unsigned pending = atomic_load(&events);
        while (!atomic_compare_exchange_weak(&events, &pending, (pending & 0xffu) | cause)) {}
    }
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

int32_t board_wifi_interface(uint8_t ap)
{
    // Both interfaces share the default handlers. Attach the DHCP server
    // only when the rider first requests an access point.
    esp_netif_t **slot = ap ? &access_point : &station;
    if (*slot) return ESP_OK;
    const esp_netif_config_t sta_cfg = ESP_NETIF_DEFAULT_WIFI_STA();
    const esp_netif_config_t ap_cfg = ESP_NETIF_DEFAULT_WIFI_AP();
    esp_netif_t *netif = esp_netif_new(ap ? &ap_cfg : &sta_cfg);
    if (!netif) return ESP_ERR_NO_MEM;
    esp_err_t err = ap ? esp_netif_attach_wifi_ap(netif) : esp_netif_attach_wifi_station(netif);
    if (err == ESP_OK) *slot = netif;
    else esp_netif_destroy(netif);
    return err;
}

int32_t board_wifi_install(const uint8_t *ssid, size_t n, const uint8_t *password, size_t p, uint8_t wpa3)
{
    wifi_config_t cfg = {0};
    if (!n || n > sizeof(cfg.sta.ssid) || p < 8 || p >= sizeof(cfg.sta.password)) return ESP_ERR_INVALID_ARG;
    memcpy(cfg.sta.ssid, ssid, n);
    memcpy(cfg.sta.password, password, p);
    cfg.sta.threshold.authmode = wpa3 ? WIFI_AUTH_WPA3_PSK : WIFI_AUTH_WPA2_PSK;
    cfg.sta.pmf_cfg.required = wpa3 != 0;
    cfg.sta.sae_pwe_h2e = WPA3_SAE_PWE_BOTH;
    return esp_wifi_set_config(WIFI_IF_STA, &cfg);
}

int32_t board_wifi_forget(uint8_t ap)
{
    wifi_config_t cfg = {0};
    return esp_wifi_set_config(ap ? WIFI_IF_AP : WIFI_IF_STA, &cfg);
}

int32_t board_wifi_rssi(int32_t *dbm)
{
    int rssi;
    esp_err_t err = esp_wifi_sta_get_rssi(&rssi);
    if (err == ESP_OK) *dbm = rssi;
    return err;
}

int32_t board_wifi_address(uint8_t ap, uint8_t *out, size_t capacity)
{
    esp_netif_t *netif = ap ? access_point : station;
    esp_netif_ip_info_t info;
    if (!netif || capacity != sizeof(info.ip.addr) || !esp_netif_is_netif_up(netif) ||
        esp_netif_get_ip_info(netif, &info) != ESP_OK || info.ip.addr == 0) return 0;
    memcpy(out, &info.ip.addr, capacity);
    return 1;
}

int32_t board_wifi_ap_mode(void) { return esp_wifi_set_mode(WIFI_MODE_AP); }

int32_t board_wifi_configure_ap(const uint8_t *ssid, size_t n, const uint8_t *password, size_t p,
                                uint8_t channel, uint8_t clients)
{
    wifi_config_t cfg = {0};
    if (!n || n > sizeof(cfg.ap.ssid) || p < 8 || p >= sizeof(cfg.ap.password)) return ESP_ERR_INVALID_ARG;
    memcpy(cfg.ap.ssid, ssid, n);
    cfg.ap.ssid_len = n;
    memcpy(cfg.ap.password, password, p);
    cfg.ap.authmode = WIFI_AUTH_WPA2_PSK;
    cfg.ap.channel = channel;
    cfg.ap.max_connection = clients;
    return esp_wifi_set_config(WIFI_IF_AP, &cfg);
}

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

int32_t board_wifi_read(uint8_t *channel, int32_t *rssi, uint32_t *auth, uint8_t *ssid, size_t capacity)
{
    wifi_ap_record_t ap = {0};
    if (capacity != sizeof(ap.ssid) - 1) return ESP_ERR_INVALID_ARG;
    esp_err_t err = esp_wifi_scan_get_ap_record(&ap);
    if (err == ESP_OK) {
        *channel = ap.primary;
        *rssi = ap.rssi;
        *auth = ap.authmode;
        memcpy(ssid, ap.ssid, capacity);
    }
    return err;
}
