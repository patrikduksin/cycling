#include <stdio.h>
#include "host.h"
#include "sensor.c"
#include "sensor_host.c"

static uint32_t generation, fields[5];
static uint8_t address[6], data[60];
static const struct ble_gatt_error ok = {0}, done = {BLE_HS_EDONE}, error = {1};

static int next(void)
{
    int kind = board_sensor_next(fields, 5, address, sizeof(address), data, sizeof(data));
    if (kind) assert(fields[0] == generation);
    return kind;
}

static void dispatch(void)
{
    struct ble_npl_event *event = queued;
    assert(event);
    queued = NULL;
    event->fn(event);
}

static void issue(int op, uint32_t a, uint32_t b)
{
    if (op == DISCOVER) generation++;
    assert(board_sensor_request(generation, op, a, b, address, op == CONNECT ? 6 : 0) == 0);
    assert(sensor_active() && !next());
    assert(board_sensor_request(generation, CLOSE, 0, 0, NULL, 0) == -1);
    if (op == CONNECT) memset(address, 0, sizeof(address));
    dispatch();
}

static void emit(struct ble_gap_event event)
{
    assert(listener.fn && listener.fn(&event, listener.arg) == 0);
}

static void expect_end(void)
{
    assert(sensor_active() && next() == CLOSED);
    assert(!sensor_active() && !next() && !queued && !scanning);
    cancelled = terminated = 0;
}

static void scan_expired(void)
{
    issue(DISCOVER, 5000, 0);
    assert(board_sensor_request(generation + 1, CLOSE, 0, 0, NULL, 0) == -1);
    assert(board_sensor_request(generation + 1, DISCOVER, 5000, 0, NULL, 0) == -1);
    uint8_t ad[32] = {0};
    emit((struct ble_gap_event){.type = BLE_GAP_EVENT_DISC, .disc = {target, sizeof(ad), ad}});
    assert(next() == DROPPED && fields[1] == 1);
    scanning = 0;
    emit((struct ble_gap_event){.type = BLE_GAP_EVENT_DISC_COMPLETE});
    expect_end();
}

static void start_connect(void)
{
    issue(DISCOVER, 5000, 0);
    uint8_t ad[31] = {3, 3, 0x0d, 0x18, [30] = 77};
    emit((struct ble_gap_event){.type = BLE_GAP_EVENT_DISC, .disc = {target, sizeof(ad), ad}});
    ad[30] = 0;
    assert(next() == AD && fields[1] == 1 && fields[2] == 31);
    assert(!memcmp(address, target.val, 6) && data[2] == 0x0d && data[30] == 77);
    assert(board_sensor_request(generation, CONNECT, 1, 0, address, 5) == -1);
    issue(CONNECT, 1, 0);
}

static void find_service(void)
{
    start_connect();
    emit((struct ble_gap_event){.type = BLE_GAP_EVENT_CONNECT, .connect = {0, LINK}});
    assert(next() == CONNECTED);
    on_service = NULL;
    issue(SERVICE, 0x180d, 0);
    assert(on_service && !next());
}

static void subscribe(void)
{
    find_service();
    void *arg = listener.arg;
    on_service(LINK, &ok, &(struct ble_gatt_svc){5, 12}, arg);
    on_service(LINK, &done, NULL, arg);
    assert(next() == SERVICE_FOUND && fields[1] == 5 && fields[2] == 12);
    assert(next() == SERVICES_DONE);

    issue(CHARACTERISTICS, 5, 12);
    on_chr(LINK, &ok, &(struct ble_gatt_chr){6, 7, {0x2a37}, 16}, arg);
    on_chr(LINK, &ok, &(struct ble_gatt_chr){10, 11, {0x2a38}, 2}, arg);
    on_chr(LINK, &done, NULL, arg);
    assert(next() == CHAR_FOUND && fields[1] == 6 && fields[2] == 7 && fields[3] == 0x2a37 && fields[4] == 16);
    assert(next() == CHAR_FOUND && fields[1] == 10 && fields[2] == 11);
    assert(next() == CHARS_DONE);

    issue(DESCRIPTORS, 7, 9);
    on_dsc(LINK, &ok, 7, &(struct ble_gatt_dsc){8, {0x2902}}, arg);
    on_dsc(LINK, &done, 7, NULL, arg);
    assert(next() == DESC_FOUND && fields[1] == 8 && fields[2] == 0x2902);
    assert(next() == DESCS_DONE);

    issue(SUBSCRIBE, 8, 0);
    assert(!next());
    on_write(LINK, &ok, NULL, arg);
    assert(next() == SUBSCRIBED);
}

