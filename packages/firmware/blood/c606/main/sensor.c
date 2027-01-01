#include "ble.h"
#include "sensor.h"
#include <stdatomic.h>
#include <string.h>
#include "freertos/FreeRTOS.h"
#include "freertos/queue.h"
#include "host/ble_hs.h"
#include "nimble/nimble_port.h"

#if CONFIG_BT_NIMBLE_ROLE_PERIPHERAL || CONFIG_BT_NIMBLE_ROLE_BROADCASTER || CONFIG_BT_NIMBLE_GATT_SERVER || \
    CONFIG_BT_NIMBLE_SECURITY_ENABLE || CONFIG_BT_NIMBLE_L2CAP_COC_MAX_NUM || CONFIG_BT_NIMBLE_MAX_CONNECTIONS != 1
#error "The public measurement receiver is a client only"
#endif

enum request { DISCOVER = 1, CONNECT, SERVICE, CHARACTERISTICS, DESCRIPTORS, SUBSCRIBE, CLOSE,
               FIRST_SERVICE, FIRST_CHARACTERISTIC, READ_VALUE };
enum kind {
    AD = 1, CONNECTED, SERVICE_FOUND, SERVICES_DONE, CHAR_FOUND, CHARS_DONE, DESC_FOUND, DESCS_DONE,
    SUBSCRIBED, NOTIFICATION, DROPPED, FAILED, CLOSED, READ_RESULT, OPTIONAL_FAILED
};

typedef struct {
    enum kind kind;
    uint16_t a, b, c, d;
    uint8_t address[6], data[60];
} report_t;

enum { DEPTH = 16 };
static StaticQueue_t queue;
static uint8_t storage[DEPTH * sizeof(report_t)];
static QueueHandle_t reports;
// A single outstanding optional request must not consume notification capacity.
static StaticQueue_t reply_queue;
static uint8_t reply_storage[sizeof(report_t)];
static QueueHandle_t replies;
static atomic_uint owner, drops;
static atomic_bool closed, pending;
static struct ble_npl_event work;
static struct {
    uint32_t generation, op, a, b;
    ble_addr_t peer;
} request;

static uint16_t handle = BLE_HS_CONN_HANDLE_NONE;
static bool connecting;

int sensor_active(void) { return owner != 0; }

void sensor_reset(void)
{
    connecting = false;
    handle = BLE_HS_CONN_HANDLE_NONE;
    closed = true;
}

static bool current(void *token)
{
    return !closed && (uintptr_t)token == owner;
}

static void post(void *token, report_t report)
{
    if (!current(token)) return;
    if (drops || xQueueSend(reports, &report, 0) != pdTRUE) drops++;
}

static void reply(void *token, report_t report)
{
    if (current(token)) xQueueSend(replies, &report, 0);
}

static int gap(struct ble_gap_event *event, void *token)
{
    if (!current(token)) return 0;
    switch (event->type) {
    case BLE_GAP_EVENT_DISC: {
        const struct ble_gap_disc_desc *disc = &event->disc;
        if (disc->addr.type != BLE_ADDR_PUBLIC && disc->addr.type != BLE_ADDR_RANDOM) break;
        report_t report = {.kind = AD, disc->addr.type == BLE_ADDR_RANDOM, disc->length_data};
        if (disc->length_data > 31) { drops++; break; }
        memcpy(report.address, disc->addr.val, sizeof(report.address));
        if (disc->length_data) memcpy(report.data, disc->data, disc->length_data);
        post(token, report);
        break;
    }
    case BLE_GAP_EVENT_DISC_COMPLETE:
    case BLE_GAP_EVENT_DISCONNECT:
        sensor_reset();
        break;
    case BLE_GAP_EVENT_CONNECT:
        connecting = false;
        if (event->connect.status != 0) { sensor_reset(); break; }
        handle = event->connect.conn_handle;
        post(token, (report_t){.kind = CONNECTED});
        break;
    case BLE_GAP_EVENT_NOTIFY_RX: {
        if (event->notify_rx.conn_handle != handle || event->notify_rx.indication) break;
        struct os_mbuf *packet = event->notify_rx.om;
        uint16_t length = OS_MBUF_PKTLEN(packet);
        report_t report = {.kind = NOTIFICATION, event->notify_rx.attr_handle, ble_att_mtu(handle), length};
        if (length > sizeof(report.data) || os_mbuf_copydata(packet, 0, length, report.data) != 0) {
            drops++;
            break;
        }
        post(token, report);
        break;
    }
    default: break;
    }
    return 0;
}

