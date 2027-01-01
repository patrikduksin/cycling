#include "phone.h"
#include "ble.h"
#include <stdatomic.h>
#include <string.h>
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/queue.h"
#include "host/ble_hs.h"
#include "nimble/nimble_port.h"
#include "services/gap/ble_svc_gap.h"
#include "services/gatt/ble_svc_gatt.h"

#if !CONFIG_BT_NIMBLE_LOG_LEVEL_NONE || !CONFIG_BT_NIMBLE_SM_SC || \
    CONFIG_BT_NIMBLE_SM_LEGACY || CONFIG_BT_NIMBLE_SM_SC_DEBUG_KEYS || \
    CONFIG_BT_NIMBLE_STATIC_PASSKEY || CONFIG_BT_NIMBLE_HANDLE_REPEAT_PAIRING_DELETION || \
    CONFIG_BT_NIMBLE_SM_LVL != 4 || CONFIG_BT_NIMBLE_SM_SC_ONLY != 1 || \
    CONFIG_BT_NIMBLE_ENABLE_CONN_REATTEMPT || \
    CONFIG_BT_NIMBLE_MAX_CONNECTIONS != 1 || CONFIG_BT_NIMBLE_L2CAP_COC_MAX_NUM != 1
#error "The phone bench requires a single Secure Connections link and channel"
#endif

// Four incoming credits on the S3. Blood still consumes 256-byte pieces.
enum { PSM = 0x0081, FRAME = 256, RX = 16, RX_MTU = 4 * 245 };
static const uint8_t name[] = "Bike Computer";
static uint32_t revision;
static atomic_uint ack;
static atomic_bool subscribed;
static uint16_t revision_handle;

enum phase {
    OFF, PAIRABLE, NUMERIC, KEY_CHECKED, PENDING, CONFIRMED,
    VERIFIED, OPENED, STREAM, CLOSED, LOST, FAILED, DRAINING, WAIT_LINK, BLOCKED
};
static atomic_int phase;
static atomic_int connection = BLE_HS_CONN_HANDLE_NONE;
static atomic_uint generation = 1;
static struct ble_npl_event barrier;
static uint32_t comparison;
static uint64_t pair_by_ms, close_at_ms;

// NimBLE owns the RAM key store. On a reconnect, import exactly one
// authenticated LE Secure Connections record before starting GAP.
enum { TEMPORARY = 0, ENROLL = 1, RECONNECT = 2, RECORD = 40 };
static uint32_t policy;
static ble_addr_t expected;

static bool restore_phone(const uint8_t *record)
{
    struct ble_store_value_sec value = {
        .peer_addr.type = record[0], .key_size = 16, .ltk_present = 1, .authenticated = 1, .sc = 1,
    };
    memcpy(value.peer_addr.val, record + 1, 6);
    expected = value.peer_addr;
    memcpy(value.ltk, record + 24, 16);
    if (ble_store_write_our_sec(&value)) return false;
    value.irk_present = record[7];
    if (value.irk_present) memcpy(value.irk, record + 8, 16);
    return ble_store_write_peer_sec(&value) == 0;
}

static bool reset_store(void)
{
    if (policy != TEMPORARY) {
        ble_addr_t addr;
        int n = 0;
        if (ble_store_util_bonded_peers(&addr, &n, 1)) return false;
        // An IRK can also be present in the controller resolving list.
        if (n && ble_addr_cmp(&addr, BLE_ADDR_ANY) && ble_gap_unpair(&addr)) return false;
    }
    return ble_store_clear() == 0;
}

static uint64_t now_ms(void)
{
    return esp_timer_get_time() / 1000;
}

static bool advance(int from, int to)
{
    return atomic_compare_exchange_strong(&phase, &from, to);
}

int phone_active(void)
{
    int p = phase;
    return p != OFF && p != BLOCKED;
}

static void finish(int reason)
{
    int p = phase;
    while (p > OFF && p < LOST && !advance(p, reason)) p = phase;
}

void phone_reset(void) { finish(FAILED); }

