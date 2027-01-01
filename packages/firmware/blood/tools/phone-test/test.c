#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>
#include "host.h"
#define VANA_DUAL_BLE 1
#include "phone.c"

static uint8_t pattern[256], out[256];
static uint16_t announced_mtu, announced_mps;

static void pump_host(void)
{
    if (!pending_count) return;
    struct ble_npl_event *event = pending[0];
    memmove(pending, pending + 1, --pending_count * sizeof(*pending));
    event->fn(event);
}

static int poll_app(void)
{
    int n = board_phone_next(out, sizeof(out), &announced_mtu, &announced_mps);
    if (n == -1 || n == -2) board_phone_stop();
    pump_host();
    return n;
}

static int start(void)
{
    uint8_t addr[6];
    int rc = board_phone_start(REVISION, PAIR_BY, CLOSE_AT, addr, sizeof(addr), TEMPORARY, NULL, 0);
    if (!rc) assert(!memcmp(addr, (uint8_t[]){0xc0, 5, 4, 3, 2, address_id}, 6));
    return rc;
}

static void advertise(void)
{
    assert(!phone_configure() && !advertising);
    assert(ble_hs_cfg.sm_io_cap == BLE_SM_IO_CAP_DISP_YES_NO);
    assert(ble_hs_cfg.sm_bonding && ble_hs_cfg.sm_mitm && ble_hs_cfg.sm_sc);
    ready = 1;
    assert(start() == 1 && !advertising);
    ready = 0;
    scanning = 1;
    assert(start() == -1 && !advertising);
    scanning = 0;
    assert(!start() && advertising && phone_active() && duration_ms == PAIR_BY);
    assert(start() == -1 && board_phone_passkey() == -1);
}

static void connected(void)
{
    acl = true;
    advertising = 0;
    on_gap(&(struct ble_gap_event){.type = BLE_GAP_EVENT_CONNECT, .connect.conn_handle = LINK}, gap_arg);
}

static void drop(void)
{
    acl = terminating = false;
    on_gap(&(struct ble_gap_event){.type = BLE_GAP_EVENT_DISCONNECT}, gap_arg);
}

static void prompt(uint32_t number)
{
    on_gap(&(struct ble_gap_event){
        .type = BLE_GAP_EVENT_PASSKEY_ACTION,
        .passkey = {.conn_handle = LINK, .params = {BLE_SM_IOACT_NUMCMP, number}},
    }, gap_arg);
}

static void encrypted(void)
{
    stored_keys = true;
    on_gap(&(struct ble_gap_event){.type = BLE_GAP_EVENT_ENC_CHANGE, .enc_change.conn_handle = LINK}, gap_arg);
}

static void subscribe(bool enable)
{
    on_gap(&(struct ble_gap_event){
        .type = BLE_GAP_EVENT_SUBSCRIBE,
        .subscribe = {.conn_handle = LINK, .attr_handle = REVISION_HANDLE, .cur_notify = enable},
    }, gap_arg);
}

enum { READ_PSM, READ_REVISION, ACK };
static int access_attr(int index, struct os_mbuf *value, int op)
{
    const struct ble_gatt_chr_def *attr = &attributes[index];
    struct ble_gatt_access_ctxt ctx = {.op = op, .om = value};
    return attr->access_cb(LINK, 0, &ctx, attr->arg);
}

static int accept_channel(int mtu)
{
    max_sdu = mtu;
    return on_coc(&(struct ble_l2cap_event){
        .type = BLE_L2CAP_EVENT_COC_ACCEPT,
        .accept = {.conn_handle = LINK, .chan = &link_channel, .peer_sdu_size = mtu},
    }, NULL);
}

static void open_channel(int mtu)
{
    assert(!accept_channel(mtu));
    on_coc(&(struct ble_l2cap_event){
        .type = BLE_L2CAP_EVENT_COC_CONNECTED,
        .connect = {.conn_handle = LINK, .chan = &link_channel},
    }, NULL);
    assert(poll_app() == -3 && announced_mtu == mtu && announced_mps == mps);
    assert(!poll_app() && accept_channel(mtu) != 0);
}

