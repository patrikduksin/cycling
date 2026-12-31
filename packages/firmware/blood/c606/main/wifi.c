#include "wifi.h"

#include <stdatomic.h>
#include <stdbool.h>
#include <string.h>

#include "esp_event.h"
#include "esp_timer.h"
#include "esp_wifi.h"
#include "freertos/FreeRTOS.h"
#include "freertos/queue.h"
#include "freertos/semphr.h"

#if CONFIG_ESP_PHY_CALIBRATION_AND_DATA_STORAGE
#error "The passive Wi-Fi bench requires RAM-only PHY calibration"
#endif

// Only 4-byte privacy-free radio telemetry crosses the callback boundary.
// Never copy SSIDs, BSSIDs, MAC addresses, country codes, or credentials.
enum {
    RECORD_LEN = 4,
    DEPTH = 32,
    MAX_DRAIN = 256,
    MAX_DWELL_MS = 1500,
    CANCEL_SETTLE_US = 500000,
    START_STARTED = 0,
    START_PENDING = 1,
    START_FAILED = -1,
    START_BUSY = -2,
    NEXT_PENDING = -1,
    NEXT_DRAINED = -2,
    NEXT_FAILED = -3,
};

enum {
    AUTH_OPEN = 0,
    AUTH_LEGACY = 1,
    AUTH_WPA2 = 2,
    AUTH_WPA3 = 3,
    AUTH_ENTERPRISE = 4,
    AUTH_UNKNOWN = 5,
};

enum {
    STAGE_NONE = 0,
    STAGE_SYNC,
    STAGE_LOOP,
    STAGE_HANDLER,
    STAGE_INITED,
    STAGE_STARTED,
};

typedef struct {
    uint8_t data[RECORD_LEN];
} report_t;

static StaticQueue_t queue;
static uint8_t storage[DEPTH * sizeof(report_t)];
static QueueHandle_t reports;
static StaticSemaphore_t gate;
static SemaphoreHandle_t session;
static esp_event_handler_instance_t handler;

static int stage = STAGE_NONE;
static uint32_t generation;
static bool active;
static bool inflight;
static int64_t cancel_us;

static atomic_int result = NEXT_FAILED;
static atomic_uint drops = 0;
static atomic_bool sta_ready = false;
static atomic_bool sta_stopped = false;

static uint8_t map_auth(wifi_auth_mode_t mode)
{
    switch (mode) {
    case WIFI_AUTH_OPEN:
        return AUTH_OPEN;
    case WIFI_AUTH_WEP:
    case WIFI_AUTH_WPA_PSK:
        return AUTH_LEGACY;
    case WIFI_AUTH_WPA2_PSK:
    case WIFI_AUTH_WPA_WPA2_PSK:
        return AUTH_WPA2;
    case WIFI_AUTH_WPA3_PSK:
    case WIFI_AUTH_WPA2_WPA3_PSK:
    case WIFI_AUTH_WPA3_EXT_PSK:
    case WIFI_AUTH_WPA3_EXT_PSK_MIXED_MODE:
    case WIFI_AUTH_OWE:
        return AUTH_WPA3;
    case WIFI_AUTH_ENTERPRISE:
    case WIFI_AUTH_WPA_ENTERPRISE:
    case WIFI_AUTH_WPA3_ENTERPRISE:
    case WIFI_AUTH_WPA2_WPA3_ENTERPRISE:
    case WIFI_AUTH_WPA3_ENT_192:
    case WIFI_AUTH_WAPI_PSK:
    case WIFI_AUTH_DPP:
        return AUTH_ENTERPRISE;
    default:
        return AUTH_UNKNOWN;
    }
}

