#include <assert.h>
#include <stdlib.h>
#include <string.h>
#include "ble.h"
#include "phone.h"

#define CONFIG_BT_NIMBLE_LOG_LEVEL_NONE 1
#define CONFIG_BT_NIMBLE_SM_SC 1
#define CONFIG_BT_NIMBLE_SM_SC_ONLY 1
#define CONFIG_BT_NIMBLE_SM_LVL 4
#define CONFIG_BT_NIMBLE_MAX_CONNECTIONS 1
#define CONFIG_BT_NIMBLE_L2CAP_COC_MAX_NUM 1
#define CONFIG_BT_NIMBLE_MSYS_1_BLOCK_COUNT 16

enum { LINK = 7, REVISION_HANDLE = 17, REVISION = 0x11223344, PAIR_BY = 60000, CLOSE_AT = 240000 };
static int64_t clock_ms;
static int64_t esp_timer_get_time(void) { return clock_ms * 1000; }

enum { pdTRUE = 1 };
typedef struct {
    size_t capacity, size, count;
    uint8_t *storage;
} StaticQueue_t, *QueueHandle_t;

static QueueHandle_t xQueueCreateStatic(size_t capacity, size_t size, uint8_t *storage, QueueHandle_t q)
{
    *q = (StaticQueue_t){capacity, size, 0, storage};
    return q;
}

static void xQueueReset(QueueHandle_t q) { q->count = 0; }

static int xQueueSend(QueueHandle_t q, const void *frame, int wait)
{
    assert(!wait);
    if (q->count == q->capacity) return 0;
    memcpy(q->storage + q->count++ * q->size, frame, q->size);
    return pdTRUE;
}

static int xQueueReceive(QueueHandle_t q, void *frame, int wait)
{
    assert(!wait);
    if (!q->count) return 0;
    memcpy(frame, q->storage, q->size);
    q->count--;
    memmove(q->storage, q->storage + q->size, q->count * q->size);
    return pdTRUE;
}

enum {
    BLE_HS_CONN_HANDLE_NONE = UINT16_MAX,
    BLE_HS_EAUTHEN = 1, BLE_HS_EBUSY, BLE_HS_EBADDATA, BLE_HS_ESTALLED, BLE_HS_ENOMEM,
    BLE_HS_EINVAL, BLE_HS_ENOTCONN, BLE_HS_EALREADY, BLE_HS_ENOENT,
    BLE_ATT_ERR_INSUFFICIENT_AUTHEN, BLE_ATT_ERR_WRITE_NOT_PERMITTED,
    BLE_ATT_ERR_INVALID_ATTR_VALUE_LEN, BLE_ATT_ERR_INSUFFICIENT_RES,
    BLE_GATT_ACCESS_OP_WRITE_CHR, BLE_GATT_SVC_TYPE_PRIMARY,
    BLE_GATT_CHR_F_READ, BLE_GATT_CHR_F_READ_ENC, BLE_GATT_CHR_F_READ_AUTHEN,
    BLE_GATT_CHR_F_WRITE, BLE_GATT_CHR_F_WRITE_ENC, BLE_GATT_CHR_F_WRITE_AUTHEN,
    BLE_GATT_CHR_F_NOTIFY, BLE_GATT_CHR_F_NOTIFY_INDICATE_ENC, BLE_GATT_CHR_F_NOTIFY_INDICATE_AUTHEN,
    BLE_SM_IO_CAP_DISP_YES_NO,
    BLE_GAP_EVENT_CONNECT, BLE_GAP_EVENT_DISCONNECT, BLE_GAP_EVENT_ADV_COMPLETE,
    BLE_GAP_EVENT_REPEAT_PAIRING, BLE_GAP_REPEAT_PAIRING_IGNORE, BLE_GAP_EVENT_PASSKEY_ACTION,
    BLE_GAP_EVENT_ENC_CHANGE, BLE_GAP_EVENT_SUBSCRIBE, BLE_GAP_EVENT_TERM_FAILURE,
    BLE_HS_ADV_F_DISC_GEN, BLE_HS_ADV_F_BREDR_UNSUP, BLE_GAP_CONN_MODE_UND,
    BLE_GAP_DISC_MODE_GEN, BLE_OWN_ADDR_RANDOM, BLE_ERR_REM_USER_CONN_TERM,
    BLE_L2CAP_EVENT_COC_ACCEPT, BLE_L2CAP_EVENT_COC_CONNECTED, BLE_L2CAP_EVENT_COC_DATA_RECEIVED,
    BLE_L2CAP_EVENT_COC_TX_UNSTALLED, BLE_L2CAP_EVENT_COC_DISCONNECTED,
    BLE_SM_IOACT_NONE = 0, BLE_SM_IOACT_INPUT = 2, BLE_SM_IOACT_NUMCMP = 4,
};