static void stream(void)
{
    subscribe();
    struct os_mbuf packet = {60, {0, 143, [59] = 99}};
    struct ble_gap_event rx = {.type = BLE_GAP_EVENT_NOTIFY_RX, .notify_rx = {LINK, 7, &packet, true}};
    emit(rx);
    rx.notify_rx.indication = false;
    rx.notify_rx.conn_handle++;
    emit(rx);
    assert(!next());
    rx.notify_rx.conn_handle = LINK;
    emit(rx);
    packet.bytes[59] = 0;
    assert(!board_sensor_next(fields, 5, address, 6, data, 59));
    assert(next() == NOTIFICATION && fields[1] == 7 && fields[2] == 64 && fields[3] == 60);
    assert(data[1] == 143 && data[59] == 99);
    packet.length = 61;
    emit(rx);
    assert(next() == DROPPED && fields[1] == 1 && !next());

    packet.length = 2;
    for (int i = 0; i < 18; i++) emit(rx);
    assert(next() == DROPPED && fields[1] == 2);
    emit(rx);
    emit((struct ble_gap_event){.type = BLE_GAP_EVENT_DISCONNECT});
    emit(rx);
    expect_end();
}

static void optional_reads(void)
{
    subscribe();
    void *arg = listener.arg;
    issue(FIRST_SERVICE, 0x180f, 0);
    assert(on_service(LINK, &ok, &(struct ble_gatt_svc){13, 16}, arg) != 0);
    assert(next() == SERVICE_FOUND && fields[1] == 13 && fields[2] == 16);
    issue(FIRST_CHARACTERISTIC, 13 | (16 << 16), 0x2a19);
    assert(on_chr(LINK, &ok, &(struct ble_gatt_chr){14, 15, {0x2a19}, 2}, arg) != 0);
    assert(next() == CHAR_FOUND && fields[1] == 14 && fields[2] == 15 && fields[3] == 0x2a19 && fields[4] == 2);

    issue(READ_VALUE, 15, 0);
    struct os_mbuf battery = {1, {17}}, packet = {2, {0, 143}};
    struct ble_gatt_attr attr = {15, 0, &battery};
    for (int i = 0; i < DEPTH; i++) {
        emit((struct ble_gap_event){.type = BLE_GAP_EVENT_NOTIFY_RX, .notify_rx = {LINK, 7, &packet, false}});
    }
    on_read(LINK, &ok, &attr, arg);
    assert(attr.om == &battery);
    battery.bytes[0] = 0;
    assert(next() == READ_RESULT && fields[1] == 15 && fields[2] == 1 && data[0] == 17);
    for (int i = 0; i < DEPTH; i++) assert(next() == NOTIFICATION && data[1] == 143);
    assert(!next());

    issue(READ_VALUE, 15, 0);
    battery.length = 61;
    on_read(LINK, &ok, &attr, arg);
    assert(next() == OPTIONAL_FAILED && !next());
    issue(READ_VALUE, 15, 0);
    on_read(LINK, &error, NULL, arg);
    assert(next() == OPTIONAL_FAILED && !next());
    read_rc = 1;
    issue(READ_VALUE, 15, 0);
    assert(next() == OPTIONAL_FAILED && !next());
    read_rc = 0;

    issue(READ_VALUE, 15, 0);
    battery.length = 1;
    on_read(LINK, &ok, &attr, arg);
    emit((struct ble_gap_event){.type = BLE_GAP_EVENT_DISCONNECT});
    expect_end();
    subscribe();
    on_read(LINK, &ok, &attr, arg);
    assert(!next());
    issue(FIRST_SERVICE, 0x180f, 0);
    on_service(LINK, &done, NULL, listener.arg);
    assert(next() == OPTIONAL_FAILED && !next());
    emit((struct ble_gap_event){.type = BLE_GAP_EVENT_DISCONNECT});
    expect_end();
}