static void rx_bytes(const uint8_t *bytes, size_t size)
{
    assert(armed);
    struct os_mbuf *m = armed;
    armed = NULL;
    os_mbuf_append(m, bytes, size);
    on_coc(&(struct ble_l2cap_event){
        .type = BLE_L2CAP_EVENT_COC_DATA_RECEIVED,
        .receive = {.conn_handle = LINK, .chan = &link_channel, .sdu_rx = m},
    }, NULL);
}

static void rx(size_t size) { rx_bytes(pattern, size); }

static void close_channel(void)
{
    on_coc(&(struct ble_l2cap_event){
        .type = BLE_L2CAP_EVENT_COC_DISCONNECTED, .disconnect.chan = &link_channel,
    }, NULL);
    os_mbuf_free_chain(armed);
    os_mbuf_free_chain(held);
    armed = held = NULL;
}

static void select_action(uint8_t action)
{
    assert(!__wrap_ble_sm_sc_io_action(NULL, &action));
}

static int derive(const uint8_t *x)
{
    cached_keypair = true;
    uint8_t dummy[32] = {0};
    return __wrap_ble_sm_alg_gen_dhkey(x, dummy, dummy, dummy);
}

static const uint8_t normal_x[32];

static void check_key(void)
{
    struct os_mbuf value = {0};
    assert(accept_channel(512) == BLE_HS_EAUTHEN);
    assert(access_attr(READ_PSM, &value, 0) == BLE_ATT_ERR_INSUFFICIENT_AUTHEN);
    select_action(BLE_SM_IOACT_NUMCMP);
    select_action(BLE_SM_IOACT_NUMCMP);
    int before = derived;
    assert(!derive(normal_x) && derived == before + 1);
}

static void pending_number(void)
{
    connected();
    check_key();
    prompt(0);
    assert(board_phone_passkey() == 0 && injected == -1);
    assert(accept_channel(512) == BLE_HS_EAUTHEN);
}

static void confirm_number(void)
{
    assert(!board_phone_confirm(0) && injected == 1);
    assert(board_phone_passkey() == -1);
}

static void verify_link(void)
{
    confirm_number();
    encrypted();
    assert(!poll_app());
    struct os_mbuf value = {0};
    assert(!access_attr(READ_PSM, &value, 0));
    assert(value.size == 2 && !memcmp(value.bytes, "\x81\0", 2));
    value.size = 0;
    assert(!access_attr(READ_REVISION, &value, 0));
    assert(value.size == 4 && !memcmp(value.bytes, "\x44\x33\x22\x11", 4));

    uint32_t acked;
    subscribe(true);
    value.size = 3;
    assert(access_attr(ACK, &value, BLE_GATT_ACCESS_OP_WRITE_CHR) == BLE_ATT_ERR_INVALID_ATTR_VALUE_LEN);
    assert(board_phone_subscription(&acked) && acked == 0);
    value.size = 4;
    assert(!access_attr(ACK, &value, BLE_GATT_ACCESS_OP_WRITE_CHR));
    assert(board_phone_subscription(&acked) && acked == REVISION);
    assert(!notified && !board_phone_notify() && notified == 1);
    assert(accept_channel(22) == BLE_HS_EINVAL);
}

static void pair(void)
{
    pending_number();
    verify_link();
}

static void stream(void)
{
    pair();
    open_channel(512);
}

static void connect_after_stop(void)
{
    board_phone_stop();
    assert(!advertising);
    connected();
    assert(terminated == 1 && poll_app() == -1);
}

static void connect_failed(int handle)
{
    acl = handle == LINK;
    advertising = 0;
    on_gap(&(struct ble_gap_event){
        .type = BLE_GAP_EVENT_CONNECT, .connect = {.status = 5, .conn_handle = handle},
    }, gap_arg);
    assert(poll_app() == -1 && terminated == acl && phone_active() == acl);
}

