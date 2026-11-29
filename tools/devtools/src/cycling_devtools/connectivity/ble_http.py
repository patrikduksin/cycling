#!/usr/bin/python3
"""Send HTTP requests to the C606 over its bonded, encrypted Bluetooth link, as the phone does.

The device advertises its sync service whenever it is on, holds a bond or has
its pairing window open, and no phone holds its link; the tool takes the first
device advertising it (or --address). It opens an LE L2CAP channel on PSM
0x0081 at BT_SECURITY_HIGH, so the kernel encrypts with BlueZ's bond or pairs
first through the agent (`cycling ble-security pair`), and sends each request
as length-prefixed frames split into small SDUs, then reads the response
frames up to the empty one that ends it. Every request goes over the same
channel, one at a time. Afterwards it drops the link, as a phone that leaves
does (--keep keeps it).

A request is METHOD PATH, optionally followed by a body: inline text, or
@FILE for a file's bytes.

    cycling ble-http GET /api/status GET /api/activities GET /api/workouts
    cycling ble-http PUT "/api/time?unix_ms=$(date +%s%3N)" GET /api/status
    cycling ble-http POST /api/wifi/scan GET /api/wifi PUT /api/wifi '{"ssid":"x","password":"y"}'
"""

import argparse
import ctypes
import hashlib
import json
import os
import socket
import struct
import sys
import time
from pathlib import Path

SYNC_SERVICE = '56414e41-0001-4c69-6e6b-c606c606c606'
PSM = 0x0081
METHODS = ('GET', 'HEAD', 'PUT', 'POST', 'DELETE', 'OPTIONS')
# Bytes per phone frame, its length included, as the phone app sends them.
PHONE_FRAME = 256

AF_BLUETOOTH = 31
BTPROTO_L2CAP = 0
SOL_BLUETOOTH = 274
BT_RCVMTU = 13
BT_SECURITY = 4
BT_SECURITY_HIGH = 3
BDADDR_LE_PUBLIC = 1
BDADDR_LE_RANDOM = 2


class SockaddrL2(ctypes.Structure):
    _fields_ = [
        ('family', ctypes.c_ushort),
        ('psm', ctypes.c_ushort),
        ('bdaddr', ctypes.c_ubyte * 6),
        ('cid', ctypes.c_ushort),
        ('bdaddr_type', ctypes.c_ubyte),
    ]


def sockaddr(address, kind, psm):
    raw = bytes(int(part, 16) for part in reversed(address.split(':'))) if address else bytes(6)
    return SockaddrL2(AF_BLUETOOTH, psm, (ctypes.c_ubyte * 6)(*raw), 0, kind)


def request_bytes(method, path, body=b''):
    head = f'{method} {path} HTTP/1.1\r\nHost: vana\r\nContent-Length: {len(body)}\r\n'
    if body:
        head += 'Content-Type: application/json\r\n'
    return (head + '\r\n').encode() + body


def parse_requests(words):
    """METHOD PATH [BODY] groups; a BODY of @FILE is that file's bytes."""
    requests = []
    items = list(words)
    while items:
        method, *rest = items
        if method.upper() not in METHODS or not rest:
            raise ValueError(f'expected METHOD PATH, got {" ".join(items[:2])!r}')
        path, items = rest[0], rest[1:]
        body = b''
        if items and items[0].upper() not in METHODS:
            text, items = items[0], items[1:]
            body = Path(text[1:]).read_bytes() if text.startswith('@') else text.encode()
        requests.append((method.upper(), path, body))
    return requests


def frame(payload):
    return struct.pack('<H', len(payload)) + payload


def take_frame(stream):
    """The first `u16 LE length` frame of `stream`: (payload, rest), or None while incomplete."""
    if len(stream) < 2:
        return None
    (length,) = struct.unpack_from('<H', stream)
    if len(stream) < 2 + length:
        return None
    return bytes(stream[2 : 2 + length]), bytes(stream[2 + length :])