// IDF 5.5.6 checks the MITM bit but can still select Just Works. Its debug
// option covers only our own key. Veto both before deriving a shared key.
// These two hooks run under the host lock. They must never call back into it.
struct ble_sm_proc;
int __real_ble_sm_sc_io_action(struct ble_sm_proc *, uint8_t *);
int __wrap_ble_sm_sc_io_action(struct ble_sm_proc *proc, uint8_t *action)
{
    int rc = __real_ble_sm_sc_io_action(proc, action);
    if (policy != RECONNECT && !rc && *action == BLE_SM_IOACT_NUMCMP) advance(PAIRABLE, NUMERIC);
    else phone_reset();
    return rc;
}

int __real_ble_sm_alg_gen_dhkey(const uint8_t *, const uint8_t *, const uint8_t *, uint8_t *);
int __wrap_ble_sm_alg_gen_dhkey(const uint8_t *x, const uint8_t *y,
                                const uint8_t *key, uint8_t *out)
{
    // Bluetooth Core, Vol 3, Part H, 2.3.5.6.1, debug X in SMP byte order.
    static const uint8_t debug_x[] = {
        0xe6, 0x9d, 0x35, 0x0e, 0x48, 0x01, 0x03, 0xcc, 0xdb, 0xfd, 0xf4, 0xac, 0x11, 0x91, 0xf4, 0xef,
        0xb9, 0xa5, 0xf9, 0xe9, 0xa7, 0x83, 0x2c, 0x5e, 0x2c, 0xbe, 0x97, 0xf2, 0xd2, 0x03, 0xb0, 0x20,
    };
    if (!memcmp(x, debug_x, sizeof(debug_x)) || !advance(NUMERIC, KEY_CHECKED)) {
        phone_reset();
        return BLE_HS_EAUTHEN;
    }
    return __real_ble_sm_alg_gen_dhkey(x, y, key, out);
}

static bool secure(uint16_t handle)
{
    struct ble_gap_conn_desc desc;
    if (handle == BLE_HS_CONN_HANDLE_NONE || handle != connection || now_ms() >= close_at_ms) return false;
    if (ble_gap_conn_find(handle, &desc)) return false;
    if (policy == RECONNECT && ble_addr_cmp(&desc.peer_id_addr, &expected)) return false;
    return desc.sec_state.encrypted && desc.sec_state.authenticated &&
           desc.sec_state.bonded && desc.sec_state.key_size == 16;
}

static bool verified(uint16_t handle)
{
    int p = phase;
    return p >= VERIFIED && p <= CLOSED && secure(handle);
}

int32_t board_phone_bond(uint8_t *record, size_t capacity)
{
    int p = phase;
    if (p >= LOST) return -1;
    if (policy == TEMPORARY || p < VERIFIED) return 0;
    uint16_t handle = connection;
    if (!verified(handle)) return -1;
    if (policy == RECONNECT) return 1;
    struct ble_gap_conn_desc desc;
    if (!record || capacity != RECORD || ble_gap_conn_find(handle, &desc)) return -1;
    struct ble_store_key_sec key = {.peer_addr = desc.peer_id_addr};
    struct ble_store_value_sec value;
    if (key.peer_addr.type > BLE_ADDR_RANDOM || !ble_addr_cmp(&key.peer_addr, BLE_ADDR_ANY) ||
        ble_store_read_peer_sec(&key, &value) ||
        !value.sc || !value.authenticated || !value.ltk_present || value.key_size != 16 ||
        ble_addr_cmp(&value.peer_addr, &desc.peer_id_addr) || !verified(handle)) return -1;
    record[0] = value.peer_addr.type;
    memcpy(record + 1, value.peer_addr.val, 6);
    record[7] = value.irk_present;
    if (value.irk_present) memcpy(record + 8, value.irk, 16);
    else memset(record + 8, 0, 16);
    memcpy(record + 24, value.ltk, 16);
    return 2;
}

