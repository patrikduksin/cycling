#include <assert.h>
#include <setjmp.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>
#include "ble.h"
#include "sensor_host.h"

#define VANA_DUAL_BLE 1
#define CONFIG_BT_NIMBLE_STATIC_TO_DYNAMIC 1
#define BT_CONTROLLER_INIT_CONFIG_DEFAULT() 0
#define pdMS_TO_TICKS(t) (t)
enum { ESP_OK = 0, ESP_BT_MODE_BLE, pdTRUE, portMAX_DELAY, BLE_GAP_EVENT_DISC,
       BLE_GAP_EVENT_DISC_COMPLETE, BLE_OWN_ADDR_PUBLIC, BLE_HS_EALREADY, BLE_HS_FOREVER = INT32_MAX };
typedef int esp_bt_controller_config_t, StaticQueue_t, StaticSemaphore_t;
typedef int *QueueHandle_t, *SemaphoreHandle_t, *TaskHandle_t;
static QueueHandle_t xQueueCreateStatic(int n, int size, void *data, StaticQueue_t *q) { return q; }
static void xQueueReset(QueueHandle_t q) {}
static int xQueueSend(QueueHandle_t q, void *item, int wait) { return pdTRUE; }
static int xQueueReceive(QueueHandle_t q, void *item, int wait) { return 0; }
static SemaphoreHandle_t xSemaphoreCreateMutexStatic(StaticSemaphore_t *s) { return s; }
static int xSemaphoreTake(SemaphoreHandle_t s, int wait) { return pdTRUE; }
static void xSemaphoreGive(SemaphoreHandle_t s) {}

static struct { void (*sync_cb)(void); void (*reset_cb)(int); } ble_hs_cfg;
struct ble_gap_event {
    int type;
    struct { int reason; } disc_complete;
    struct { uint8_t length_data, *data; struct { uint8_t val[6]; } addr; } disc;
};
struct ble_gap_disc_params { int passive; };
static int (*scan_cb)(struct ble_gap_event *, void *);
static void *token;
static bool initialized, controller, scanning, phone, sensor, stopped, queued, busy;
static int idle, stop_error, deinit_error, central_status, task;
static int ble_gap_disc_active(void) { assert(phone); return scanning; }
static int ble_gap_disc(int type, int ms, const struct ble_gap_disc_params *params,
                        int (*cb)(struct ble_gap_event *, void *), void *arg)
{
    assert(phone && !scanning && params->passive);
    scanning = true;
    scan_cb = cb;
    token = arg;
    return 0;
}
static int ble_gap_disc_cancel(void) { assert(phone && scanning); scanning = false; return 0; }
static int esp_bt_controller_init(esp_bt_controller_config_t *config)
{
    assert(!initialized);
    initialized = true;
    return ESP_OK;
}
static int esp_bt_controller_enable(int mode)
{
    assert(initialized && !controller && mode == ESP_BT_MODE_BLE);
    controller = true;
    return ESP_OK;
}
static int esp_bt_controller_disable(void)
{
    assert(controller && !phone && !sensor);
    controller = false;
    return ESP_OK;
}
static int esp_nimble_init(void)
{
    assert(controller && !phone && !sensor);
    phone = true;
    stopped = false;
    return ESP_OK;
}
int phone_configure(void) { assert(phone); return 0; }
int phone_idle_status(void) { assert(phone); return idle ? idle : scanning; }
void phone_reset(void) { assert(phone); }
void phone_deconfigure(void) { assert(phone && stopped && !queued); }
static bool ble_hs_is_enabled(void) { assert(phone); return !stopped; }
static void *nimble_port_get_dflt_eventq(void) { assert(phone); return NULL; }
static bool ble_npl_eventq_is_empty(void *q) { return !queued; }
static int nimble_port_stop(void)
{
    assert(phone && !scanning && !idle && !stopped);
    stopped = true;
    return stop_error;
}
static int esp_nimble_deinit(void)
{
    assert(phone && stopped);
    phone = false;
    return deinit_error;
}

