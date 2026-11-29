#!/usr/bin/python3
"""Check from a Linux host that the C606's phone link refuses what is not bonded.

The device pairs only by LE Secure Connections Numeric Comparison while its
pairing window is open (no bond, or the Phone page shows its code), and
serves the sync characteristics (PSM 0002, revision 0003, ack 0004) and the
L2CAP PSM only over an encrypted, authenticated link. Each step prints one
JSON line:

    cycling ble-security refused    # unencrypted ATT reads/writes and L2CAP open are refused
    cycling ble-security pair       # pair through BlueZ; the agent confirms and prints the digits
    cycling ble-security served     # the same ATT and L2CAP operations succeed encrypted
    cycling ble-security notified   # encrypted, writing nothing, the revision is notified
    cycling ble-security pair --forget-first   # window closed: a new pairing is refused

`refused` talks raw ATT on a fixed-channel socket, so bluetoothd's GATT client
cannot raise the link's security on its own; run it while BlueZ holds no bond
for the device, or the kernel would encrypt with the stored key. Each report
carries the link's key size: 0 means unencrypted. `served` reads the revision's
CCCD before it subscribes. `notified` writes no CCCD and no ack and waits for
the device's next reminder of the unacknowledged revision, so after a reboot
it shows the bonded host hears the revision with no client action.
"""

import argparse
import json
import struct
import sys
import time

from cycling_devtools.connectivity.bluez import (
    BT_SECURITY,
    PSM,
    SOL_BLUETOOTH,
    SYNC_SERVICE,
    Agent,
    bluez,
    device_path,
    discover,
    l2_socket,
    leave,
)

ATT_CID = 4
CHARACTERISTICS = {'0002': 'psm', '0003': 'revision', '0004': 'ack'}
REMINDER_WAIT = 45
ATT_ERRORS = {0x05: 'insufficient_authentication', 0x0F: 'insufficient_encryption', 0x02: 'read_not_permitted'}


def key_size(sock):
    """The link's encryption key size; 0 while it is unencrypted."""
    _level, size = struct.unpack('BB', sock.getsockopt(SOL_BLUETOOTH, BT_SECURITY, 2))
    return size


class Att:
    def __init__(self, sock):
        self.sock = sock
        self.notified = []

    def request(self, pdu, reply):
        self.sock.send(pdu)
        while True:
            answer = self.sock.recv(512)
            if answer[0] == 0x1B:
                self.notified.append(answer)
                continue
            if answer[0] == 0x01:
                code = answer[4]
                return None, ATT_ERRORS.get(code, f'att_error_{code:#04x}')
            if answer[0] == reply:
                return answer[1:], None

    def characteristics(self):
        """{'psm'|'revision'|'ack': value handle} from the characteristic declarations, which need no security."""
        found, start = {}, 1
        while start <= 0xFFFF:
            body, error = self.request(struct.pack('<BHHH', 0x08, start, 0xFFFF, 0x2803), 0x09)
            if error:
                break
            size, data = body[0], body[1:]
            for at in range(0, len(data), size):
                entry = data[at : at + size]
                handle, value_handle = struct.unpack_from('<H', entry)[0], struct.unpack_from('<H', entry, 3)[0]
                uuid = entry[5:]
                if len(uuid) == 16:
                    text = uuid[::-1].hex()
                    if text.startswith('56414e41') and text[8:12] in CHARACTERISTICS:
                        found[CHARACTERISTICS[text[8:12]]] = value_handle
                start = handle + 1
        return found

    def read(self, handle):
        body, error = self.request(struct.pack('<BH', 0x0A, handle), 0x0B)
        return {'ok': True, 'value': body.hex()} if error is None else {'ok': False, 'error': error}

    def write(self, handle, value):
        _body, error = self.request(struct.pack('<BH', 0x12, handle) + value, 0x13)
        return {'ok': True} if error is None else {'ok': False, 'error': error}


def att_checks(address, kind, level, subscribe):
    sock = l2_socket(address, kind, level, cid=ATT_CID)
    try:
        att = Att(sock)
        handles = att.characteristics()
        report = {'level': level, 'key_size': key_size(sock), 'handles': handles}
        if set(handles) != set(CHARACTERISTICS.values()):
            return {**report, 'error': 'sync characteristics not found'}
        cccd = handles['revision'] + 1
        report['revision_cccd_before'] = att.read(cccd)
        for name in ('psm', 'revision', 'ack'):
            report[f'read_{name}'] = att.read(handles[name])
        ack = report['read_ack']
        report['write_ack'] = att.write(handles['ack'], bytes.fromhex(ack['value']) if ack['ok'] else bytes(4))
        if subscribe:
            report['write_revision_cccd'] = att.write(cccd, b'\x01\x00')
        report['key_size'] = key_size(sock)
        return report
    finally:
        sock.close()