static void advertising_expired(void)
{
    advertising = 0;
    on_gap(&(struct ble_gap_event){.type = BLE_GAP_EVENT_ADV_COMPLETE}, gap_arg);
    assert(poll_app() == -1);
}

static void wrong_action(int action)
{
    connected();
    select_action(action);
    assert(derive(normal_x) == BLE_HS_EAUTHEN && !derived && poll_app() == -1);
}

static void debug_key(void)
{
    // Bluetooth Core, Vol 3, Part H, 2.3.5.6.1, public debug X in SMP byte order.
    static const uint8_t debug_x[] = {
        0xe6, 0x9d, 0x35, 0x0e, 0x48, 0x01, 0x03, 0xcc, 0xdb, 0xfd, 0xf4, 0xac, 0x11, 0x91, 0xf4, 0xef,
        0xb9, 0xa5, 0xf9, 0xe9, 0xa7, 0x83, 0x2c, 0x5e, 0x2c, 0xbe, 0x97, 0xf2, 0xd2, 0x03, 0xb0, 0x20,
    };
    connected();
    select_action(BLE_SM_IOACT_NUMCMP);
    assert(derive(debug_x) == BLE_HS_EAUTHEN && !derived && poll_app() == -1);
}

static void early_encryption(void)
{
    connected();
    check_key();
    encrypted();
    assert(poll_app() == -1);
}

static void late_prompt(bool late_connect)
{
    if (!late_connect) connected();
    check_key();
    clock_ms = PAIR_BY;
    if (late_connect) {
        connected();
        assert(terminated == 1);
    }
    prompt(8);
    assert(board_phone_passkey() == -1 && poll_app() == -1);
}

static void late_confirmation(void)
{
    pending_number();
    clock_ms = PAIR_BY;
    assert(board_phone_confirm(0) == -1 && injected == -1 && terminated == 1);
}

static void mismatch(void)
{
    pending_number();
    assert(board_phone_confirm(1) == -1 && injected == 0 && terminated == 1);
}

static void second_prompt(void)
{
    pending_number();
    prompt(1);
    assert(board_phone_passkey() == -1 && board_phone_confirm(0) == -1 && injected == -1);
}

static void drop_during_prompt(void)
{
    pending_number();
    drop();
    assert(poll_app() == -2 && board_phone_confirm(0) == -1 && injected == -1);
}

static void second_confirmation(void)
{
    pending_number();
    confirm_number();
    assert(board_phone_confirm(0) == -1 && terminated);
}

static void insecure_link(int *field, int value)
{
    pending_number();
    confirm_number();
    *field = value;
    encrypted();
    assert(poll_app() == -1 && terminated && accept_channel(512) == BLE_HS_EAUTHEN);
}

static void repeat_pairing(void)
{
    pair();
    assert(on_gap(&(struct ble_gap_event){.type = BLE_GAP_EVENT_REPEAT_PAIRING}, gap_arg)
           == BLE_GAP_REPEAT_PAIRING_IGNORE);
    assert(poll_app() == -1);
}

static void second_key(void)
{
    pair();
    assert(derive(normal_x) == BLE_HS_EAUTHEN && derived == 1 && poll_app() == -1);
}

static void arm_failure(int error)
{
    pair();
    arm_rc = error;
    assert(accept_channel(512) == BLE_HS_ENOMEM && poll_app() == -1);
}

static void send_failure(int error)
{
    stream();
    tx_rc = error;
    assert(!board_phone_send(pattern, sizeof(pattern)));
    pump_host();
    assert(poll_app() == -1 && terminated && !sent_size);
}

static void rx_large(void)
{
    stream();
    uint8_t bytes[980];
    for (size_t i = 0; i < sizeof(bytes); i++) bytes[i] = i / 3;
    rx_bytes(bytes, sizeof(bytes));
    assert(armed);
    for (size_t i = 0; i < sizeof(bytes); i += sizeof(out)) {
        size_t n = sizeof(bytes) - i;
        if (n > sizeof(out)) n = sizeof(out);
        assert(poll_app() == (int)n && !memcmp(out, bytes + i, n));
    }
    assert(!poll_app());
}