static int service(uint16_t conn, const struct ble_gatt_error *err, const struct ble_gatt_svc *s, void *token)
{
    if (!err->status && s) post(token, (report_t){.kind = SERVICE_FOUND, s->start_handle, s->end_handle});
    else post(token, (report_t){.kind = err->status == BLE_HS_EDONE ? SERVICES_DONE : FAILED});
    return 0;
}

static int characteristic(uint16_t conn, const struct ble_gatt_error *err, const struct ble_gatt_chr *c, void *token)
{
    if (!err->status && c) {
        post(token, (report_t){.kind = CHAR_FOUND, c->def_handle, c->val_handle, ble_uuid_u16(&c->uuid.u), c->properties});
    } else post(token, (report_t){.kind = err->status == BLE_HS_EDONE ? CHARS_DONE : FAILED});
    return 0;
}

static int descriptor(uint16_t conn, const struct ble_gatt_error *err, uint16_t value,
                      const struct ble_gatt_dsc *d, void *token)
{
    if (!err->status && d) post(token, (report_t){.kind = DESC_FOUND, d->handle, ble_uuid_u16(&d->uuid.u)});
    else post(token, (report_t){.kind = err->status == BLE_HS_EDONE ? DESCS_DONE : FAILED});
    return 0;
}

static int subscribed(uint16_t conn, const struct ble_gatt_error *err, struct ble_gatt_attr *attr, void *token)
{
    post(token, (report_t){.kind = err->status ? FAILED : SUBSCRIBED});
    return 0;
}

// A nonzero callback result stops NimBLE discovery at the first UUID match.
static int first_service(uint16_t conn, const struct ble_gatt_error *err, const struct ble_gatt_svc *s, void *token)
{
    if (!err->status && s) reply(token, (report_t){.kind = SERVICE_FOUND, s->start_handle, s->end_handle});
    else reply(token, (report_t){.kind = OPTIONAL_FAILED});
    return 1;
}

static int first_chr(uint16_t conn, const struct ble_gatt_error *err, const struct ble_gatt_chr *c, void *token)
{
    if (!err->status && c) {
        reply(token, (report_t){.kind = CHAR_FOUND, c->def_handle, c->val_handle, ble_uuid_u16(&c->uuid.u), c->properties});
    } else reply(token, (report_t){.kind = OPTIONAL_FAILED});
    return 1;
}

static int read_value(uint16_t conn, const struct ble_gatt_error *err, struct ble_gatt_attr *attr, void *token)
{
    if (!current(token)) return 0;
    report_t report = {.kind = OPTIONAL_FAILED};
    if (!err->status && attr && attr->om && !attr->offset) {
        uint16_t length = OS_MBUF_PKTLEN(attr->om);
        if (length <= sizeof(report.data) && os_mbuf_copydata(attr->om, 0, length, report.data) == 0) {
            report.kind = READ_RESULT;
            report.a = attr->handle;
            report.b = length;
        }
    }
    reply(token, report);
    return 0;
}