static void close_connect(void)
{
    start_connect();
    issue(CLOSE, 0, 0);
    assert(cancelled == 1 && !next());
    emit((struct ble_gap_event){.type = BLE_GAP_EVENT_CONNECT, .connect.status = 1});
    expect_end();

    start_connect();
    issue(CLOSE, 0, 0);
    assert(cancelled == 1 && !next());
    emit((struct ble_gap_event){.type = BLE_GAP_EVENT_CONNECT, .connect = {0, LINK}});
    issue(CLOSE, 0, 0);
    assert(terminated == 1);
    emit((struct ble_gap_event){.type = BLE_GAP_EVENT_DISCONNECT});
    expect_end();

    start_connect();
    assert(board_sensor_request(generation, CLOSE, 0, 0, NULL, 0) == 0);
    emit((struct ble_gap_event){.type = BLE_GAP_EVENT_CONNECT, .connect = {0, LINK}});
    assert(!next());
    dispatch();
    assert(!cancelled && terminated == 1);
    emit((struct ble_gap_event){.type = BLE_GAP_EVENT_DISCONNECT});
    expect_end();
}

static void failure_paths(void)
{
    connect_rc = 1;
    start_connect();
    assert(next() == FAILED);
    connect_rc = 0;
    issue(CLOSE, 0, 0);
    expect_end();

    find_service();
    on_service(LINK, &done, NULL, listener.arg);
    assert(next() == SERVICES_DONE && !next());
    issue(CLOSE, 0, 0);
    assert(terminated == 1 && !next());
    emit((struct ble_gap_event){.type = BLE_GAP_EVENT_DISCONNECT});
    expect_end();

    find_service();
    on_service(LINK, &error, NULL, listener.arg);
    assert(next() == FAILED);
    emit((struct ble_gap_event){.type = BLE_GAP_EVENT_DISCONNECT});
    expect_end();
}

static void reset_during_close(void)
{
    find_service();
    listener_t old = listener;
    assert(board_sensor_request(generation, CLOSE, 0, 0, NULL, 0) == 0);
    sensor_reset();
    assert(!next());
    dispatch();
    assert(!terminated);
    expect_end();

    issue(DISCOVER, 5000, 0);
    old.fn(&(struct ble_gap_event){.type = BLE_GAP_EVENT_DISCONNECT}, old.arg);
    on_service(LINK, &done, NULL, old.arg);
    assert(!next() && sensor_active());
    issue(CLOSE, 0, 0);
    expect_end();
}

static void release_host(void)
{
    issue(DISCOVER, 5000, 0);
    assert(vana_sensor_busy());
    issue(CLOSE, 0, 0);
    assert(vana_sensor_busy());
    expect_end();
    initiating = true;
    assert(vana_sensor_busy());
    initiating = false;
    acl = true;
    assert(vana_sensor_busy());
    acl = false;
    assert(!vana_sensor_busy() && !vana_sensor_stop());
    assert(board_sensor_request(1, DISCOVER, 5000, 0, NULL, 0) == -1);
    extra_event = true;
    assert(vana_sensor_deinit() == -1);
    extra_event = false;
    assert(!vana_sensor_deinit() && !next());
    assert(board_sensor_request(1, DISCOVER, 5000, 0, NULL, 0) == -1);
    assert(!vana_sensor_init());
    ble_hs_cfg.sync_cb();
    assert(!vana_sensor_ready());
    ble_hs_cfg.reset_cb(1);
    ble_hs_cfg.sync_cb();
    assert(vana_sensor_ready() == -1 && vana_sensor_stop() == -1);
}

int main(void)
{
    assert(!next() && board_sensor_request(1, DISCOVER, 5000, 0, NULL, 0) == -1);
    assert(!vana_sensor_init());
    assert(board_sensor_request(1, DISCOVER, 5000, 0, NULL, 0) == 1);
    ble_hs_cfg.sync_cb();
    scanning = 1;
    assert(board_sensor_request(1, DISCOVER, 5000, 0, NULL, 0) == -1);
    scanning = 0;
    assert(!sensor_active() && !queued);
    scan_expired();
    stream();
    optional_reads();
    close_connect();
    failure_paths();
    reset_during_close();
    release_host();
    puts("C606 sensor callbacks passed");
}