static void rx_overflow(void)
{
    stream();
    for (int i = 0; i < 16; i++) rx(48);
    assert(armed);
    rx(48);
    assert(poll_app() == -1 && terminated);
}

static void empty_rx(void)
{
    stream();
    rx(0);
    assert(poll_app() == -1);
}

static void insecure_rx(void)
{
    stream();
    security.sec_state.authenticated = 0;
    rx(1);
    assert(poll_app() == -1 && terminated);
}

static void busy_tx(void)
{
    stream();
    pressure = 8;
    assert(!board_phone_send(pattern, 256));
    pump_host();
    assert(board_phone_send(pattern, 1) == 1 && !terminated && !sent_size);
    assert(board_phone_send(pattern, 257) == -1);
}

static void expired_tx(void)
{
    stream();
    assert(!board_phone_send(pattern, 256));
    clock_ms = CLOSE_AT;
    pump_host();
    struct os_mbuf value = {0};
    assert(!sent_size && access_attr(READ_PSM, &value, 0) == BLE_ATT_ERR_INSUFFICIENT_AUTHEN);
    assert(poll_app() == -1);
}

static void reset_during_stream(void)
{
    stream();
    phone_reset();
    assert(poll_app() == -1 && terminated);
}

static void stop_with_pending_io(void)
{
    stream();
    assert(!board_phone_send(pattern, 1));
    board_phone_stop();
    rx(2);
    pump_host();
    assert(!sent_size && poll_app() == -1);
}

static void reopen_with_pending_io(void)
{
    stream();
    rx(256);
    assert(!board_phone_send(pattern, 256));
    close_channel();
    assert(poll_app() == -4);
    open_channel(512);
    assert(!poll_app() && !sent_size);
}

static void send_after_close(bool link_lost)
{
    stream();
    close_channel();
    if (link_lost) drop();
    assert(board_phone_send(pattern, 1) == 1);
    assert(poll_app() == (link_lost ? -2 : -4));
    if (!link_lost) {
        open_channel(512);
        assert(!sent_size);
    }
}

static void drop_after_close(void)
{
    stream();
    tx_rc = BLE_HS_ESTALLED;
    assert(!board_phone_send(pattern, 1));
    pump_host();
    assert(held && !board_phone_send(pattern, 2));
    close_channel();
    drop();
    assert(poll_app() == -2 && sent_size == 1);
}

static void notify_after(void (*change)(void))
{
    pair();
    change();
    uint32_t acked;
    assert(!board_phone_subscription(&acked) && board_phone_notify() == 1 && notified == 1);
}

static void open_stream(void) { open_channel(512); }
static void unsubscribe(void) { subscribe(false); }

static void drop_during_notify(void)
{
    pair();
    notify_rc = BLE_HS_ENOTCONN;
    assert(board_phone_notify() == 1 && notified == 2);
}

static void small_mps(int size)
{
    pair();
    mps = size;
    if (size < 23) {
        assert(accept_channel(512) == BLE_HS_EINVAL);
        return;
    }
    open_channel(512);
    max_sdu = 21;
    for (size_t offset = 0; offset < sizeof(pattern); offset += max_sdu) {
        size_t left = sizeof(pattern) - offset;
        assert(!board_phone_send(pattern + offset, left < max_sdu ? left : max_sdu));
        pump_host();
    }
    assert(sent_size == sizeof(pattern) && !memcmp(pattern, sent, sent_size));
}