#define VANA(n) BLE_UUID128_INIT(0x06, 0xc6, 0x06, 0xc6, 0x06, 0xc6, 0x6b, 0x6e, \
                                 0x69, 0x4c, n, 0x00, 0x41, 0x4e, 0x41, 0x56)
static const ble_uuid128_t service = VANA(1), psm_id = VANA(2), revision_id = VANA(3), ack_id = VANA(4);

static int access_value(uint16_t handle, uint16_t attr, struct ble_gatt_access_ctxt *ctx, void *arg)
{
    if (!verified(handle)) return BLE_ATT_ERR_INSUFFICIENT_AUTHEN;
    if (ctx->op == BLE_GATT_ACCESS_OP_WRITE_CHR) {
        if (arg != &ack) return BLE_ATT_ERR_WRITE_NOT_PERMITTED;
        uint32_t value;
        if (ctx->offset || OS_MBUF_PKTLEN(ctx->om) != sizeof(value) ||
            os_mbuf_copydata(ctx->om, 0, sizeof(value), &value)) return BLE_ATT_ERR_INVALID_ATTR_VALUE_LEN;
        ack = value;
        return 0;
    }
    static const uint16_t psm = PSM;
    uint32_t value = arg == &ack ? ack : revision;
    int rc = arg ? os_mbuf_append(ctx->om, &value, sizeof(value))
                 : os_mbuf_append(ctx->om, &psm, sizeof(psm));
    return rc ? BLE_ATT_ERR_INSUFFICIENT_RES : 0;
}

#define AUTH_READ (BLE_GATT_CHR_F_READ | BLE_GATT_CHR_F_READ_ENC | BLE_GATT_CHR_F_READ_AUTHEN)
static const struct ble_gatt_chr_def characteristics[] = {
    {.uuid = &psm_id.u, .access_cb = access_value, .min_key_size = 16, .flags = AUTH_READ},
    {.uuid = &revision_id.u, .access_cb = access_value, .min_key_size = 16,
     .arg = &revision, .val_handle = &revision_handle,
     .flags = AUTH_READ | BLE_GATT_CHR_F_NOTIFY | BLE_GATT_CHR_F_NOTIFY_INDICATE_ENC |
              BLE_GATT_CHR_F_NOTIFY_INDICATE_AUTHEN},
    {.uuid = &ack_id.u, .access_cb = access_value, .min_key_size = 16, .arg = &ack,
     .flags = AUTH_READ | BLE_GATT_CHR_F_WRITE | BLE_GATT_CHR_F_WRITE_ENC | BLE_GATT_CHR_F_WRITE_AUTHEN},
    {0},
};
static const struct ble_gatt_svc_def services[] = {
    {.type = BLE_GATT_SVC_TYPE_PRIMARY, .uuid = &service.u, .characteristics = characteristics},
    {0},
};

static void terminate(uint16_t handle)
{
    int rc = ble_gap_terminate(handle, BLE_ERR_REM_USER_CONN_TERM);
    if (rc && rc != BLE_HS_EALREADY && rc != BLE_HS_ENOTCONN) ble_hs_sched_reset(rc);
}

static void resume_drain(void)
{
    if (advance(WAIT_LINK, DRAINING)) ble_npl_eventq_put(nimble_port_get_dflt_eventq(), &barrier);
}

