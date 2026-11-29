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
import ctypes
import errno
import json
import socket
import struct
import sys
import threading
import time

from cycling_devtools.connectivity.ble_http import (
    AF_BLUETOOTH,
    BDADDR_LE_PUBLIC,
    BDADDR_LE_RANDOM,
    BTPROTO_L2CAP,
    PSM,
    SOL_BLUETOOTH,
    SYNC_SERVICE,
    bluez,
    discover,
)
from cycling_devtools.connectivity.vana_link import load_pairing

BT_SECURITY = 4
SECURITY = {'low': 1, 'medium': 2, 'high': 3}
ATT_CID = 4
AGENT_PATH = '/computer/cycling/agent'
# The sync characteristics, by the second group of their UUID.
CHARACTERISTICS = {'0002': 'psm', '0003': 'revision', '0004': 'ack'}
# The device reminds of an unacknowledged revision 30 s after the link's last event.
REMINDER_WAIT = 45
ATT_ERRORS = {0x05: 'insufficient_authentication', 0x0F: 'insufficient_encryption', 0x02: 'read_not_permitted'}


class SockaddrL2(ctypes.Structure):
    _fields_ = [
        ('family', ctypes.c_ushort),
        ('psm', ctypes.c_ushort),
        ('bdaddr', ctypes.c_ubyte * 6),
        ('cid', ctypes.c_ushort),
        ('bdaddr_type', ctypes.c_ubyte),
    ]


def l2_socket(address, kind, level, psm=0, cid=0):
    """A connected L2CAP socket at `level`: the ATT fixed channel (cid 4) or an LE credit channel on `psm`."""
    libc = ctypes.CDLL(None, use_errno=True)
    sock = socket.socket(AF_BLUETOOTH, socket.SOCK_SEQPACKET, BTPROTO_L2CAP)
    local = SockaddrL2(AF_BLUETOOTH, 0, (ctypes.c_ubyte * 6)(), cid, BDADDR_LE_PUBLIC)
    if libc.bind(sock.fileno(), ctypes.byref(local), ctypes.sizeof(local)) != 0:
        raise OSError(ctypes.get_errno(), 'bind')
    sock.setsockopt(SOL_BLUETOOTH, BT_SECURITY, struct.pack('BB', SECURITY[level], 0))
    raw = bytes(int(part, 16) for part in reversed(address.split(':')))
    peer = SockaddrL2(
        AF_BLUETOOTH, psm, (ctypes.c_ubyte * 6)(*raw), cid, BDADDR_LE_RANDOM if kind == 'random' else BDADDR_LE_PUBLIC
    )
    # Blocking while it connects: a socket timeout would make libc's connect
    # return EINPROGRESS.
    sock.settimeout(None)
    if libc.connect(sock.fileno(), ctypes.byref(peer), ctypes.sizeof(peer)) != 0:
        code = ctypes.get_errno()
        sock.close()
        raise OSError(code, errno.errorcode.get(code, str(code)))
    sock.settimeout(15)
    return sock


def key_size(sock):
    """The link's encryption key size; 0 while it is unencrypted."""
    _level, size = struct.unpack('BB', sock.getsockopt(SOL_BLUETOOTH, BT_SECURITY, 2))
    return size


class Att:
    """Requests over a raw ATT bearer, one at a time; notifications are kept aside."""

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
    """Read every sync characteristic, write the ack back unchanged, and read then write the revision's CCCD."""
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
    """Hold an encrypted link that writes nothing and wait for the revision's notification."""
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
            while not any(pdu[0] == 0x1B and struct.unpack_from('<H', pdu, 1)[0] == handles['revision'] for pdu in pdus):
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


class Agent:
    """A BlueZ org.bluez.Agent1 that shows and confirms Numeric Comparison digits by itself."""

    def __init__(self):
        import dbus
        import dbus.bus
        import dbus.mainloop.glib
        import dbus.service
        from gi.repository import GLib

        dbus.mainloop.glib.threads_init()
        self.dbus = dbus
        # A private connection on the GLib loop: the shared one may already
        # exist without a loop, and an exported agent needs one.
        self.bus = dbus.bus.BusConnection(dbus.bus.BUS_SYSTEM, mainloop=dbus.mainloop.glib.DBusGMainLoop())
        self.digits = []
        agent = self

        class Service(dbus.service.Object):
            @dbus.service.method('org.bluez.Agent1', in_signature='ou', out_signature='')
            def RequestConfirmation(self, device, passkey):
                agent.digits.append(f'{int(passkey):06d}')
                print(json.dumps({'confirm_digits': f'{int(passkey):06d}'}), flush=True)

            @dbus.service.method('org.bluez.Agent1', in_signature='o', out_signature='')
            def RequestAuthorization(self, device):
                pass

            @dbus.service.method('org.bluez.Agent1', in_signature='os', out_signature='')
            def AuthorizeService(self, device, uuid):
                pass

            @dbus.service.method('org.bluez.Agent1', in_signature='', out_signature='')
            def Release(self):
                pass

            @dbus.service.method('org.bluez.Agent1', in_signature='', out_signature='')
            def Cancel(self):
                pass

        self.service = Service(self.bus, AGENT_PATH)
        manager = dbus.Interface(self.bus.get_object('org.bluez', '/org/bluez'), 'org.bluez.AgentManager1')
        manager.RegisterAgent(AGENT_PATH, 'DisplayYesNo')
        manager.RequestDefaultAgent(AGENT_PATH)
        self.loop = GLib.MainLoop()
        threading.Thread(target=self.loop.run, daemon=True).start()


def device_path(address):
    _, _bus, manager = bluez()
    for path, interfaces in manager.GetManagedObjects().items():
        device = interfaces.get('org.bluez.Device1')
        if device and str(device['Address']) == address:
            return path, device
    return None, None


def forget(address):
    """Remove the device and its keys from BlueZ; True when it knew the device."""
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
    try:
        target.Disconnect()
    except dbus.DBusException:
        pass
    return {**result, 'digits': agent.digits, 'bonded': bonded, 'ms': round((time.monotonic() - started) * 1000)}


def leave(address):
    path, _ = device_path(address)
    if path is None:
        return
    dbus, bus, _ = bluez()
    try:
        dbus.Interface(bus.get_object('org.bluez', path), 'org.bluez.Device1').Disconnect()
    except dbus.DBusException:
        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('step', choices=['refused', 'pair', 'served', 'notified'])
    parser.add_argument('--address', help='device address; found by its pairing id when left out')
    parser.add_argument('--address-type', default='random', choices=['random', 'public'])
    parser.add_argument('--pairing', help="vanaride://pair URL or a file holding one; cycling pair's file by default")
    parser.add_argument('--forget-first', action='store_true', help='remove the device and its keys from BlueZ first')
    args = parser.parse_args()
    if args.address:
        address, kind = args.address, args.address_type
    else:
        address, kind, _ = discover(20, load_pairing(args.pairing).id)
    report = {'step': args.step, 'device': address, 'service': SYNC_SERVICE}
    if args.forget_first:
        report['forgot'] = forget(address)
        address, kind, _ = discover(20, load_pairing(args.pairing).id)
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
