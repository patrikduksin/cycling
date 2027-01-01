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
#if VANA_DUAL_BLE
#include "esp_bt.h"
#include "sensor_host.h"
#if !CONFIG_BT_NIMBLE_STATIC_TO_DYNAMIC
#error "Repeated host teardown requires IDF to release the CoC server and store"
#endif
#endif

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
static atomic_int result = EMPTY;
static atomic_uint drops;
static atomic_bool synced;
static _Atomic(TaskHandle_t) host_task;

#if VANA_DUAL_BLE
enum role { NONE, PHONE, SENSOR };
static _Atomic(enum role) role;
static atomic_bool returned, fault;
static bool stopping;
bool board_ble_dual(void) { return true; }
#else
bool board_ble_dual(void) { return false; }
#endif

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
#if !VANA_DUAL_BLE
int32_t board_sensor_request(uint32_t gen, uint32_t op, uint32_t a, uint32_t b, const uint8_t *addr, size_t n) { return -1; }
int32_t board_sensor_next(uint32_t *fields, size_t n, uint8_t *addr, size_t len, uint8_t *data, size_t cap) { return 0; }
#endif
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
#if VANA_DUAL_BLE
    fault = true;
#endif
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
#if VANA_DUAL_BLE
    for (;;) {
        if (role == SENSOR) vana_sensor_run();
        else nimble_port_run();
        returned = true;
        do {
            ulTaskNotifyTake(pdTRUE, portMAX_DELAY);
        } while (returned);
    }
#else
    nimble_port_run();
    host_task = NULL;
    nimble_port_freertos_deinit();
#endif
}

uint32_t board_phone_stack(void)
{
    TaskHandle_t task = host_task;
    return task ? uxTaskGetStackHighWaterMark(task) : 0;
}

static int configure(void)
{
    ble_hs_cfg.sync_cb = sync_host;
    ble_hs_cfg.reset_cb = reset_host;
#if CONFIG_BT_NIMBLE_ROLE_CENTRAL
    return sensor_configure();
#else
    return phone_configure();
#endif
}

#if VANA_DUAL_BLE
int32_t ble_ready(void)
{
    if (role != PHONE || stopping || returned || fault) return -1;
    return synced ? 0 : 1;
}

static int start(enum role next)
{
    if (role == NONE) {
        reports = xQueueCreateStatic(DEPTH, sizeof(report_t), storage, &queue);
        session = xSemaphoreCreateMutexStatic(&gate);
        esp_bt_controller_config_t config = BT_CONTROLLER_INIT_CONFIG_DEFAULT();
        if (!reports || !session || esp_bt_controller_init(&config) != ESP_OK) return -1;
    }
    if (esp_bt_controller_enable(ESP_BT_MODE_BLE) != ESP_OK) return -1;
    if (next == SENSOR) {
        if (vana_sensor_init()) return -1;
    } else {
        synced = false;
        if (esp_nimble_init() != ESP_OK || configure()) return -1;
    }
    role = next;
    returned = false;
    if (!host_task) {
        if (esp_nimble_enable(host) != ESP_OK) return -1;
    } else {
        xTaskNotifyGive(host_task);
    }
    return 1;
}

static int deinit_phone(void)
{
    if (fault || ble_hs_is_enabled() || phone_idle_status() ||
        !ble_npl_eventq_is_empty(nimble_port_get_dflt_eventq())) return -1;
    phone_deconfigure();
    xQueueReset(reports);
    result = EMPTY;
    drops = 0;
    return esp_nimble_deinit();
}

static int acquire(enum role next)
{
    if (role == NONE) return start(next);
    if (!stopping) {
        if (returned) return -1;
        int ready = role == SENSOR ? vana_sensor_ready() : ble_ready();
        if (ready || role == next) return ready;
        int busy = role == SENSOR ? vana_sensor_busy() : phone_idle_status();
        if (busy) return busy;
        stopping = true;
        if (role == SENSOR ? vana_sensor_stop() : nimble_port_stop()) return -1;
    }
    // The port signals stop before run returns on CPU1. Only then may we
    // release NPL events and the old transport. The next sync includes HCI Reset.
    if (!returned) return 1;
    if (role == SENSOR ? vana_sensor_deinit() : deinit_phone()) return -1;
    if (esp_bt_controller_disable() != ESP_OK) return -1;
    stopping = false;
    return start(next);
}

int32_t board_ble_acquire(bool sensor)
{
    if (fault) return -1;
    int status = acquire(sensor ? SENSOR : PHONE);
    if (status < 0) fault = true;
    return fault ? -1 : status;
}
#else
int32_t board_ble_acquire(bool sensor)
{
    if (sensor && !board_ble_sensors()) return -1;
    return ble_ready();
}

int32_t ble_ready(void)
{
    static bool attempted, enabled;
    if (!attempted) {
        attempted = true;
        reports = xQueueCreateStatic(DEPTH, sizeof(report_t), storage, &queue);
        session = xSemaphoreCreateMutexStatic(&gate);
        if (!reports || !session || nimble_port_init() != ESP_OK) return -1;
        if (configure() != 0) return -1;
        enabled = esp_nimble_enable(host) == ESP_OK;
    }
    if (!enabled) return -1;
    return synced ? 0 : 1;
}
#endif

int32_t board_ble_scan(uint32_t duration_ms)
{
    if (!duration_ms || duration_ms >= BLE_HS_FOREVER) return -1;
    int32_t status = ble_ready();
    if (status != 0) return status;
    if (ble_gap_disc_active()) return -1;
#if CONFIG_BT_NIMBLE_ROLE_CENTRAL
    if (sensor_active()) return -1;
#elif VANA_DUAL_BLE
    status = phone_idle_status();
    if (status) return status;
#else
    if (phone_active()) return 1;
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
    if (capacity < MAX_AD || address_len != sizeof(report.address)) return FAILED;
#if VANA_DUAL_BLE
    if (role != PHONE || stopping) return EMPTY;
#endif
    if (!reports) return FAILED;
    const int status_before_receive = atomic_load(&result);
    if (xQueueReceive(reports, &report, 0) != pdTRUE) return status_before_receive;
    memcpy(address, report.address, sizeof(report.address));
    memcpy(out, report.data, report.length);
    return report.length;
}

uint32_t board_ble_drops(void) { return drops; }

int32_t board_ble_cancel(void)
{
#if VANA_DUAL_BLE
    if (ble_ready() != 0) return -1;
#endif
    if (!synced) return -1;
    int rc = ble_gap_disc_cancel();
    if (rc != 0 && rc != BLE_HS_EALREADY) return -1;
    if (xSemaphoreTake(session, pdMS_TO_TICKS(10)) != pdTRUE) return -1;
    generation++;
    xSemaphoreGive(session);
    return result == FAILED ? -1 : 0;
}