static int gap(struct ble_gap_event *event, void *arg)
{
    if ((uintptr_t)arg != generation) {
        return event->type == BLE_GAP_EVENT_REPEAT_PAIRING ? BLE_GAP_REPEAT_PAIRING_IGNORE : 0;
    }
    switch (event->type) {
    case BLE_GAP_EVENT_CONNECT:
        if (event->connect.status) {
            phone_reset();
            // A failed remote feature query can leave the ACL up in IDF 5.5.6.
            if (!ble_gap_conn_find(event->connect.conn_handle, NULL)) terminate(event->connect.conn_handle);
            // A disconnect before CONNECT can be reported as a failed CONNECT.
            resume_drain();
            break;
        }
        // SMP can run while NimBLE defers CONNECT for remote version discovery.
        // The comparison callback is delivered only after CONNECT.
        connection = event->connect.conn_handle;
        if (now_ms() >= pair_by_ms) phone_reset();
        if (phase >= LOST) terminate(event->connect.conn_handle);
        break;
    case BLE_GAP_EVENT_DISCONNECT:
        connection = BLE_HS_CONN_HANDLE_NONE;
        finish(LOST);
        resume_drain();
        break;
    case BLE_GAP_EVENT_TERM_FAILURE:
        ble_hs_sched_reset(event->term_failure.status);
        break;
    case BLE_GAP_EVENT_ADV_COMPLETE:
        phone_reset();
        break;
    case BLE_GAP_EVENT_REPEAT_PAIRING:
        phone_reset();
        return BLE_GAP_REPEAT_PAIRING_IGNORE;
    case BLE_GAP_EVENT_PASSKEY_ACTION:
        if (event->passkey.conn_handle != connection || phase != KEY_CHECKED || now_ms() >= pair_by_ms ||
            event->passkey.params.action != BLE_SM_IOACT_NUMCMP ||
            event->passkey.params.numcmp > 999999) {
            phone_reset();
            break;
        }
        comparison = event->passkey.params.numcmp;
        advance(KEY_CHECKED, PENDING);
        break;
    case BLE_GAP_EVENT_ENC_CHANGE:
        // A refresh on an established link must recheck security without repeating pairing.
        if (event->enc_change.status || !secure(event->enc_change.conn_handle) ||
            (phase < VERIFIED && !advance(policy == RECONNECT ? PAIRABLE : CONFIRMED, VERIFIED))) phone_reset();
        break;
    case BLE_GAP_EVENT_SUBSCRIBE:
        if (event->subscribe.attr_handle == revision_handle) {
            subscribed = event->subscribe.cur_notify && verified(event->subscribe.conn_handle);
        }
        break;
    }
    return 0;
}

bool board_phone_subscription(uint32_t *acked)
{
    if (!subscribed || phase != VERIFIED) return false;
    *acked = ack;
    return true;
}

int32_t board_phone_notify(void)
{
    uint16_t handle = connection;
    if (!subscribed || phase != VERIFIED || !verified(handle)) return 1;
    struct os_mbuf *value = ble_hs_mbuf_from_flat(&revision, sizeof(revision));
    if (!value) return -1;
    int rc = ble_gatts_notify_custom(handle, revision_handle, value);
    if (rc == BLE_HS_ENOTCONN) return 1;
    return rc ? -1 : 0;
}

int32_t board_phone_passkey(void)
{
    return phase == PENDING && now_ms() < pair_by_ms ? (int32_t)comparison : -1;
}

int32_t board_phone_confirm(uint32_t number)
{
    struct ble_sm_io io = {.action = BLE_SM_IOACT_NUMCMP};
    if (phase == PENDING && now_ms() < pair_by_ms) {
        io.numcmp_accept = number == comparison && advance(PENDING, CONFIRMED);
        if (!ble_sm_inject_io(connection, &io) && io.numcmp_accept) return 0;
    }
    board_phone_stop();
    return -1;
}

// Only copied SDUs cross tasks. The host cannot block in an RX callback.
// TX has one producer and one consumer. Publishing ready hands off the buffer.
typedef struct {
    uint16_t length;
    uint8_t bytes[FRAME];
} frame_t;
static QueueHandle_t incoming;
static frame_t outgoing;
static atomic_bool ready_to_send;

// Only the host task sees a channel pointer, including during teardown.
static struct ble_l2cap_chan *channel;
static uint16_t peer_mtu, peer_mps;
static bool stalled;
static struct ble_npl_event pump;

static int arm(struct ble_l2cap_chan *chan)
{
    struct os_mbuf *rx = os_msys_get_pkthdr(FRAME, 0);
    if (!rx) return BLE_HS_ENOMEM;
    int rc = ble_l2cap_recv_ready(chan, rx);
    // IDF attaches the SDU before checking for ENOENT.
    if (rc == BLE_HS_EBUSY) os_mbuf_free_chain(rx);
    return rc;
}

