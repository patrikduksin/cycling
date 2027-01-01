#include "ble.h"
#include "phone.h"
#include "sensor.h"
#include <stdatomic.h>
#include <string.h>
#include "freertos/FreeRTOS.h"
#include "freertos/queue.h"
#include "freertos/semphr.h"
#include "host/ble_hs.h"
#include "nimble/nimble_port.h"
#include "nimble/nimble_port_freertos.h"

#if CONFIG_ESP_PHY_CALIBRATION_AND_DATA_STORAGE || CONFIG_BT_NIMBLE_NVS_PERSIST
#error "The BLE bench requires RAM-only PHY calibration and NimBLE storage"
#endif

enum { MAX_AD = 31, DEPTH = 16, EMPTY = -1, COMPLETE = -2, FAILED = -3 };
typedef struct {
    uint8_t length;
    uint8_t address[6];
    uint8_t data[MAX_AD];
} report_t;

static StaticQueue_t queue;
static uint8_t storage[DEPTH * sizeof(report_t)];
static QueueHandle_t reports;
static StaticSemaphore_t gate;
static SemaphoreHandle_t session;
static uintptr_t generation;
static atomic_int result;
static atomic_uint drops;
static atomic_bool synced;
static _Atomic(TaskHandle_t) host_task;

#if CONFIG_BT_NIMBLE_ROLE_CENTRAL
bool board_ble_sensors(void) { return true; }
int32_t board_phone_start(uint32_t revision, uint64_t pair_by, uint64_t close_at, uint8_t *peer, size_t n,
                          uint32_t mode, const uint8_t *bond, size_t length) { return -1; }
int32_t board_phone_bond(uint8_t *record, size_t length) { return -1; }
int32_t board_phone_passkey(void) { return -1; }
int32_t board_phone_confirm(uint32_t number) { return -1; }
bool board_phone_subscription(uint32_t *ack) { return false; }
int32_t board_phone_notify(void) { return -1; }
int32_t board_phone_next(uint8_t *out, size_t n, uint16_t *mtu, uint16_t *mps) { return -1; }
int32_t board_phone_send(const uint8_t *frame, size_t n) { return -1; }
void board_phone_stop(void) {}
#else
bool board_ble_sensors(void) { return false; }
int32_t board_sensor_request(uint32_t gen, uint32_t op, uint32_t a, uint32_t b, const uint8_t *addr, size_t n) { return -1; }
int32_t board_sensor_next(uint32_t *fields, size_t n, uint8_t *addr, size_t len, uint8_t *data, size_t cap) { return 0; }
#endif

static int gap(struct ble_gap_event *event, void *token)
{
    // NimBLE can have released its own lock before calling a cancelled callback.
    if (xSemaphoreTake(session, 0) != pdTRUE) return 0;
    if ((uintptr_t)token == generation) {
        if (event->type == BLE_GAP_EVENT_DISC_COMPLETE) {
            result = event->disc_complete.reason == 0 ? COMPLETE : FAILED;
        } else if (event->type == BLE_GAP_EVENT_DISC) {
            report_t report = {.length = event->disc.length_data};
            if (report.length > sizeof(report.data)) {
                drops++;
            } else {
                memcpy(report.address, event->disc.addr.val, sizeof(report.address));
                if (report.length) memcpy(report.data, event->disc.data, report.length);
                if (xQueueSend(reports, &report, 0) != pdTRUE) drops++;
            }
        }
    }
    xSemaphoreGive(session);
    return 0;
}

static void sync_host(void) { synced = true; }

static void reset_host(int reason)
{
    synced = false;
    result = FAILED;
#if CONFIG_BT_NIMBLE_ROLE_CENTRAL
    sensor_reset();
#else
    phone_reset();
#endif
}

static void host(void *arg)
{
    host_task = xTaskGetCurrentTaskHandle();
    nimble_port_run();
    host_task = NULL;
    nimble_port_freertos_deinit();
}

uint32_t board_phone_stack(void)
{
    TaskHandle_t task = host_task;
    return task ? uxTaskGetStackHighWaterMark(task) : 0;
}

int32_t ble_ready(void)
{
    static bool attempted, enabled;
    if (!attempted) {
        attempted = true;
        reports = xQueueCreateStatic(DEPTH, sizeof(report_t), storage, &queue);
        session = xSemaphoreCreateMutexStatic(&gate);
        if (!reports || !session || nimble_port_init() != ESP_OK) return -1;
        ble_hs_cfg.sync_cb = sync_host;
        ble_hs_cfg.reset_cb = reset_host;
#if CONFIG_BT_NIMBLE_ROLE_CENTRAL
        if (sensor_configure() != 0) return -1;
#else
        if (phone_configure() != 0) return -1;
#endif
        enabled = esp_nimble_enable(host) == ESP_OK;
    }
    if (!enabled) return -1;
    return synced ? 0 : 1;
}

int32_t board_ble_scan(uint32_t duration_ms)
{
    if (!duration_ms || duration_ms >= BLE_HS_FOREVER) return -1;
    int32_t status = ble_ready();
    if (status != 0) return status;
    if (ble_gap_disc_active()) return -1;
#if CONFIG_BT_NIMBLE_ROLE_CENTRAL
    if (sensor_active()) return -1;
#else
    if (phone_active()) return -1;
#endif

    if (xSemaphoreTake(session, pdMS_TO_TICKS(10)) != pdTRUE) return -1;
    generation++;
    xQueueReset(reports);
    result = EMPTY;
    drops = 0;
    xSemaphoreGive(session);

    const struct ble_gap_disc_params params = {.passive = 1};
    return ble_gap_disc(BLE_OWN_ADDR_PUBLIC, duration_ms, &params, gap, (void *)generation) == 0 ? 0 : -1;
}

int32_t board_ble_next(uint8_t *out, size_t capacity, uint8_t *address, size_t address_len)
{
    report_t report;
    if (!reports || capacity < MAX_AD || address_len != sizeof(report.address)) return FAILED;
    const int status_before_receive = atomic_load(&result);
    if (xQueueReceive(reports, &report, 0) != pdTRUE) return status_before_receive;
    memcpy(address, report.address, sizeof(report.address));
    memcpy(out, report.data, report.length);
    return report.length;
}

uint32_t board_ble_drops(void) { return drops; }

int32_t board_ble_cancel(void)
{
    if (!synced) return -1;
    int rc = ble_gap_disc_cancel();
    if (rc != 0 && rc != BLE_HS_EALREADY) return -1;
    if (xSemaphoreTake(session, pdMS_TO_TICKS(10)) != pdTRUE) return -1;
    generation++;
    xSemaphoreGive(session);
    return result == FAILED ? -1 : 0;
}