static void transfer(size_t mtu)
{
    open_channel(mtu);
    rx(1);
    rx(48);
    rx(256);
    assert(poll_app() == 1 && out[0] == pattern[0]);
    assert(poll_app() == 48 && !memcmp(pattern, out, 48));
    assert(poll_app() == 256 && !memcmp(pattern, out, 256));

    size_t piece = mtu > sizeof(pattern) ? sizeof(pattern) : mtu;
    pressure = 8;
    uint8_t first[256] = {0};
    assert(!board_phone_send(first, piece));
    memset(first, 0xff, piece);
    pump_host();
    assert(board_phone_send(pattern, piece) == 1 && !poll_app() && !sent_size);
    pressure = 0;
    tx_rc = BLE_HS_ESTALLED;
    assert(!poll_app() && held && sent_size == piece && !memcmp(sent, (uint8_t[256]){0}, piece));
    assert(!board_phone_send(pattern, piece));
    assert(!poll_app() && sent_size == piece);
    assert(board_phone_send(pattern, piece) == 1);

    os_mbuf_free_chain(held);
    held = NULL;
    tx_rc = 0;
    on_coc(&(struct ble_l2cap_event){
        .type = BLE_L2CAP_EVENT_COC_TX_UNSTALLED, .tx_unstalled.chan = &link_channel,
    }, NULL);
    assert(!poll_app() && sent_size == 2 * piece);
    for (int i = 2; i < 128; i++) {
        assert(!board_phone_send(pattern, piece));
        pump_host();
    }
    assert(sent_size == 128 * piece);
    for (int i = 1; i < 128; i++) assert(!memcmp(sent + i * piece, pattern, piece));

    close_channel();
    assert(poll_app() == -4);
    drop();
    assert(poll_app() == -2);
}

static void delayed_connect(void)
{
    check_key();
    connected();
    prompt(0);
    verify_link();
    transfer(512);
}

static void round_trip(size_t mtu)
{
    pair();
    transfer(mtu);
}

static void successive_sessions(void)
{
    stream();
    void *old = gap_arg;
    rx(256);
    tx_rc = BLE_HS_ESTALLED;
    assert(!board_phone_send(pattern, 1));
    pump_host();
    assert(held && !board_phone_send(pattern, 2));
    board_phone_stop();
    assert(start() == 1 && !advertising && phone_active());
    pump_host(); // Queued TX precedes the stop barrier.
    assert(sent_size == 1 && start() == 1);
    pump_host();
    assert(start() == 1 && terminating && stored_keys);
    rx(3);
    close_channel();
    drop();
    assert(start() == 1 && !advertising);
    pump_host();
    assert(!phone_active() && !stored_keys && !cached_keypair && !allocated);

    clock_ms = CLOSE_AT + 5;
    uint8_t addr[6];
    assert(start() == -1 && !advertising);
    assert(!board_phone_start(42, clock_ms + 100, clock_ms + 200, addr, sizeof(addr), TEMPORARY, NULL, 0));
    assert(addr[5] == 2 && duration_ms == 100 && advertising && gap_arg != old);
    connected();
    check_key();
    on_gap(&(struct ble_gap_event){
        .type = BLE_GAP_EVENT_PASSKEY_ACTION,
        .passkey = {.conn_handle = LINK, .params = {BLE_SM_IOACT_NUMCMP, 0}},
    }, old);
    assert(board_phone_passkey() == -1);
    prompt(765432);
    assert(board_phone_passkey() == 765432);
    assert(accept_channel(512) == BLE_HS_EAUTHEN);
    assert(!board_phone_confirm(765432));
    on_gap(&(struct ble_gap_event){.type = BLE_GAP_EVENT_ENC_CHANGE, .enc_change.conn_handle = LINK}, old);
    assert(accept_channel(512) == BLE_HS_EAUTHEN);
    encrypted();
    on_gap(&(struct ble_gap_event){.type = BLE_GAP_EVENT_DISCONNECT}, old);
    on_gap(&(struct ble_gap_event){.type = BLE_GAP_EVENT_ADV_COMPLETE}, old);
    on_gap(&(struct ble_gap_event){.type = BLE_GAP_EVENT_TERM_FAILURE}, old);
    on_gap(&(struct ble_gap_event){
        .type = BLE_GAP_EVENT_SUBSCRIBE,
        .subscribe = {.conn_handle = LINK, .attr_handle = REVISION_HANDLE, .cur_notify = 1},
    }, old);
    uint32_t acked;
    assert(!board_phone_subscription(&acked) && board_phone_notify() == 1);
    subscribe(true);
    assert(board_phone_subscription(&acked) && !acked);
    struct os_mbuf value = {0};
    assert(!access_attr(READ_REVISION, &value, 0));
    assert(value.size == 4 && !memcmp(value.bytes, "\x2a\0\0\0", 4));
    mps = 23;
    open_channel(23);
    assert(!poll_app() && sent_size == 1);
    tx_rc = 0;
    assert(!board_phone_send(pattern, 4));
    rx(5);
    assert(poll_app() == 5 && sent_size == 5 && !memcmp(sent + 1, pattern, 4));
    clock_ms += 200;
    assert(access_attr(READ_PSM, &value, 0) == BLE_ATT_ERR_INSUFFICIENT_AUTHEN);
}