struct os_mbuf { uint16_t size; uint8_t bytes[980]; };
#define OS_MBUF_PKTLEN(m) ((m)->size)
static int allocated, pressure;
static int os_msys_count(void) { return CONFIG_BT_NIMBLE_MSYS_1_BLOCK_COUNT; }
static int os_msys_num_free(void) { return os_msys_count() - pressure; }

static int os_mbuf_append(struct os_mbuf *m, const void *data, size_t size)
{
    assert(m->size + size <= sizeof(m->bytes));
    memcpy(m->bytes + m->size, data, size);
    m->size += size;
    return 0;
}

static int os_mbuf_copydata(struct os_mbuf *m, size_t offset, size_t size, void *data)
{
    assert(offset + size <= m->size);
    memcpy(data, m->bytes + offset, size);
    return 0;
}

static struct os_mbuf *os_msys_get_pkthdr(int size, int header)
{
    struct os_mbuf *m = calloc(1, sizeof(*m));
    assert(m);
    allocated++;
    return m;
}

static void os_mbuf_free_chain(struct os_mbuf *m)
{
    if (m) allocated--;
    free(m);
}

static struct os_mbuf *ble_hs_mbuf_from_flat(const void *data, size_t size)
{
    struct os_mbuf *m = os_msys_get_pkthdr(size, 0);
    os_mbuf_append(m, data, size);
    return m;
}

struct ble_sm_io { int action, numcmp_accept; };
static struct {
    int sm_io_cap, sm_bonding, sm_mitm, sm_sc, sm_our_key_dist, sm_their_key_dist;
} ble_hs_cfg;
static int injected = -1, derived;
static int ble_sm_inject_io(int handle, struct ble_sm_io *io)
{
    assert(handle == LINK && io->action == BLE_SM_IOACT_NUMCMP);
    injected = io->numcmp_accept;
    return 0;
}

struct ble_sm_proc;
int __real_ble_sm_sc_io_action(struct ble_sm_proc *proc, uint8_t *action) { return 0; }
int __real_ble_sm_alg_gen_dhkey(const uint8_t *x, const uint8_t *y, const uint8_t *key, uint8_t *out)
{
    derived++;
    return 0;
}

#define BLE_UUID128_INIT(...) {0, {__VA_ARGS__}}
typedef struct { int u; uint8_t bytes[16]; } ble_uuid128_t;
struct ble_gatt_access_ctxt { int op, offset; struct os_mbuf *om; };
struct ble_gatt_chr_def {
    const int *uuid;
    int (*access_cb)(uint16_t, uint16_t, struct ble_gatt_access_ctxt *, void *);
    void *arg;
    uint16_t *val_handle;
    int min_key_size, flags;
};
struct ble_gatt_svc_def {
    int type;
    const int *uuid;
    const struct ble_gatt_chr_def *characteristics;
};
static const struct ble_gatt_chr_def *attributes;
static int notified, notify_rc;

void ble_store_config_init(void) {}
static void ble_svc_gap_init(void) {}
static void ble_svc_gatt_init(void) {}
static int ble_svc_gap_device_name_set(const char *s) { return strcmp(s, "Bike Computer"); }
static int ble_gatts_count_cfg(const struct ble_gatt_svc_def *s) { return 0; }
static int ble_gatts_add_svcs(const struct ble_gatt_svc_def *s)
{
    attributes = s->characteristics;
    *attributes[1].val_handle = REVISION_HANDLE;
    return 0;
}

static int ble_gatts_notify_custom(int handle, int attr, struct os_mbuf *m)
{
    assert(handle == LINK && attr == REVISION_HANDLE);
    assert(m->size == 4 && !memcmp(m->bytes, "\x44\x33\x22\x11", 4));
    notified++;
    os_mbuf_free_chain(m);
    return notify_rc;
}