def notified(address, kind):
    sock = l2_socket(address, kind, 'high', cid=ATT_CID)
    try:
        att = Att(sock)
        handles = att.characteristics()
        report = {'key_size': key_size(sock), 'handles': handles}
        if 'revision' not in handles:
            return {**report, 'error': 'sync characteristics not found'}
        report['revision_cccd'] = att.read(handles['revision'] + 1)
        started = time.monotonic()
        sock.settimeout(REMINDER_WAIT)
        pdus = list(att.notified)
        try:
            while not any(
                pdu[0] == 0x1B and struct.unpack_from('<H', pdu, 1)[0] == handles['revision'] for pdu in pdus
            ):
                pdus.append(sock.recv(512))
        except TimeoutError:
            return {**report, 'notified': None}
        value = next(pdu for pdu in pdus if pdu[0] == 0x1B)[3:]
        return {**report, 'notified': {'value': value.hex(), 'after_ms': round((time.monotonic() - started) * 1000)}}
    finally:
        sock.close()


def l2cap_check(address, kind, level):
    try:
        sock = l2_socket(address, kind, level, psm=PSM)
    except OSError as error:
        return {'level': level, 'opened': False, 'error': error.strerror}
    size = key_size(sock)
    sock.close()
    return {'level': level, 'opened': True, 'key_size': size}


def forget(address):
    dbus, bus, _manager = bluez()
    path, device = device_path(address)
    if path is None:
        return False
    adapter = dbus.Interface(bus.get_object('org.bluez', str(device['Adapter'])), 'org.bluez.Adapter1')
    adapter.RemoveDevice(path)
    return True


def pair(address, kind):
    agent = Agent()
    path, _device = device_path(address)
    if path is None:
        return {'paired': False, 'error': 'BlueZ does not know the device; run discovery first'}
    # Pair blocks on another connection than the agent's: libdbus does not
    # write the agent's confirmation while a blocking call polls its own
    # connection, so BlueZ would wait for it until the device gives up.
    dbus, bus, _manager = bluez()
    target = dbus.Interface(bus.get_object('org.bluez', path), 'org.bluez.Device1')
    started = time.monotonic()
    try:
        target.Pair(timeout=40)
        result = {'paired': True}
    except dbus.DBusException as error:
        result = {'paired': False, 'error': error.get_dbus_name(), 'message': error.get_dbus_message()}
    props = dbus.Interface(bus.get_object('org.bluez', path), 'org.freedesktop.DBus.Properties')
    bonded = bool(props.Get('org.bluez.Device1', 'Bonded')) if 'Bonded' in props.GetAll('org.bluez.Device1') else None
    time.sleep(1)
    leave(address)
    return {**result, 'digits': agent.digits, 'bonded': bonded, 'ms': round((time.monotonic() - started) * 1000)}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('step', choices=['refused', 'pair', 'served', 'notified'])
    parser.add_argument('--address', help='device address; the first advertising the sync service when left out')
    parser.add_argument('--address-type', default='random', choices=['random', 'public'])
    parser.add_argument('--forget-first', action='store_true', help='remove the device and its keys from BlueZ first')
    args = parser.parse_args()
    if args.address:
        address, kind = args.address, args.address_type
    else:
        address, kind, _ = discover(20)
    report = {'step': args.step, 'device': address, 'service': SYNC_SERVICE}
    if args.forget_first:
        report['forgot'] = forget(address)
        address, kind, _ = discover(20)
    if args.step == 'pair':
        report |= pair(address, kind)
        print(json.dumps(report))
        return 0 if report['paired'] != args.forget_first else 1
    leave(address)
    time.sleep(1)
    if args.step == 'notified':
        report['att'] = notified(address, kind)
        leave(address)
        report['passed'] = report['att'].get('key_size', 0) > 0 and bool(report['att'].get('notified'))
        print(json.dumps(report))
        return 0 if report['passed'] else 1
    level = 'low' if args.step == 'refused' else 'high'
    report['att'] = att_checks(address, kind, level, subscribe=args.step == 'served')
    time.sleep(0.5)
    report['l2cap'] = l2cap_check(address, kind, level)
    leave(address)
    att = report['att']
    operations = [att.get(f'read_{name}', {}) for name in ('psm', 'revision', 'ack')] + [att.get('write_ack', {})]
    if args.step == 'refused':
        passed = (
            att.get('key_size') == 0
            and all(op.get('error') == 'insufficient_authentication' for op in operations)
            and not report['l2cap']['opened']
        )
    else:
        passed = (
            att.get('key_size', 0) > 0
            and all(op.get('ok') for op in operations)
            and att.get('write_revision_cccd', {}).get('ok')
            and report['l2cap']['opened']
        )
    report['passed'] = bool(passed)
    print(json.dumps(report))
    return 0 if passed else 1


if __name__ == '__main__':
    try:
        sys.exit(main())
    except OSError as error:
        sys.exit(f'ble-security: {error}')