static void deferred_acl(bool failed)
{
    advertising = 0;
    acl = true;
    check_key();
    board_phone_stop();
    assert(start() == 1);
    pump_host();
    assert(terminating && start() == 1 && !advertising);
    assert(phone_idle_status() == 1);
    if (failed) {
        // NimBLE reports failure before deleting this ACL, without DISCONNECT.
        on_gap(&(struct ble_gap_event){
            .type = BLE_GAP_EVENT_CONNECT, .connect = {.status = 5, .conn_handle = LINK},
        }, gap_arg);
        acl = terminating = false;
    } else {
        connected();
        prompt(123456);
        assert(board_phone_passkey() == -1 && start() == 1);
        drop();
    }
    pump_host();
    assert(!phone_active() && !advertising && !start());
    connected();
    encrypted(); // A restored link without a fresh comparison must fail.
    assert(poll_app() == -1 && terminating);
}

static void clear_failed(void)
{
    pair();
    clear_error = BLE_HS_EBUSY;
    drop();
    assert(poll_app() == -2 && stored_keys);
    assert(start() == -2 && !advertising);
    board_phone_stop();
    assert(start() == -2 && !advertising);
    assert(phone_idle_status() == -1);
}

static void release_host(void)
{
    pair();
    board_phone_stop();
    assert(phone_idle_status() == 1 && stored_keys);
    pump_host();
    assert(phone_idle_status() == 1 && terminating);
    drop();
    assert(phone_idle_status() == 1);
    pump_host();
    assert(!phone_idle_status() && !stored_keys && !cached_keypair);
    phone_deconfigure();
    on_coc = NULL; // esp_nimble_deinit releases the CoC server.
    assert(!poll_app());
    board_phone_stop();
    advertise();
}

static void restart_advertising(void)
{
    for (int i = 0; i < 32; i++) {
        board_phone_stop();
        assert(start() == 1 && !advertising);
        board_phone_stop();
        pump_host();
        assert(!advertising && !phone_active());
        assert(!start() && advertising);
    }
    board_phone_stop();
    pump_host();
    address_id--; // Simulate the controller returning the last address again.
    assert(start() == -1 && !advertising);
    advertise_error = BLE_HS_EBUSY;
    assert(start() == -1 && !advertising);
    advertise_error = 0;
    assert(start() == 1);
    pump_host();
    assert(!start() && advertising);
}

static void close_session(void)
{
    board_phone_stop();
    if (acl) drop();
    while (pending_count) pump_host();
    assert(!phone_active() && !stored_keys && !restored);
}

static int open_saved(int mode, const uint8_t *keys, size_t length)
{
    uint8_t address[6];
    int rc = board_phone_start(REVISION, PAIR_BY, CLOSE_AT, address, sizeof(address), mode, keys, length);
    if (!rc) {
        assert(!memcmp(address, (uint8_t[]){0xc0, 5, 4, 3, 2, 1}, 6));
        assert(ble_hs_cfg.sm_their_key_dist & BLE_SM_PAIR_KEY_DIST_ID);
    }
    return rc;
}