static void receive(struct os_mbuf *rx)
{
    size_t size = OS_MBUF_PKTLEN(rx);
    bool ok = size && size <= RX_MTU && verified(connection);
    for (size_t pos = 0; ok && pos < size; pos += FRAME) {
        size_t left = size - pos;
        frame_t frame = {.length = left < FRAME ? left : FRAME};
        ok = !os_mbuf_copydata(rx, pos, frame.length, frame.bytes) &&
             xQueueSend(incoming, &frame, 0) == pdTRUE;
    }
    os_mbuf_free_chain(rx);
    if (!ok || arm(channel)) phone_reset();
}

static int coc(struct ble_l2cap_event *event, void *arg)
{
    switch (event->type) {
    case BLE_L2CAP_EVENT_COC_ACCEPT: {
        if (phase != VERIFIED || !verified(event->accept.conn_handle)) return BLE_HS_EAUTHEN;
        if (channel) return BLE_HS_EBUSY;
        struct ble_l2cap_chan_info info;
        if (ble_l2cap_get_chan_info(event->accept.chan, &info) ||
            info.peer_l2cap_mtu < 23 || event->accept.peer_sdu_size < 23) return BLE_HS_EINVAL;
        if (arm(event->accept.chan)) {
            phone_reset();
            return BLE_HS_ENOMEM;
        }
        peer_mtu = event->accept.peer_sdu_size;
        peer_mps = info.peer_l2cap_mtu;
        return 0;
    }
    case BLE_L2CAP_EVENT_COC_CONNECTED:
        if (event->connect.status || !verified(event->connect.conn_handle)) {
            phone_reset();
            break;
        }
        const struct ble_gap_upd_params busy = {
            .itvl_min = 12, .itvl_max = 12, .supervision_timeout = 600, .max_ce_len = 24,
        };
        (void)ble_gap_update_params(event->connect.conn_handle, &busy);
        (void)ble_gap_set_prefered_le_phy(event->connect.conn_handle, 2, 2, 0);
        channel = event->connect.chan;
        stalled = false;
        advance(VERIFIED, OPENED);
        break;
    case BLE_L2CAP_EVENT_COC_DATA_RECEIVED:
        if (channel == event->receive.chan) receive(event->receive.sdu_rx);
        else os_mbuf_free_chain(event->receive.sdu_rx);
        break;
    case BLE_L2CAP_EVENT_COC_TX_UNSTALLED:
        if (channel == event->tx_unstalled.chan) {
            if (event->tx_unstalled.status) phone_reset();
            stalled = false;
        }
        break;
    case BLE_L2CAP_EVENT_COC_DISCONNECTED:
        // NimBLE may hold the host lock during channel deletion.
        if (channel == event->disconnect.chan) {
            channel = NULL;
            if (!advance(OPENED, CLOSED)) advance(STREAM, CLOSED);
        }
        break;
    }
    return 0;
}

static void transmit(struct ble_npl_event *event)
{
    if (!channel || stalled || phase != STREAM || !ready_to_send) return;
    if (os_msys_count() - os_msys_num_free() >= CONFIG_BT_NIMBLE_MSYS_1_BLOCK_COUNT / 2) return;

    if (!secure(connection)) {
        phone_reset();
        return;
    }
    struct os_mbuf *tx = ble_hs_mbuf_from_flat(outgoing.bytes, outgoing.length);
    if (!tx) {
        phone_reset();
        return;
    }
    ready_to_send = false;
    // IDF 5.5.6 consumes on entry to coc_continue_tx, even on failure.
    // ESTALLED retains this SDU until TX_UNSTALLED. Never resubmit it.
    int rc = ble_l2cap_send(channel, tx);
    if (rc == BLE_HS_EBUSY || rc == BLE_HS_EBADDATA) os_mbuf_free_chain(tx);
    stalled = rc == BLE_HS_ESTALLED;
    if (rc && !stalled) phone_reset();
}

