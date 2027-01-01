#include <assert.h>
#include <string.h>
#include "ble.h"
#include "sensor.h"

#define CONFIG_BT_NIMBLE_MAX_CONNECTIONS 1
#define CONFIG_BT_NIMBLE_ROLE_CENTRAL 1
#define CONFIG_BT_NIMBLE_STATIC_TO_DYNAMIC 1
#define VANA_SENSOR_HOST 1

enum { pdTRUE = 1 };
typedef struct {
    size_t size, used, capacity;
    uint8_t *bytes;
} StaticQueue_t, *QueueHandle_t;

static QueueHandle_t xQueueCreateStatic(size_t n, size_t size, uint8_t *bytes, QueueHandle_t q)
{
    *q = (StaticQueue_t){size, 0, n * size, bytes};
    return q;
}

static void xQueueReset(QueueHandle_t q) { q->used = 0; }

static int xQueueSend(QueueHandle_t q, const void *item, int wait)
{
    assert(!wait);
    if (q->used == q->capacity) return 0;
    memcpy(q->bytes + q->used, item, q->size);
    q->used += q->size;
    return pdTRUE;
}

static int xQueueReceive(QueueHandle_t q, void *item, int wait)
{
    assert(!wait);
    if (!q->used) return 0;
    memcpy(item, q->bytes, q->size);
    q->used -= q->size;
    memmove(q->bytes, q->bytes + q->size, q->used);
    return pdTRUE;
}

struct ble_npl_event { void (*fn)(struct ble_npl_event *); };
static struct ble_npl_event *queued;
static void *nimble_port_get_dflt_eventq(void) { return NULL; }
static void ble_npl_event_init(struct ble_npl_event *e, void (*fn)(struct ble_npl_event *), void *arg)
{
    assert(!e->fn);
    e->fn = fn;
}
static void ble_npl_event_deinit(struct ble_npl_event *e)
{
    assert(!queued && e->fn);
    e->fn = NULL;
}
static void ble_npl_eventq_put(void *q, struct ble_npl_event *e)
{
    assert(!queued);
    queued = e;
}

enum {
    BLE_ADDR_PUBLIC, BLE_ADDR_RANDOM, BLE_GAP_EVENT_DISC, BLE_GAP_EVENT_DISC_COMPLETE,
    BLE_GAP_EVENT_CONNECT, BLE_GAP_EVENT_DISCONNECT, BLE_GAP_EVENT_NOTIFY_RX,
    BLE_HS_EDONE, BLE_ERR_REM_USER_CONN_TERM, BLE_HS_CONN_HANDLE_NONE = UINT16_MAX,
    BLE_HS_FOREVER = INT32_MAX, BLE_OWN_ADDR_PUBLIC = 0, LINK = 42
};
struct os_mbuf { uint16_t length; uint8_t bytes[61]; };
#define OS_MBUF_PKTLEN(m) ((m)->length)
static int os_mbuf_copydata(struct os_mbuf *m, int offset, int length, void *out)
{
    assert(!offset && length == m->length);
    memcpy(out, m->bytes, length);
    return 0;
}
static uint16_t ble_att_mtu(uint16_t conn) { assert(conn == LINK); return 64; }

typedef struct { uint8_t type, val[6]; } ble_addr_t;
struct ble_gap_disc_params { int passive; };
struct ble_gap_disc_desc { ble_addr_t addr; uint8_t length_data; const uint8_t *data; };
struct ble_gap_event {
    int type;
    struct ble_gap_disc_desc disc;
    struct { int status; uint16_t conn_handle; } connect;
    struct { uint16_t conn_handle, attr_handle; struct os_mbuf *om; bool indication; } notify_rx;
};
typedef int gap_fn(struct ble_gap_event *, void *);
typedef struct { gap_fn *fn; void *arg; } listener_t;
static listener_t listener;
static const ble_addr_t target = {BLE_ADDR_RANDOM, {1, 2, 3, 4, 5, 0xc6}};
static int scanning, connect_rc, cancelled, terminated;
enum { ESP_OK = 0 };
static bool enabled, acl, initiating, extra_event;
static struct { void (*sync_cb)(void); void (*reset_cb)(int); } ble_hs_cfg;
static int esp_nimble_init(void) { assert(!enabled); enabled = true; return ESP_OK; }
static void nimble_port_run(void) {}
static int nimble_port_stop(void) { assert(enabled); enabled = false; return 0; }
static int esp_nimble_deinit(void) { assert(!enabled && !queued); return ESP_OK; }
static bool ble_hs_is_enabled(void) { return enabled; }
static bool ble_npl_eventq_is_empty(void *q) { return !queued && !extra_event; }
static int ble_gap_conn_active(void) { return initiating; }
uint16_t ble_hs_atomic_first_conn_handle(void) { return acl ? LINK : BLE_HS_CONN_HANDLE_NONE; }
static int ble_gap_disc_active(void) { return scanning; }
static int ble_gap_disc_cancel(void)
{
    assert(scanning);
    scanning = 0;
    listener = (listener_t){0};
    return 0;
}
static int ble_gap_conn_cancel(void) { cancelled++; return 0; }
static int ble_gap_terminate(uint16_t conn, int reason)
{
    assert(conn == LINK && reason == BLE_ERR_REM_USER_CONN_TERM);
    terminated++;
    return 0;
}