static void enroll(uint8_t *keys, bool irk)
{
    close_session();
    assert(!open_saved(ENROLL, NULL, 0));
    pending_number();
    assert(!board_phone_bond(keys, RECORD));
    ram = (struct ble_store_value_sec){.peer_addr = {.val = {11,12,13,14,15,0xc0}, .type = BLE_ADDR_RANDOM},
        .sc = 1, .authenticated = 1, .ltk_present = 1, .key_size = 16, .irk_present = irk};
    security.peer_id_addr = ram.peer_addr;
    memset(ram.irk, 0x55, 16);
    memset(ram.ltk, 0x77, 16);
    verify_link();
    assert(board_phone_bond(keys, RECORD - 1) == -1);
    assert(board_phone_bond(keys, RECORD) == 2);
    assert(keys[0] == BLE_ADDR_RANDOM && !memcmp(keys + 1, ram.peer_addr.val, 6));
    assert(keys[7] == irk);
    for (int i = 0; i < 16; ++i) {
        assert(keys[8 + i] == (irk ? 0x55 : 0));
        assert(keys[24 + i] == 0x77);
    }
}

static void reconnect(bool irk)
{
    uint8_t keys[RECORD];
    enroll(keys, irk);
    close_session();
    assert(!open_saved(RECONNECT, keys, RECORD));
    assert(restored && ram.irk_present == irk && !memcmp(ram.ltk, keys + 24, 16));
    connected();
    assert(accept_channel(512) == BLE_HS_EAUTHEN);
    assert(board_phone_bond(keys, RECORD) == 0);
    encrypted();
    assert(board_phone_bond(keys, RECORD) == 1 && board_phone_passkey() == -1);
    encrypted();
    assert(board_phone_bond(keys, RECORD) == 1);
    open_channel(512);
    encrypted();
    assert(poll_app() == 0);
    security.sec_state.key_size = 15;
    encrypted();
    assert(poll_app() == -1);
}

static void reject_wildcard(void)
{
    uint8_t keys[RECORD];
    enroll(keys, false);
    ram.peer_addr = security.peer_id_addr = *BLE_ADDR_ANY;
    assert(board_phone_bond(keys, RECORD) < 0);
    close_session();
    memset(keys, 0, 7);
    assert(open_saved(RECONNECT, keys, RECORD) == -1 && !advertising);
    assert(!open_saved(ENROLL, NULL, 0));
}

static void reject_record(void)
{
    uint8_t keys[RECORD];
    enroll(keys, true);
    ram.authenticated = 0;
    assert(board_phone_bond(keys, RECORD) < 0);
    ram.authenticated = 1;
    ram.sc = 0;
    assert(board_phone_bond(keys, RECORD) < 0);
    ram.sc = 1;
    ram.key_size = 15;
    assert(board_phone_bond(keys, RECORD) < 0);
    ram.key_size = 16;
    ram.ltk_present = 0;
    assert(board_phone_bond(keys, RECORD) < 0);
    close_session();
    assert(open_saved(RECONNECT, keys, RECORD - 1) == -1);
    assert(open_saved(ENROLL, keys, RECORD) == -1);
    keys[0] = 3;
    assert(open_saved(RECONNECT, keys, RECORD) == -1);
    keys[0] = BLE_ADDR_RANDOM;
    keys[7] = 2;
    assert(open_saved(RECONNECT, keys, RECORD) == -1);
    keys[7] = 1;
    refuse_store = true;
    assert(open_saved(RECONNECT, keys, RECORD) == -1 && !advertising);
}

static void reject_return(bool pair)
{
    uint8_t keys[RECORD];
    enroll(keys, true);
    close_session();
    assert(!open_saved(RECONNECT, keys, RECORD));
    connected();
    if (pair) select_action(BLE_SM_IOACT_NUMCMP);
    else security.peer_id_addr.val[0]++;
    encrypted();
    assert(accept_channel(512) == BLE_HS_EAUTHEN && board_phone_passkey() == -1);
    assert(poll_app() == -1);
}