static int submit(void *token)
{
    uint32_t a = request.a, b = request.b;
    switch (request.op) {
    case DISCOVER: {
        const struct ble_gap_disc_params params = {.passive = 0};
        return ble_gap_disc(BLE_OWN_ADDR_PUBLIC, a, &params, gap, token);
    }
    case CONNECT: {
        if (ble_gap_disc_cancel() != 0) return -1;
        connecting = true;
        int rc = ble_gap_connect(BLE_OWN_ADDR_PUBLIC, &request.peer, BLE_HS_FOREVER, NULL, gap, token);
        if (rc) connecting = false;
        return rc;
    }
    case SERVICE:
        return ble_gattc_disc_svc_by_uuid(handle, BLE_UUID16_DECLARE(a), service, token);
    case CHARACTERISTICS:
        return ble_gattc_disc_all_chrs(handle, a, b, characteristic, token);
    case DESCRIPTORS:
        return ble_gattc_disc_all_dscs(handle, a, b, descriptor, token);
    case SUBSCRIBE: {
        static const uint8_t enabled[] = {1, 0};
        return ble_gattc_write_flat(handle, a, enabled, sizeof(enabled), subscribed, token);
    }
    case FIRST_SERVICE:
        return ble_gattc_disc_svc_by_uuid(handle, BLE_UUID16_DECLARE(a), first_service, token);
    case FIRST_CHARACTERISTIC:
        return ble_gattc_disc_chrs_by_uuid(handle, (uint16_t)a, a >> 16, BLE_UUID16_DECLARE(b), first_chr, token);
    case READ_VALUE:
        return ble_gattc_read(handle, a, read_value, token);
    case CLOSE:
        if (connecting) return ble_gap_conn_cancel();
        if (handle != BLE_HS_CONN_HANDLE_NONE) return ble_gap_terminate(handle, BLE_ERR_REM_USER_CONN_TERM);
        if (ble_gap_disc_active() && ble_gap_disc_cancel() != 0) return -1;
        sensor_reset();
        return 0;
    default: return -1;
    }
}

static void run_request(struct ble_npl_event *unused)
{
    void *token = (void *)(uintptr_t)request.generation;
    if (current(token) && submit(token)) {
        if (request.op == FIRST_SERVICE || request.op == FIRST_CHARACTERISTIC || request.op == READ_VALUE)
            reply(token, (report_t){.kind = OPTIONAL_FAILED});
        else post(token, (report_t){.kind = FAILED});
    }
    pending = false;
}

int sensor_configure(void)
{
    reports = xQueueCreateStatic(DEPTH, sizeof(report_t), storage, &queue);
    replies = xQueueCreateStatic(1, sizeof(report_t), reply_storage, &reply_queue);
    ble_npl_event_init(&work, run_request, NULL);
    return reports && replies ? 0 : -1;
}

#if VANA_SENSOR_HOST
void sensor_deconfigure(void)
{
    ble_npl_event_deinit(&work);
    xQueueReset(reports);
    xQueueReset(replies);
}
#endif

int32_t board_sensor_request(uint32_t generation, uint32_t op, uint32_t a, uint32_t b,
                             const uint8_t *peer, size_t length)
{
    if (!generation || pending) return -1;
    if (op == DISCOVER) {
        int32_t rc = ble_ready();
        if (rc != 0) return rc;
        if (owner || ble_gap_disc_active() || !a || a >= BLE_HS_FOREVER) return -1;
        xQueueReset(reports);
        xQueueReset(replies);
        drops = 0;
        owner = generation;
        closed = false;
    } else if (owner != generation || closed) return -1;
    if (op == CONNECT) {
        if (length != sizeof(request.peer.val)) return -1;
        memcpy(request.peer.val, peer, length);
        request.peer.type = a ? BLE_ADDR_RANDOM : BLE_ADDR_PUBLIC;
    }
    request.generation = generation;
    request.op = op;
    request.a = a;
    request.b = b;
    pending = true;
    ble_npl_eventq_put(nimble_port_get_dflt_eventq(), &work);
    return 0;
}

int32_t board_sensor_next(uint32_t *fields, size_t count, uint8_t *address, size_t address_len,
                          uint8_t *data, size_t capacity)
{
    report_t item;
    if (count != 5 || address_len != sizeof(item.address) || capacity < sizeof(item.data) || !owner || pending) return 0;
    fields[0] = owner;
    if (closed) {
        owner = 0;
        return CLOSED;
    }
    fields[1] = atomic_exchange(&drops, 0);
    if (fields[1]) return DROPPED;
    if (xQueueReceive(replies, &item, 0) != pdTRUE && xQueueReceive(reports, &item, 0) != pdTRUE) return 0;
    fields[1] = item.a;
    fields[2] = item.b;
    fields[3] = item.c;
    fields[4] = item.d;
    memcpy(address, item.address, sizeof(item.address));
    memcpy(data, item.data, sizeof(item.data));
    return item.kind;
}