static int ble_gap_disc(int type, int ms, const struct ble_gap_disc_params *params, gap_fn *fn, void *arg)
{
    assert(!scanning && type == BLE_OWN_ADDR_PUBLIC && ms == 5000 && !params->passive);
    scanning = 1;
    listener = (listener_t){fn, arg};
    return 0;
}

static int ble_gap_connect(int type, const ble_addr_t *peer, int ms, void *params, gap_fn *fn, void *arg)
{
    assert(!scanning && type == BLE_OWN_ADDR_PUBLIC && ms == BLE_HS_FOREVER);
    assert(peer->type == target.type && !memcmp(peer->val, target.val, 6));
    listener = (listener_t){fn, arg};
    return connect_rc;
}

#define BLE_UUID16_DECLARE(id) (&(uint16_t){id})
static uint16_t ble_uuid_u16(const uint16_t *uuid) { return *uuid; }
struct ble_gatt_error { int status; };
struct ble_gatt_svc { uint16_t start_handle, end_handle; };
struct ble_gatt_chr { uint16_t def_handle, val_handle; struct { uint16_t u; } uuid; uint8_t properties; };
struct ble_gatt_dsc { uint16_t handle; struct { uint16_t u; } uuid; };
struct ble_gatt_attr { uint16_t handle, offset; struct os_mbuf *om; };
typedef int svc_fn(uint16_t, const struct ble_gatt_error *, const struct ble_gatt_svc *, void *);
typedef int chr_fn(uint16_t, const struct ble_gatt_error *, const struct ble_gatt_chr *, void *);
typedef int dsc_fn(uint16_t, const struct ble_gatt_error *, uint16_t, const struct ble_gatt_dsc *, void *);
typedef int write_fn(uint16_t, const struct ble_gatt_error *, struct ble_gatt_attr *, void *);
static svc_fn *on_service;
static chr_fn *on_chr;
static dsc_fn *on_dsc;
static write_fn *on_write, *on_read;
static int read_rc;

static int ble_gattc_disc_svc_by_uuid(uint16_t conn, const uint16_t *uuid, svc_fn *fn, void *arg)
{
    assert(conn == LINK && (*uuid == 0x180d || *uuid == 0x180f) && arg == listener.arg);
    on_service = fn;
    return 0;
}

static int ble_gattc_disc_all_chrs(uint16_t conn, uint16_t start, uint16_t end, chr_fn *fn, void *arg)
{
    assert(conn == LINK && start == 5 && end == 12 && arg == listener.arg);
    on_chr = fn;
    return 0;
}

static int ble_gattc_disc_all_dscs(uint16_t conn, uint16_t value, uint16_t end, dsc_fn *fn, void *arg)
{
    // NimBLE searches (value, end]. The first descriptor is at value + 1.
    assert(conn == LINK && value == 7 && end == 9 && arg == listener.arg);
    on_dsc = fn;
    return 0;
}

static int ble_gattc_write_flat(uint16_t conn, uint16_t attr, const void *bytes, uint16_t n, write_fn *fn, void *arg)
{
    assert(conn == LINK && attr == 8 && n == 2 && !memcmp(bytes, "\x01\x00", 2) && arg == listener.arg);
    on_write = fn;
    return 0;
}

static int ble_gattc_disc_chrs_by_uuid(uint16_t conn, uint16_t start, uint16_t end, const uint16_t *uuid,
                                      chr_fn *fn, void *arg)
{
    assert(conn == LINK && start == 13 && end == 16 && *uuid == 0x2a19 && arg == listener.arg);
    on_chr = fn;
    return 0;
}

static int ble_gattc_read(uint16_t conn, uint16_t attr, write_fn *fn, void *arg)
{
    assert(conn == LINK && attr == 15 && arg == listener.arg);
    on_read = fn;
    return read_rc;
}