static void temporary_keys_stay_private(void)
{
    uint8_t keys[RECORD] = {0};
    pending_number();
    verify_link();
    assert(!board_phone_bond(keys, RECORD));
    assert(!(ble_hs_cfg.sm_their_key_dist & BLE_SM_PAIR_KEY_DIST_ID));
}

static int passed;
static bool boot(const char *scenario)
{
    pid_t pid = fork();
    assert(pid >= 0);
    if (!pid) {
        advertise();
        return true;
    }
    int status;
    assert(waitpid(pid, &status, 0) == pid);
    if (status) {
        fprintf(stderr, "phone test failed: %s\n", scenario);
        exit(1);
    }
    passed++;
    return false;
}

static void shutdown_boot(void)
{
    board_phone_stop();
    board_phone_stop();
    close_channel();
    if (acl) drop();
    while (pending_count) pump_host();
    assert(!allocated && !advertising && !resets && !phone_active());
    if (!clear_error) {
        assert(!stored_keys && !cached_keypair);
        uint8_t addr[6];
        assert(!board_phone_start(REVISION, clock_ms + PAIR_BY, clock_ms + CLOSE_AT, addr, sizeof(addr), TEMPORARY, NULL, 0));
        board_phone_stop();
        pump_host();
        assert(!advertising && !phone_active());
    }
    exit(0);
}

#define RUN(scenario) do { if (boot(#scenario)) { scenario; shutdown_boot(); } } while (0)

int main(void)
{
    for (size_t i = 0; i < sizeof(pattern); i++) pattern[i] = i ^ 99;
    RUN(temporary_keys_stay_private());
    RUN(reconnect(false));
    RUN(reconnect(true));
    RUN(reject_record());
    RUN(reject_wildcard());
    RUN(reject_return(true));
    RUN(reject_return(false));
    RUN(connect_after_stop());
    RUN(connect_failed(LINK));
    RUN(connect_failed(13));
    RUN(advertising_expired());
    RUN(delayed_connect());
    RUN(wrong_action(BLE_SM_IOACT_NONE));
    RUN(wrong_action(BLE_SM_IOACT_INPUT));
    RUN(debug_key());
    RUN(early_encryption());
    RUN(late_prompt(true));
    RUN(late_prompt(false));
    RUN(late_confirmation());
    RUN(mismatch());
    RUN(second_prompt());
    RUN(drop_during_prompt());
    RUN(second_confirmation());
    RUN(insecure_link(&security.sec_state.key_size, 15));
    RUN(insecure_link(&security.sec_state.bonded, 0));
    RUN(insecure_link(&security.sec_state.authenticated, 0));
    RUN(insecure_link(&security.sec_state.encrypted, 0));
    RUN(repeat_pairing());
    RUN(second_key());

    RUN(arm_failure(BLE_HS_EBUSY));
    RUN(arm_failure(BLE_HS_ENOENT));
    RUN(send_failure(BLE_HS_EBUSY));
    RUN(send_failure(BLE_HS_EBADDATA));
    RUN(send_failure(BLE_HS_ENOMEM));
    RUN(rx_large());
    RUN(rx_overflow());
    RUN(empty_rx());
    RUN(insecure_rx());
    RUN(busy_tx());
    RUN(expired_tx());
    RUN(reset_during_stream());
    RUN(stop_with_pending_io());
    RUN(reopen_with_pending_io());
    RUN(send_after_close(false));
    RUN(send_after_close(true));
    RUN(drop_after_close());
    RUN(notify_after(open_stream));
    RUN(notify_after(drop));
    RUN(notify_after(unsubscribe));
    RUN(drop_during_notify());
    RUN(small_mps(22));
    RUN(small_mps(23));
    RUN(round_trip(23));
    RUN(round_trip(48));
    RUN(round_trip(512));
    RUN(successive_sessions());
    RUN(deferred_acl(false));
    RUN(deferred_acl(true));
    RUN(clear_failed());
    RUN(release_host());
    RUN(restart_advertising());
    printf("phone: %d host cases passed (ASan + UBSan)\n", passed);
}