static void on_wifi_event(void *arg, esp_event_base_t base, int32_t id, void *data)
{
    (void)arg;
    if (base != WIFI_EVENT) return;

    if (id == WIFI_EVENT_STA_START) {
        sta_stopped = false;
        sta_ready = true;
        return;
    }

    if (id == WIFI_EVENT_STA_STOP) {
        sta_ready = false;
        sta_stopped = true;
        if (session && xSemaphoreTake(session, portMAX_DELAY) == pdTRUE) {
            if (active) {
                active = false;
                result = NEXT_FAILED;
            }
            inflight = false;
            cancel_us = 0;
            xSemaphoreGive(session);
        }
        return;
    }

    if (id != WIFI_EVENT_SCAN_DONE) return;

    const wifi_event_sta_scan_done_t *done = (const wifi_event_sta_scan_done_t *)data;
    bool deliver = false;
    uint32_t gen = 0;

    if (session && xSemaphoreTake(session, portMAX_DELAY) == pdTRUE) {
        deliver = active;
        gen = generation;
        active = false;
        xSemaphoreGive(session);
    }

    if (!deliver || !done || done->status != 0) {
        (void)esp_wifi_clear_ap_list();
        if (session && xSemaphoreTake(session, portMAX_DELAY) == pdTRUE) {
            if (deliver && gen == generation) result = NEXT_FAILED;
            inflight = false;
            cancel_us = 0;
            xSemaphoreGive(session);
        }
        return;
    }

    // Drain one AP record at a time (zero bulk heap allocation) and discard
    // identifying fields immediately before enqueueing 4-byte radio telemetry.
    wifi_ap_record_t ap;
    for (uint32_t i = 0; i < MAX_DRAIN; i++) {
        if (esp_wifi_scan_get_ap_record(&ap) != ESP_OK) break;
        report_t report = {
            .data = {
                ap.primary,
                (uint8_t)ap.rssi,
                map_auth(ap.authmode),
                0,
            },
        };
        memset(&ap, 0, sizeof(ap));

        bool current = false;
        if (xSemaphoreTake(session, portMAX_DELAY) == pdTRUE) {
            current = (gen == generation);
            if (current && xQueueSend(reports, &report, 0) != pdTRUE) drops++;
            xSemaphoreGive(session);
        }
        if (!current) break;
    }

    // Free any remaining driver-allocated AP records on cap or mid-drain cancel.
    (void)esp_wifi_clear_ap_list();

    if (xSemaphoreTake(session, portMAX_DELAY) == pdTRUE) {
        // Completion must survive a full queue.
        if (gen == generation) result = NEXT_DRAINED;
        inflight = false;
        cancel_us = 0;
        xSemaphoreGive(session);
    }
}

static int ensure_started(void)
{
    if (stage == STAGE_STARTED && sta_stopped) {
        sta_stopped = false;
        stage = STAGE_INITED;
    }
    if (stage == STAGE_NONE) {
        reports = xQueueCreateStatic(DEPTH, sizeof(report_t), storage, &queue);
        session = xSemaphoreCreateMutexStatic(&gate);
        if (!reports || !session) return -1;
        stage = STAGE_SYNC;
    }
    if (stage == STAGE_SYNC) {
        esp_err_t err = esp_event_loop_create_default();
        if (err != ESP_OK && err != ESP_ERR_INVALID_STATE) return -1;
        stage = STAGE_LOOP;
    }
    if (stage == STAGE_LOOP) {
        if (esp_event_handler_instance_register(
                WIFI_EVENT, ESP_EVENT_ANY_ID, on_wifi_event, NULL, &handler) != ESP_OK) {
            return -1;
        }
        stage = STAGE_HANDLER;
    }
    if (stage == STAGE_HANDLER) {
        wifi_init_config_t cfg = WIFI_INIT_CONFIG_DEFAULT();
        cfg.nvs_enable = 0;
        if (esp_wifi_init(&cfg) != ESP_OK) return -1;
        if (esp_wifi_set_storage(WIFI_STORAGE_RAM) != ESP_OK ||
            esp_wifi_set_mode(WIFI_MODE_STA) != ESP_OK) {
            (void)esp_wifi_deinit();
            return -1;
        }
        stage = STAGE_INITED;
    }
    if (stage == STAGE_INITED) {
        sta_ready = false;
        sta_stopped = false;
        if (esp_wifi_start() != ESP_OK) return -1;
        stage = STAGE_STARTED;
    }
    return 0;
}