enum { BLE_ADDR_PUBLIC = 0, BLE_ADDR_RANDOM = 1, BLE_SM_PAIR_KEY_DIST_ENC = 1, BLE_SM_PAIR_KEY_DIST_ID = 2 };
typedef struct { uint8_t val[6], type; } ble_addr_t;
#define BLE_ADDR_ANY (&(const ble_addr_t){0})
static int ble_addr_cmp(const ble_addr_t *a, const ble_addr_t *b) { return memcmp(a, b, sizeof(*a)); }
struct ble_store_key_sec { ble_addr_t peer_addr; };
struct ble_store_value_sec {
    ble_addr_t peer_addr;
    unsigned key_size, ltk_present, irk_present, authenticated, sc;
    uint8_t ltk[16], irk[16];
};
static struct ble_store_value_sec ram;
static bool restored, refuse_store;
static int ble_hs_id_copy_addr(int type, uint8_t *addr, int *nrpa)
{
    assert(type == BLE_ADDR_PUBLIC);
    memcpy(addr, (uint8_t[]){1,2,3,4,5,0}, 6);
    return 0;
}
struct ble_gap_conn_desc {
    struct { int encrypted, authenticated, bonded, key_size; } sec_state;
    ble_addr_t peer_id_addr;
};
struct ble_gap_event {
    int type;
    struct { int status, conn_handle; } connect, enc_change, term_failure;
    struct { int conn_handle, attr_handle, cur_notify; } subscribe;
    struct { int conn_handle; struct { int action; uint32_t numcmp; } params; } passkey;
};
struct ble_hs_adv_fields {
    int flags, num_uuids128, name_len, name_is_complete;
    const ble_uuid128_t *uuids128;
    const uint8_t *name;
};
struct ble_gap_adv_params { int conn_mode, disc_mode; };
typedef int gap_callback(struct ble_gap_event *, void *);
static gap_callback *on_gap;
static void *gap_arg;
static struct ble_gap_conn_desc security = {.sec_state = {1, 1, 1, 16}};
static int ready, scanning, advertising, terminated, resets;
static bool acl, terminating, stored_keys, cached_keypair;
static int clear_error, advertise_error, duration_ms;
static uint8_t address_id;

uint16_t ble_hs_atomic_first_conn_handle(void) { return acl ? LINK : BLE_HS_CONN_HANDLE_NONE; }
static int ble_store_write_our_sec(const struct ble_store_value_sec *s)
{
    assert(s->authenticated && s->sc && s->key_size == 16 && s->ltk_present && !s->irk_present);
    stored_keys = true;
    ram = *s;
    return 0;
}

static int ble_store_write_peer_sec(const struct ble_store_value_sec *s)
{
    if (refuse_store) return BLE_HS_ENOMEM;
    assert(!ble_addr_cmp(&s->peer_addr, &ram.peer_addr) && !memcmp(s->ltk, ram.ltk, 16));
    ram = *s;
    restored = true;
    return 0;
}

static int ble_store_read_peer_sec(const struct ble_store_key_sec *key, struct ble_store_value_sec *s)
{
    if (!stored_keys || ble_addr_cmp(&key->peer_addr, &ram.peer_addr)) return BLE_HS_ENOENT;
    *s = ram;
    return 0;
}

static int ble_store_util_bonded_peers(ble_addr_t *addr, int *n, int cap)
{
    assert(cap == 1 && !acl && !advertising);
    *n = stored_keys;
    *addr = ram.peer_addr;
    return 0;
}

static int ble_gap_unpair(const ble_addr_t *addr)
{
    if (!ble_addr_cmp(addr, BLE_ADDR_ANY)) return BLE_HS_EINVAL;
    assert(!acl && !advertising && !ble_addr_cmp(addr, &ram.peer_addr));
    restored = false;
    stored_keys = false;
    ram = (struct ble_store_value_sec){0};
    return 0;
}

static int ble_store_clear(void)
{
    assert(!acl && !advertising);
    assert(!restored);
    if (!clear_error) stored_keys = false;
    return clear_error;
}

void ble_sm_sc_init(void)
{
    assert(!acl && !advertising);
    cached_keypair = false;
}

int32_t ble_ready(void) { return ready; }
static int ble_gap_disc_active(void) { return scanning; }
static int ble_gap_adv_active(void) { return advertising; }
static void ble_hs_sched_reset(int reason) { resets++; }
static int ble_gap_adv_stop(void)
{
    if (!advertising) return BLE_HS_EALREADY;
    advertising = 0;
    return 0;
}

static int ble_gap_conn_find(int handle, struct ble_gap_conn_desc *desc)
{
    if (desc) *desc = security;
    return acl && handle == LINK ? 0 : BLE_HS_ENOTCONN;
}

static int ble_gap_terminate(int handle, int reason)
{
    assert(handle == LINK && reason == BLE_ERR_REM_USER_CONN_TERM);
    if (!acl) return BLE_HS_ENOTCONN;
    if (terminating) return BLE_HS_EALREADY;
    terminating = true;
    terminated++;
    return 0;
}

static int ble_hs_id_gen_rnd(int nrpa, ble_addr_t *addr)
{
    assert(!nrpa);
    *addr = (ble_addr_t){.val = {++address_id, 2, 3, 4, 5, 0xc0}};
    return 0;
}