// IDF 5.5.6 caches the SC keypair across pairings, even after store clear.
void ble_sm_sc_init(void);

// Runs on the host after adv_stop and all previously queued TX and callbacks.
// ACL deletion frees deferred GAP/ATT events and CoC buffers before reuse.
static void drain(struct ble_npl_event *event)
{
    uint16_t handle = ble_hs_atomic_first_conn_handle();
    if (handle != BLE_HS_CONN_HANDLE_NONE) {
        if (handle != connection) terminate(handle);
        phase = WAIT_LINK;
        return;
    }
    if (ble_gap_adv_active() || channel || !reset_store()) {
        phase = BLOCKED;
        return;
    }
    ble_sm_sc_init();
    generation++;
    connection = BLE_HS_CONN_HANDLE_NONE;
    subscribed = false;
    ack = 0;
    comparison = 0;
    ready_to_send = false;
    xQueueReset(incoming);
    phase = OFF;
}

void ble_store_config_init(void);

#if VANA_DUAL_BLE
int phone_idle_status(void)
{
    int p = phase;
    if (p == BLOCKED) return -1;
    if (p == WAIT_LINK && ble_hs_atomic_first_conn_handle() == BLE_HS_CONN_HANDLE_NONE) resume_drain();
    return p != OFF || ble_gap_adv_active() || ble_gap_disc_active() ||
           ble_hs_atomic_first_conn_handle() != BLE_HS_CONN_HANDLE_NONE;
}

void phone_deconfigure(void)
{
    ble_npl_event_deinit(&pump);
    ble_npl_event_deinit(&barrier);
}
#endif

int phone_configure(void)
{
    static StaticQueue_t queue;
    static uint8_t storage[RX * sizeof(frame_t)];
    incoming = xQueueCreateStatic(RX, sizeof(frame_t), storage, &queue);
    if (!incoming) return -1;
    ble_npl_event_init(&pump, transmit, NULL);
    ble_npl_event_init(&barrier, drain, NULL);

    ble_hs_cfg.sm_io_cap = BLE_SM_IO_CAP_DISP_YES_NO;
    ble_hs_cfg.sm_bonding = 1;
    ble_hs_cfg.sm_mitm = 1;
    ble_hs_cfg.sm_sc = 1;
    ble_hs_cfg.sm_our_key_dist = BLE_SM_PAIR_KEY_DIST_ENC;
    ble_hs_cfg.sm_their_key_dist = BLE_SM_PAIR_KEY_DIST_ENC;
    ble_store_config_init();
    ble_svc_gap_init();
    ble_svc_gatt_init();
    return ble_svc_gap_device_name_set((const char *)name) ||
           ble_gatts_count_cfg(services) || ble_gatts_add_svcs(services) ||
           ble_l2cap_create_server(PSM, RX_MTU, coc, NULL);
}

