"""BlueZ plumbing the host tools share: the sync device, its agent, its link and its L2CAP sockets.

D-Bus and GLib load only when a function needs them, so the tools import and
print help on a host without them.
"""

import ctypes
import errno
import json
import socket
import struct
import threading
import time

SYNC_SERVICE = '56414e41-0001-4c69-6e6b-c606c606c606'
PSM = 0x0081
AGENT_PATH = '/computer/cycling/agent'

AF_BLUETOOTH = 31
BTPROTO_L2CAP = 0
SOL_BLUETOOTH = 274
BT_RCVMTU = 13
BT_SECURITY = 4
SECURITY = {'low': 1, 'medium': 2, 'high': 3}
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


def sockaddr(address, kind, psm=0, cid=0):
    raw = bytes(int(part, 16) for part in reversed(address.split(':'))) if address else bytes(6)
    return SockaddrL2(AF_BLUETOOTH, psm, (ctypes.c_ubyte * 6)(*raw), cid, kind)


def l2_socket(address, kind, level, psm=0, cid=0, mtu=None):
    """An LE L2CAP socket connected to `address` at security `level`; the kernel pairs first unless BlueZ holds a bond."""
    libc = ctypes.CDLL(None, use_errno=True)
    sock = socket.socket(AF_BLUETOOTH, socket.SOCK_SEQPACKET, BTPROTO_L2CAP)
    local = sockaddr(None, BDADDR_LE_PUBLIC, cid=cid)
    if libc.bind(sock.fileno(), ctypes.byref(local), ctypes.sizeof(local)) != 0:
        raise OSError(ctypes.get_errno(), 'bind')
    if mtu is not None:
        sock.setsockopt(SOL_BLUETOOTH, BT_RCVMTU, struct.pack('<H', mtu))
    sock.setsockopt(SOL_BLUETOOTH, BT_SECURITY, struct.pack('BB', SECURITY[level], 0))
    peer = sockaddr(address, BDADDR_LE_RANDOM if kind == 'random' else BDADDR_LE_PUBLIC, psm, cid)
    if libc.connect(sock.fileno(), ctypes.byref(peer), ctypes.sizeof(peer)) != 0:
        code = ctypes.get_errno()
        sock.close()
        raise OSError(code, errno.errorcode.get(code, str(code)))
    sock.settimeout(15)
    return sock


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
    return next((d for d in devices if 'RSSI' in d or d.get('Connected', False)), None)


def discover(seconds):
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


def device_path(address):
    _, _bus, manager = bluez()
    for path, interfaces in manager.GetManagedObjects().items():
        device = interfaces.get('org.bluez.Device1')
        if device and str(device['Address']) == address:
            return path, device
    return None, None


def leave(address):
    """Drop the LE link to `address`, as a phone that leaves does; whether there was one to drop."""
    path, device = device_path(address)
    if path is None or not bool(device.get('Connected', False)):
        return False
    dbus, bus, _ = bluez()
    try:
        dbus.Interface(bus.get_object('org.bluez', path), 'org.bluez.Device1').Disconnect()
    except dbus.DBusException:
        return False
    return True


class Agent:
    """BlueZ's default org.bluez.Agent1: confirms Numeric Comparison and keeps the digits it confirmed."""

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