static int ble_hs_id_set_rnd(uint8_t *addr) { return addr[5] != 0xc0; }
static int ble_gap_adv_set_fields(const struct ble_hs_adv_fields *f)
{
    assert(f->num_uuids128 == 1 && f->uuids128->bytes[10] == 1);
    return 0;
}

static int ble_gap_adv_rsp_set_fields(const struct ble_hs_adv_fields *f)
{
    assert(!strcmp((const char *)f->name, "Bike Computer"));
    return 0;
}

static int ble_gap_adv_start(int type, void *addr, int duration, const struct ble_gap_adv_params *p,
                             gap_callback *callback, void *arg)
{
    assert(!advertising && !acl && stored_keys == restored && !cached_keypair);
    assert(type == BLE_OWN_ADDR_RANDOM && duration > 0);
    if (advertise_error) return advertise_error;
    duration_ms = duration;
    advertising = 1;
    on_gap = callback;
    gap_arg = arg;
    return 0;
}

struct ble_npl_event { void (*fn)(struct ble_npl_event *); };
static struct ble_npl_event *pending[4];
static size_t pending_count;
static void *nimble_port_get_dflt_eventq(void) { return NULL; }
static void ble_npl_event_init(struct ble_npl_event *e, void (*fn)(struct ble_npl_event *), void *arg)
{
    assert(!e->fn);
    e->fn = fn;
}

static void ble_npl_event_deinit(struct ble_npl_event *e)
{
    assert(!pending_count && e->fn);
    e->fn = NULL;
}

static void ble_npl_eventq_put(void *queue, struct ble_npl_event *e)
{
    for (size_t i = 0; i < pending_count; i++) if (pending[i] == e) return;
    assert(pending_count < sizeof(pending) / sizeof(*pending));
    pending[pending_count++] = e;
}

struct ble_l2cap_chan { int id; };
struct ble_l2cap_chan_info { uint16_t peer_l2cap_mtu; };
struct ble_l2cap_event {
    int type;
    struct {
        int status, conn_handle, peer_sdu_size;
        struct ble_l2cap_chan *chan;
        struct os_mbuf *sdu_rx;
    } accept, connect, disconnect, receive, tx_unstalled;
};
typedef int coc_callback(struct ble_l2cap_event *, void *);
static coc_callback *on_coc;
static struct ble_l2cap_chan link_channel;
static int mps = 258, arm_rc, tx_rc;
static struct os_mbuf *armed, *held;
static size_t max_sdu, sent_size;
static uint8_t sent[128 * 256];

static int ble_l2cap_create_server(int psm, int mtu, coc_callback *callback, void *arg)
{
    assert(!on_coc && psm == 0x81 && mtu == 980 && !arg);
    on_coc = callback;
    return 0;
}

static int ble_l2cap_get_chan_info(struct ble_l2cap_chan *chan, struct ble_l2cap_chan_info *info)
{
    info->peer_l2cap_mtu = mps;
    return 0;
}

// IDF 5.5.6 keeps the RX buffer on ENOENT and the stalled TX until completion.
static int ble_l2cap_recv_ready(struct ble_l2cap_chan *chan, struct os_mbuf *m)
{
    assert(!armed && chan == &link_channel);
    if (arm_rc != BLE_HS_EBUSY) armed = m;
    return arm_rc;
}

static int ble_l2cap_send(struct ble_l2cap_chan *chan, struct os_mbuf *m)
{
    assert(!held && chan == &link_channel && m->size <= max_sdu);
    if (tx_rc == BLE_HS_EBUSY || tx_rc == BLE_HS_EBADDATA) return tx_rc;
    if (!tx_rc || tx_rc == BLE_HS_ESTALLED) {
        assert(sent_size + m->size <= sizeof(sent));
        memcpy(sent + sent_size, m->bytes, m->size);
        sent_size += m->size;
    }
    if (tx_rc == BLE_HS_ESTALLED) held = m;
    else os_mbuf_free_chain(m);
    return tx_rc;
}


struct ble_gap_upd_params {
    uint16_t itvl_min, itvl_max, latency, supervision_timeout, min_ce_len, max_ce_len;
};

static int ble_gap_update_params(uint16_t handle, const struct ble_gap_upd_params *busy)
{
    assert(handle == LINK && busy->itvl_min == 12 && busy->itvl_max == 12);
    assert(!busy->latency && busy->supervision_timeout == 600);
    assert(!busy->min_ce_len && busy->max_ce_len == 24);
    return BLE_HS_EBUSY;
}
static int ble_gap_set_prefered_le_phy(uint16_t handle, uint8_t tx, uint8_t rx, uint16_t options)
{
    assert(handle == LINK && tx == 2 && rx == 2 && !options);
    return BLE_HS_EBUSY;
}