int32_t board_wifi_scan(uint32_t dwell_ms)
{
    if (dwell_ms == 0 || dwell_ms > MAX_DWELL_MS) return START_FAILED;
    if (ensure_started() != 0) return START_FAILED;
    if (!sta_ready) return START_PENDING;

    if (xSemaphoreTake(session, pdMS_TO_TICKS(10)) != pdTRUE) return START_BUSY;
    if (active) {
        xSemaphoreGive(session);
        return START_BUSY;
    }
    if (inflight) {
        bool stale_cancel = cancel_us != 0 &&
                            (esp_timer_get_time() - cancel_us) >= CANCEL_SETTLE_US;
        xSemaphoreGive(session);
        if (!stale_cancel) return START_PENDING;

        // Self-heal if a cancelled scan did not deliver WIFI_EVENT_SCAN_DONE.
        (void)esp_wifi_scan_stop();
        (void)esp_wifi_clear_ap_list();
        if (xSemaphoreTake(session, pdMS_TO_TICKS(10)) != pdTRUE) return START_BUSY;
        if (active) {
            xSemaphoreGive(session);
            return START_BUSY;
        }
        inflight = false;
        cancel_us = 0;
    }

    generation++;
    uint32_t gen = generation;
    xQueueReset(reports);
    result = NEXT_PENDING;
    drops = 0;
    active = true;
    inflight = true;
    cancel_us = 0;
    xSemaphoreGive(session);

    const wifi_scan_config_t cfg = {
        .ssid = NULL,
        .bssid = NULL,
        .channel = 0,
        .show_hidden = true,
        .scan_type = WIFI_SCAN_TYPE_PASSIVE,
        .scan_time.passive = dwell_ms,
    };
    esp_err_t err = esp_wifi_scan_start(&cfg, false);
    if (err == ESP_OK) return START_STARTED;

    if (xSemaphoreTake(session, portMAX_DELAY) == pdTRUE) {
        if (generation == gen) {
            active = false;
            inflight = false;
            result = NEXT_FAILED;
        }
        xSemaphoreGive(session);
    }
    return err == ESP_ERR_WIFI_STATE ? START_BUSY : START_FAILED;
}

int32_t board_wifi_next(uint8_t *out, size_t capacity)
{
    if (!reports || !out || capacity < RECORD_LEN) return NEXT_FAILED;
    // Snapshot first so a final report arriving before completion is never skipped.
    int status = result;
    report_t report;
    if (xQueueReceive(reports, &report, 0) != pdTRUE) return status;
    memcpy(out, report.data, RECORD_LEN);
    return RECORD_LEN;
}

uint32_t board_wifi_drops(void) { return drops; }

int32_t board_wifi_cancel(void)
{
    if (stage < STAGE_STARTED) {
        if (reports && session && xSemaphoreTake(session, pdMS_TO_TICKS(10)) == pdTRUE) {
            generation++;
            active = false;
            xQueueReset(reports);
            result = NEXT_FAILED;
            xSemaphoreGive(session);
        }
        return 0;
    }

    if (xSemaphoreTake(session, pdMS_TO_TICKS(10)) != pdTRUE) return -1;
    generation++;
    active = false;
    if (inflight && cancel_us == 0) cancel_us = esp_timer_get_time();
    xQueueReset(reports);
    result = NEXT_FAILED;
    xSemaphoreGive(session);

    esp_err_t err = esp_wifi_scan_stop();
    if (err == ESP_OK || err == ESP_ERR_WIFI_NOT_INIT || err == ESP_ERR_WIFI_NOT_STARTED) {
        bool still_inflight = true;
        if (xSemaphoreTake(session, pdMS_TO_TICKS(10)) == pdTRUE) {
            still_inflight = inflight;
            xSemaphoreGive(session);
        }
        if (!still_inflight) (void)esp_wifi_clear_ap_list();
        return 0;
    }
    return -1;
}
