#include "sensor_host.h"
#include "ble.h"
#include "sensor.h"
#include <stdatomic.h>
#include "host/ble_hs.h"
#include "nimble/nimble_port.h"

#if !VANA_SENSOR_HOST || !CONFIG_BT_NIMBLE_ROLE_CENTRAL || CONFIG_BT_NIMBLE_NVS_PERSIST || \
    !CONFIG_BT_NIMBLE_STATIC_TO_DYNAMIC
#error "Expected the isolated RAM-only central host"
#endif

enum { OFF, STARTING, SYNCED, STOPPING, HOST_FAILED };
static atomic_int state;

static void sync_host(void)
{
    int starting = STARTING;
    atomic_compare_exchange_strong(&state, &starting, SYNCED);
}

static void reset_host(int reason)
{
    state = HOST_FAILED;
    sensor_reset();
}

int vana_sensor_init(void)
{
    if (state != OFF || esp_nimble_init() != ESP_OK) return -1;
    ble_hs_cfg.sync_cb = sync_host;
    ble_hs_cfg.reset_cb = reset_host;
    if (sensor_configure()) return -1;
    state = STARTING;
    return 0;
}

void vana_sensor_run(void)
{
    nimble_port_run();
    if (state != STOPPING) state = HOST_FAILED;
}

int vana_sensor_ready(void)
{
    int s = state;
    return s == SYNCED ? 0 : s == STARTING ? 1 : -1;
}

int32_t ble_ready(void) { return vana_sensor_ready(); }

bool vana_sensor_busy(void)
{
    int s = state;
    if (s != SYNCED && s != STOPPING) return true;
    return sensor_active() || ble_gap_disc_active() || ble_gap_conn_active() ||
           ble_hs_atomic_first_conn_handle() != BLE_HS_CONN_HANDLE_NONE;
}

int vana_sensor_stop(void)
{
    int synced = SYNCED;
    if (!atomic_compare_exchange_strong(&state, &synced, STOPPING)) return -1;
    return nimble_port_stop();
}

int vana_sensor_deinit(void)
{
    if (state != STOPPING || ble_hs_is_enabled() || vana_sensor_busy() ||
        !ble_npl_eventq_is_empty(nimble_port_get_dflt_eventq())) return -1;
    sensor_deconfigure();
    if (esp_nimble_deinit() != ESP_OK) return -1;
    state = OFF;
    return 0;
}