class Channel:
    """The sync channel over a SEQPACKET socket. SDU boundaries carry no meaning either way."""

    def __init__(self, sock):
        self.sock = sock
        self.stream = bytearray()
        self.frames = {'sent': 0, 'received': 0}

    def frame(self):
        while (taken := take_frame(self.stream)) is None:
            try:
                part = self.sock.recv(4096)
            except ConnectionResetError:
                part = b''
            if not part:
                raise ConnectionError('device closed the channel')
            self.stream += part
        payload, rest = taken
        self.stream = bytearray(rest)
        self.frames['received'] += 1
        return payload

    def send(self, request, piece):
        """`request` in frames of at most PHONE_FRAME bytes, written as SDUs of `piece`; the SDU count."""
        step = PHONE_FRAME - 2
        parts = [request[at : at + step] for at in range(0, len(request), step)]
        wire = b''.join(frame(part) for part in parts)
        self.frames['sent'] += len(parts)
        for at in range(0, len(wire), piece):
            self.sock.send(wire[at : at + piece])
        return -(-len(wire) // piece)

    def response(self):
        """Frames up to the empty one that ends a response."""
        response = bytearray()
        while part := self.frame():
            response += part
        return bytes(response)

    def exchange(self, request, piece):
        sdus = self.send(request, piece)
        started = time.monotonic()
        response = self.response()
        if self.stream:
            raise AssertionError(f'{len(self.stream)} bytes after the end frame')
        return response, sdus, time.monotonic() - started


def split_response(response):
    head, _, body = response.partition(b'\r\n\r\n')
    lines = head.decode('latin-1').split('\r\n')
    return lines, body


def bluez():
    import dbus

    bus = dbus.SystemBus()
    return dbus, bus, dbus.Interface(bus.get_object('org.bluez', '/'), 'org.freedesktop.DBus.ObjectManager')


def sync_devices(manager):
    for path, interfaces in manager.GetManagedObjects().items():
        device = interfaces.get('org.bluez.Device1')
        if device and SYNC_SERVICE in [str(uuid).lower() for uuid in device.get('UUIDs', [])]:
            yield path, device


def choose(devices):
    """The first device advertising now or still linked to this machine, or None."""
    return next((d for d in devices if 'RSSI' in d or bool(d.get('Connected', False))), None)


def discover(seconds):
    """(address, address type, how it was found) of the first device advertising the sync service."""
    dbus, bus, manager = bluez()
    objects = manager.GetManagedObjects()
    adapters = [path for path, interfaces in objects.items() if 'org.bluez.Adapter1' in interfaces]
    if not adapters:
        raise SystemExit('no Bluetooth adapter on this machine')
    adapter = dbus.Interface(bus.get_object('org.bluez', adapters[0]), 'org.bluez.Adapter1')
    adapter.SetDiscoveryFilter(dbus.Dictionary({'Transport': 'le', 'UUIDs': [SYNC_SERVICE]}, signature='sv'))
    adapter.StartDiscovery()
    try:
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            device = choose(device for _, device in sync_devices(manager))
            if device is not None:
                return str(device['Address']), str(device.get('AddressType', 'random')), 'service'
            time.sleep(0.2)
    finally:
        adapter.StopDiscovery()
    raise SystemExit('no device advertises the sync service; is it on, bonded or pairable, and not recording?')


def leave(address):
    """Drop the LE link to `address`, as a phone that leaves does."""
    dbus, bus, manager = bluez()
    for path, device in sync_devices(manager):
        if str(device['Address']) == address and bool(device.get('Connected', False)):
            dbus.Interface(bus.get_object('org.bluez', path), 'org.bluez.Device1').Disconnect()
            return True
    return False


def adapters():
    try:
        names = sorted(name for name in os.listdir('/sys/class/bluetooth') if name.startswith('hci'))
    except FileNotFoundError:
        names = []
    print(json.dumps({'adapters': names}))


def connect(address, kind, mtu):
    libc = ctypes.CDLL(None, use_errno=True)
    sock = socket.socket(AF_BLUETOOTH, socket.SOCK_SEQPACKET, BTPROTO_L2CAP)
    local = sockaddr(None, BDADDR_LE_PUBLIC, 0)
    if libc.bind(sock.fileno(), ctypes.byref(local), ctypes.sizeof(local)) != 0:
        raise OSError(ctypes.get_errno(), 'bind')
    sock.setsockopt(SOL_BLUETOOTH, BT_RCVMTU, struct.pack('<H', mtu))
    # The device opens its channel only on an encrypted, authenticated link:
    # the kernel pairs first, through the agent, unless BlueZ holds a bond.
    sock.setsockopt(SOL_BLUETOOTH, BT_SECURITY, struct.pack('BB', BT_SECURITY_HIGH, 0))
    peer = sockaddr(address, BDADDR_LE_RANDOM if kind == 'random' else BDADDR_LE_PUBLIC, PSM)
    sock.settimeout(None)
    if libc.connect(sock.fileno(), ctypes.byref(peer), ctypes.sizeof(peer)) != 0:
        raise OSError(ctypes.get_errno(), f'connect {address} psm {PSM:#06x}')
    return sock


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('requests', nargs='*', help='METHOD PATH [BODY|@FILE] groups, sent in order over one channel')
    parser.add_argument('--address', help='device address; the first advertising the sync service when left out')
    parser.add_argument('--address-type', default='random', choices=['random', 'public'])
    parser.add_argument('--piece', type=int, default=48, help='bytes per request SDU (splits frames on purpose)')
    parser.add_argument('--mtu', type=int, default=512, help='SDU size this side accepts')
    parser.add_argument('--timeout', type=float, default=20)
    parser.add_argument('--body', action='store_true', help='print each response body in full')
    parser.add_argument('--keep', action='store_true', help='keep the link afterwards')
    parser.add_argument('--adapters', action='store_true', help="only list this machine's Bluetooth adapters")
    args = parser.parse_args()
    if args.adapters:
        adapters()
        return 0
    try:
        requests = parse_requests(args.requests)
    except (OSError, ValueError) as error:
        parser.error(str(error))
    if not requests:
        parser.error('give METHOD PATH pairs, such as GET /api/status')
    if args.address:
        address, kind, found = args.address, args.address_type, 'address'
    else:
        address, kind, found = discover(15)
    from cycling_devtools.connectivity.ble_security import Agent

    Agent()
    started = time.monotonic()
    sock = connect(address, kind, args.mtu)
    code = 0
    try:
        sock.settimeout(args.timeout)
        connected_ms = round((time.monotonic() - started) * 1000)
        print(json.dumps({'device': address, 'found_by': found, 'connect_ms': connected_ms}))
        code = run_requests(Channel(sock), requests, args)
    finally:
        sock.close()
        if not args.keep:
            time.sleep(0.5)
            print(json.dumps({'left': leave(address)}))
    return code


def run_requests(channel, requests, args):
    for method, path, body in requests:
        report = {'request': f'{method} {path}'}
        if body:
            report['request_body_bytes'] = len(body)
        try:
            response, sdus, seconds = channel.exchange(request_bytes(method, path, body), args.piece)
        except (ConnectionError, TimeoutError) as error:
            print(json.dumps({**report, 'error': str(error), 'frames': channel.frames}))
            return 1
        lines, body = split_response(response)
        report |= {
            'request_sdus': sdus,
            'status': lines[0],
            'headers': lines[1:],
            'body_bytes': len(body),
            'body_sha256': hashlib.sha256(body).hexdigest(),
            'ms': round(seconds * 1000),
            'frames': dict(channel.frames),
        }
        if args.body or len(body) <= 600:
            report['body'] = body.decode('utf-8', 'replace')
        print(json.dumps(report))
    return 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except OSError as error:
        sys.exit(f'ble-http: {error}')