int vana_sensor_init(void)
{
    assert(controller && !phone && !sensor);
    sensor = true;
    stopped = false;
    central_status = 1;
    return 0;
}
int vana_sensor_ready(void) { assert(sensor); return central_status; }
bool vana_sensor_busy(void) { assert(sensor); return busy; }
int vana_sensor_stop(void)
{
    assert(sensor && !busy && !stopped);
    stopped = true;
    return stop_error;
}
int vana_sensor_deinit(void)
{
    assert(sensor && stopped);
    sensor = false;
    return deinit_error;
}

// Yield to the test where the FreeRTOS task would wait for its next host.
static jmp_buf parked;
static void (*run)(void *);
static bool awake;
static TaskHandle_t xTaskGetCurrentTaskHandle(void) { return &task; }
static int uxTaskGetStackHighWaterMark(TaskHandle_t h) { return 42; }
static int esp_nimble_enable(void (*fn)(void *))
{
    assert(!run);
    run = fn;
    awake = true;
    return 0;
}
static void nimble_port_run(void) { assert(awake && phone && stopped); }
void vana_sensor_run(void) { assert(awake && sensor && stopped); }
static void ulTaskNotifyTake(int clear, int wait) { awake = false; longjmp(parked, 1); }
static void xTaskNotifyGive(TaskHandle_t h) { assert(h == &task && !awake); awake = true; }
static void finish_run(void) { if (!setjmp(parked)) run(NULL); }

#include "ble.c"

static void switch_roles(void)
{
    assert(board_ble_dual() && !board_ble_sensors());
    assert(board_ble_scan(50) == -1 && board_ble_cancel() == -1);
    assert(board_ble_acquire(false) == 1 && board_ble_acquire(true) == 1);
    ble_hs_cfg.sync_cb();
    assert(!board_ble_acquire(false) && !board_ble_scan(50));
    assert(board_ble_acquire(true) == 1 && !stopped);
    assert(!board_ble_cancel());
    idle = 1;
    assert(board_ble_acquire(true) == 1 && !stopped);
    idle = 0;
    for (int i = 0; i < 3; i++) {
        assert(board_ble_acquire(true) == 1 && stopped && phone);
        assert(board_ble_acquire(true) == 1 && !sensor);
        scan_cb(&(struct ble_gap_event){.type = BLE_GAP_EVENT_DISC_COMPLETE}, token);
        finish_run();
        assert(board_ble_acquire(true) == 1 && sensor && !phone);
        assert(board_ble_scan(50) == -1 && board_ble_cancel() == -1);
        assert(board_ble_acquire(true) == 1);
        central_status = 0;
        assert(!board_ble_acquire(true));
        busy = true;
        assert(board_ble_acquire(false) == 1 && !stopped);
        busy = false;
        assert(board_ble_acquire(false) == 1 && stopped && sensor);
        finish_run();
        assert(board_ble_acquire(false) == 1 && phone && !sensor);
        ble_hs_cfg.sync_cb();
        assert(!board_ble_acquire(false));
    }
}

enum failure { BLOCKED, RESET, STOP, QUEUED, DEINIT };
static void fail_closed(enum failure failure)
{
    assert(board_ble_acquire(false) == 1);
    ble_hs_cfg.sync_cb();
    if (failure == BLOCKED) idle = -1;
    if (failure == STOP) stop_error = -1;
    if (failure == RESET) ble_hs_cfg.reset_cb(1);
    if (failure == QUEUED || failure == DEINIT) {
        assert(board_ble_acquire(true) == 1);
        finish_run();
        queued = failure == QUEUED;
        deinit_error = failure == DEINIT;
    }
    assert(board_ble_acquire(true) == -1);
    assert(board_ble_acquire(false) == -1 && !sensor && board_ble_scan(50) == -1);
}

int main(void)
{
    for (int i = BLOCKED; i <= DEINIT; i++) {
        pid_t child = fork();
        assert(child >= 0);
        if (!child) { fail_closed(i); _exit(0); }
        int status;
        assert(waitpid(child, &status, 0) == child && status == 0);
    }
    switch_roles();
    puts("C606 dual BLE lifecycle passed");
}