int32_t board_phone_start(uint32_t value, uint64_t pair_by, uint64_t close_at, uint8_t *peer, size_t capacity,
                          uint32_t mode, const uint8_t *bond, size_t length)
{
    if (mode > RECONNECT || length != (mode == RECONNECT ? RECORD : 0) || (length && !bond)) return -1;
    if (length && (bond[0] > BLE_ADDR_RANDOM || bond[7] > 1 || !memcmp(bond, (uint8_t[7]){0}, 7))) return -1;
    if (!peer || capacity < 6 || pair_by <= now_ms() || close_at < pair_by) return -1;
    int p = phase;
    if (p == DRAINING || p == WAIT_LINK) {
        if (p == WAIT_LINK && ble_hs_atomic_first_conn_handle() == BLE_HS_CONN_HANDLE_NONE) resume_drain();
        return 1;
    }
    if (p == BLOCKED) return -2;
    if (p != OFF) return -1;
    int32_t status = ble_ready();
    if (status != 0) return status;
    if (ble_gap_disc_active()) return -1;

    static ble_addr_t previous;
    ble_addr_t address;
    const struct ble_hs_adv_fields adv = {
        .flags = BLE_HS_ADV_F_DISC_GEN | BLE_HS_ADV_F_BREDR_UNSUP,
        .uuids128 = &service, .num_uuids128 = 1,
    };
    const struct ble_hs_adv_fields response = {
        .name = name, .name_len = sizeof(name) - 1, .name_is_complete = 1,
    };
    const struct ble_gap_adv_params params = {
        .conn_mode = BLE_GAP_CONN_MODE_UND, .disc_mode = BLE_GAP_DISC_MODE_GEN,
    };
    if (mode == TEMPORARY) {
        if (ble_hs_id_gen_rnd(0, &address) || !memcmp(previous.val, address.val, sizeof(address.val))) return -1;
    } else {
        if (ble_hs_id_copy_addr(BLE_ADDR_PUBLIC, address.val, NULL)) return -1;
        address.val[5] |= 0xc0;
    }
    if (ble_hs_id_set_rnd(address.val) || ble_gap_adv_set_fields(&adv) ||
        ble_gap_adv_rsp_set_fields(&response)) return -1;
    uint64_t now = now_ms();
    if (pair_by <= now || pair_by - now > INT32_MAX) return -1;
    policy = mode;
    ble_hs_cfg.sm_their_key_dist = BLE_SM_PAIR_KEY_DIST_ENC | (mode == TEMPORARY ? 0 : BLE_SM_PAIR_KEY_DIST_ID);
    previous = address;
    pair_by_ms = pair_by;
    close_at_ms = close_at;
    revision = value;
    phase = PAIRABLE;
    if ((mode == RECONNECT && !restore_phone(bond)) ||
        ble_gap_adv_start(BLE_OWN_ADDR_RANDOM, NULL, (int32_t)(pair_by - now), &params,
                          gap, (void *)(uintptr_t)generation)) {
        board_phone_stop();
        return -1;
    }
    for (size_t i = 0; i < 6; i++) peer[i] = address.val[5 - i];
    return 0;
}

int32_t board_phone_next(uint8_t *out, size_t cap, uint16_t *mtu, uint16_t *mps)
{
    if ((cap && (!out || cap < FRAME)) || !mtu || !mps) return -1;
#if VANA_DUAL_BLE
    if (phase == OFF) return 0;
#endif
    if (advance(OPENED, STREAM)) {
        *mtu = peer_mtu;
        *mps = peer_mps;
        return -3;
    }
    int p = phase;
    if (p == OFF || p >= FAILED) return -1;
    if (p == LOST) return -2;
    if (p == CLOSED) {
        xQueueReset(incoming);
        ready_to_send = false;
        advance(CLOSED, VERIFIED);
        return -4;
    }
    if (p != STREAM) return 0;
    if (ready_to_send) ble_npl_eventq_put(nimble_port_get_dflt_eventq(), &pump);
    if (!cap) return 0;
    frame_t frame;
    if (xQueueReceive(incoming, &frame, 0) != pdTRUE) return 0;
    memcpy(out, frame.bytes, frame.length);
    return frame.length;
}

int32_t board_phone_send(const uint8_t *bytes, size_t length)
{
    if (!bytes || !length || length > FRAME) return -1;
    int p = phase;
    if (p == CLOSED || p == LOST) return 1;
    if (p != STREAM) return -1;
    if (ready_to_send) return 1;
    outgoing.length = length;
    memcpy(outgoing.bytes, bytes, length);
    ready_to_send = true;
    ble_npl_eventq_put(nimble_port_get_dflt_eventq(), &pump);
    return 0;
}

void board_phone_stop(void)
{
    int p = phase;
    do {
        if (p == OFF || p >= DRAINING) return;
    } while (!atomic_compare_exchange_weak(&phase, &p, DRAINING));

    int rc = ble_gap_adv_stop();
    if (rc && rc != BLE_HS_EALREADY) ble_hs_sched_reset(rc);
    uint16_t handle = connection;
    if (handle != BLE_HS_CONN_HANDLE_NONE) terminate(handle);
    ble_npl_eventq_put(nimble_port_get_dflt_eventq(), &barrier);
}
