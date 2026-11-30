"""Inspect the C606 MMC volumes, write and verify the TERRAIN pack, manage FILES and STORE.

Bulk data moves through the firmware's binary transfer session: `VOLUME TRANSFER`
on the ordinary terminal, then CRC-checked frames until `END` (layout in
`packages/console/src/transfer.rs`). The device pauses the app meanwhile and
refuses while a ride records. Writes reach only the TERRAIN pack's data sectors
in order, its header commit, the FILES store and deletes in STORE; RIDES is
never touched.

A terrain write is resumable: a pack left `writing` with the same length, CRC and
SHA-256 is read back chunk by chunk against the file and continues from the first
mismatch. It becomes `ready` only after every sector was written or verified and
the device's running CRC matches.
"""

import argparse
import hashlib
import json
import os
import select
import struct
import sys
import time
import zlib
from pathlib import Path

from cycling_devtools.device.port import add_port_argument, selected_port
from cycling_devtools.terminal.usb import UsbConnection
from cycling_devtools.workspace import ROOT, private_path

FRAME = struct.Struct('<4sHHIQIIII')
SECTOR = 512
MAX_PAYLOAD = 4096
VERIFY_SECTORS = 256
TIMEOUT = 15
# The FILES name VANA reads today's workout from (`workout::today::FILE`).
TODAY_WORKOUT = 'workouts/today.vw'

OP = {
    'hello': 1,
    'end': 2,
    'volumes': 3,
    'terrain_status': 10,
    'terrain_begin': 11,
    'terrain_resume': 12,
    'terrain_write': 13,
    'terrain_verify': 14,
    'terrain_commit': 15,
    'terrain_crc': 16,
    'files_status': 20,
    'files_format': 21,
    'files_list': 22,
    'files_begin': 23,
    'files_write': 24,
    'files_commit': 25,
    'files_read': 26,
    'files_delete': 27,
    'files_stat': 28,
    'store_status': 30,
    'store_list': 31,
    'store_read': 32,
    'store_delete': 33,
    'rides_read': 40,
}
STATUS = [
    'ok',
    'invalid',
    'media',
    'state',
    'range',
    'mismatch',
    'stale',
    'full',
    'not_found',
    'foreign',
    'uninitialized',
    'too_large',
    'corrupt',
    'empty',
    'hole',
]
LAYOUTS = {0: 'blank', 1: 'volumes', 2: 'foreign', 3: 'lost'}
PACK_STATES = {0: 'empty', 1: 'writing', 2: 'ready'}
NAME = 40
ENTRY = 2 + NAME + 12
STORE_ENTRY = NAME + 8
STORE_RECORDS = 16


def crc(data, value=0):
    return zlib.crc32(data, value) & 0xFFFFFFFF


class TransferError(RuntimeError):
    def __init__(self, op, status):
        self.status = STATUS[status] if status < len(STATUS) else str(status)
        super().__init__(f'{op} failed: {self.status}')


class Transfer:
    """One binary session over an open no-reset terminal descriptor."""

    def __init__(self, fd, log=None):
        self.fd, self.log, self.id = fd, log, 0
        self.pending = bytearray()

    def _send(self, data, deadline):
        offset = 0
        while offset < len(data):
            if time.monotonic() >= deadline:
                raise TimeoutError('USB write timeout; the request outcome is uncertain')
            if not select.select([], [self.fd], [], 0.2)[1]:
                continue
            try:
                offset += os.write(self.fd, data[offset:])
            except BlockingIOError:
                continue

    def _fill(self, size, deadline):
        while len(self.pending) < size:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError('transfer reply timed out; the request outcome is uncertain')
            if not select.select([self.fd], [], [], min(0.2, remaining))[0]:
                continue
            try:
                data = os.read(self.fd, 65536)
            except BlockingIOError:
                continue
            if not data:
                raise RuntimeError('device disconnected; the request outcome is uncertain')
            if self.log:
                self.log.write(data)
            self.pending += data

    def call(self, name, arg=0, count=0, payload=b'', allow=()):
        """Send one request; return (status, arg, count, payload). Raises unless ok or allowed."""
        self.id += 1
        head = FRAME.pack(b'C6VQ', OP[name], 0, self.id, arg, count, len(payload), crc(payload), 0)
        head = head[:32] + struct.pack('<I', crc(head[:32]))
        deadline = time.monotonic() + TIMEOUT
        self._send(head + payload, deadline)
        while True:
            self._fill(4, deadline)
            start = self.pending.find(b'C6VP')
            if start < 0:
                # Keep a possible partial magic and wait for more bytes.
                del self.pending[: len(self.pending) - 3]
                self._fill(len(self.pending) + 1, deadline)
                continue
            del self.pending[:start]
            self._fill(FRAME.size, deadline)
            fields = FRAME.unpack(bytes(self.pending[: FRAME.size]))
            if fields[8] != crc(bytes(self.pending[:32])):
                del self.pending[:1]
                continue
            _, status, op, reply_id, reply_arg, reply_count, length, data_crc, _ = fields
            self._fill(FRAME.size + length, deadline)
            data = bytes(self.pending[FRAME.size : FRAME.size + length])
            del self.pending[: FRAME.size + length]
            if reply_id != self.id or op != OP[name]:
                continue
            if crc(data) != data_crc:
                raise RuntimeError(f'{name} reply payload corrupted in transit')
            if status != 0 and STATUS[status] not in allow:
                raise TransferError(name, status)
            return STATUS[status] if status < len(STATUS) else str(status), reply_arg, reply_count, data


def open_session(connection):
    reply = connection.terminal_command('VOLUME TRANSFER')
    if reply['status'] != 'ACCEPTED':
        raise RuntimeError(f'VOLUME TRANSFER refused: {reply["status"]} {reply["data"]}')
    transfer = Transfer(connection.fd, connection.log)
    hello = transfer.call('hello')[3]
    sectors, max_payload, version = struct.unpack('<QII', hello[:16])
    if version != 2 or max_payload < MAX_PAYLOAD:
        raise RuntimeError(f'unsupported transfer session version={version} max_payload={max_payload}')
    transfer.region = sectors
    return transfer


SPENT = ('before_ms', 'serving_ms', 'sending_ms', 'waiting_ms')


def end(transfer):
    """End the session; where its time went on the device, as the END reply reports it (empty before firmware
    that does)."""
    data = transfer.call('end')[3]
    if len(data) < 20:
        return {}
    words = struct.unpack('<5I', data[:20])
    return {**{name: round(us / 1000, 1) for name, us in zip(SPENT, words, strict=False)}, 'requests': words[4]}


def decode_volumes(data):
    layout = LAYOUTS.get(data[0], str(data[0]))
    region, generation, planned, unallocated = struct.unpack('<QQQQ', data[8:40])
    volumes = []
    for offset in range(40, len(data), 24):
        entry = data[offset : offset + 24]
        name = entry[:8].rstrip(b'\0').decode()
        start, sectors = struct.unpack('<QQ', entry[8:24])
        volumes.append({'name': name, 'start': start, 'sectors': sectors})
    result = {'layout': layout, 'sectors': region, 'volumes': volumes}
    if layout == 'volumes':
        result.update(generation=generation, planned=planned, unallocated=unallocated)
    return result


def decode_terrain(data):
    state = PACK_STATES.get(data[0], str(data[0]))
    generation, length, checksum = struct.unpack('<QQI', data[1:21])
    stamp, capacity, cursor = struct.unpack('<QQQ', data[69:93])
    result = {'state': state, 'capacity': capacity}
    if state != 'empty':
        result.update(
            generation=generation,
            length=length,
            crc32=f'{checksum:08x}',
            tag=data[21:37].rstrip(b'\0').decode(errors='replace'),
            sha256=data[37:69].hex(),
            stamp=stamp,
            cursor=cursor,
        )
    return result


def decode_entry(data):
    slot = struct.unpack('<H', data[:2])[0]
    name = data[2 : 2 + NAME].rstrip(b'\0').decode()
    length, checksum, revision = struct.unpack('<III', data[2 + NAME : ENTRY])
    return {'slot': slot, 'name': name, 'length': length, 'crc32': f'{checksum:08x}', 'revision': revision}


def inspect(transfer):
    result = decode_volumes(transfer.call('volumes')[3])
    if result['layout'] != 'volumes':
        return result
    status, _, _, data = transfer.call('terrain_status', allow=('foreign',))
    result['terrain'] = decode_terrain(data) if status == 'ok' else {'state': status}
    status, _, _, data = transfer.call('files_status', allow=('uninitialized', 'foreign', 'corrupt'))
    if status == 'ok':
        generation, store, files, capacity, max_file, data_sectors = struct.unpack('<QQIIIQ', data[:36])
        result['files'] = {
            'state': 'ready',
            'files': files,
            'capacity': capacity,
            'max_file': max_file,
            'generation': generation,
            'store': f'{store:016x}',
            'data_sectors': data_sectors,
        }
    else:
        result['files'] = {'state': status}
    status, _, _, data = transfer.call('store_status', allow=('uninitialized', 'foreign', 'corrupt'))
    if status == 'ok':
        result['store'] = decode_store_status(data)
    else:
        result['store'] = {'state': status}
    return result


def decode_store_status(data):
    generation, store = struct.unpack('<QQ', data[:16])
    files, capacity, chunks, free, chunk_sectors, record = struct.unpack('<6I', data[16:40])
    return {
        'state': 'ready',
        'files': files,
        'capacity': capacity,
        'chunks': chunks,
        'free_chunks': free,
        'chunk_bytes': chunk_sectors * record,
        'generation': generation,
        'store': f'{store:016x}',
    }


def digest_file(path):
    """CRC32, SHA-256 and length, streamed."""
    sha, value, length = hashlib.sha256(), 0, 0
    with Path(path).open('rb') as source:
        while chunk := source.read(1 << 20):
            sha.update(chunk)
            value = crc(chunk, value)
            length += len(chunk)
    return value, sha.digest(), length


def sectors_of(source, first, count):
    """`count` sectors of the pack from sector `first`, the last one zero padded."""
    source.seek(first * SECTOR)
    data = source.read(count * SECTOR)
    return data + bytes(count * SECTOR - len(data))


def progress(label, done, total, started):
    elapsed = max(time.monotonic() - started, 1e-3)
    rate = done / elapsed
    eta = (total - done) / rate if rate else 0
    print(
        f'\r{label} {done / 2**20:.1f}/{total / 2**20:.1f} MiB {rate / 1024:.0f} KiB/s eta {eta:.0f}s',
        end='',
        file=sys.stderr,
        flush=True,
    )


def tag_bytes(tag):
    raw = tag.encode()
    if not 0 < len(raw) <= 16 or not all(33 <= b < 127 for b in raw):
        raise ValueError('tag must be 1 to 16 printable ASCII characters')
    return raw.ljust(16, b'\0')


def terrain_write(transfer, path, tag, resume=True, verify=False, force=False, digest=None):
    """Install `path` as the TERRAIN pack; returns the final status.

    Pass `digest` (from `digest_file`) computed before the session opens: hashing a
    large pack inside it can outlast the device's idle timeout."""
    tag_bytes(tag)
    checksum, sha, length = digest or digest_file(path)
    total = -(-length // SECTOR)
    status = decode_terrain(transfer.call('terrain_status')[3])
    # The tag is part of the identity: the same bytes under another format tag are another pack.
    same = status['state'] != 'empty' and (
        status['length'] == length
        and status['crc32'] == f'{checksum:08x}'
        and status['sha256'] == sha.hex()
        and status['tag'] == tag
    )
    if same and status['state'] == 'ready' and not force:
        print('terrain pack already installed', file=sys.stderr)
        if verify:
            terrain_verify(transfer, path, (checksum, sha, length))
        return status
    if length > status['capacity']:
        raise ValueError(f'pack of {length} bytes exceeds the TERRAIN capacity of {status["capacity"]}')
    cursor = 0
    started = time.monotonic()
    with Path(path).open('rb') as source:
        if same and status['state'] == 'writing' and resume:
            transfer.call('terrain_resume')
            while cursor < total:
                count = min(VERIFY_SECTORS, total - cursor)
                expected = crc(sectors_of(source, cursor, count))
                _, cursor, advanced, _ = transfer.call('terrain_verify', cursor, count, struct.pack('<I', expected))
                if not advanced:
                    break
                progress('verified', cursor * SECTOR, length, started)
            print(f'\nresuming at sector {cursor} of {total}', file=sys.stderr)
        else:
            spec = struct.pack('<QI', length, checksum) + tag_bytes(tag) + sha + struct.pack('<Q', int(time.time()))
            transfer.call('terrain_begin', payload=spec)
        started = time.monotonic()
        step = MAX_PAYLOAD // SECTOR
        while cursor < total:
            count = min(step, total - cursor)
            _, cursor, _, _ = transfer.call('terrain_write', cursor, 0, sectors_of(source, cursor, count))
            if cursor % 2048 == 0 or cursor == total:
                progress('written', min(cursor * SECTOR, length), length, started)
        print(file=sys.stderr)
        result = decode_terrain(transfer.call('terrain_commit')[3])
        if verify:
            terrain_verify(transfer, path, (checksum, sha, length))
    return result


def terrain_verify(transfer, path, digest=None):
    """Read the ready pack back as device-side CRCs of every chunk and compare."""
    checksum, sha, length = digest or digest_file(path)
    status = decode_terrain(transfer.call('terrain_status')[3])
    if status['state'] != 'ready':
        raise RuntimeError(f'terrain pack is {status["state"]}')
    if (status['length'], status['crc32'], status['sha256']) != (length, f'{checksum:08x}', sha.hex()):
        raise RuntimeError('the installed terrain pack is a different file')
    total = -(-length // SECTOR)
    started = time.monotonic()
    with Path(path).open('rb') as source:
        for first in range(0, total, VERIFY_SECTORS):
            count = min(VERIFY_SECTORS, total - first)
            device = struct.unpack('<I', transfer.call('terrain_crc', first, count)[3])[0]
            if device != crc(sectors_of(source, first, count)):
                raise RuntimeError(f'terrain sectors {first}..{first + count} differ from the file')
            progress('verified', min((first + count) * SECTOR, length), length, started)
    print(file=sys.stderr)
    return status


def files_list(transfer):
    entries, slot = [], 0
    while slot < 128:
        _, slot, count, data = transfer.call('files_list', slot, 128)
        entries += [decode_entry(data[i : i + ENTRY]) for i in range(0, count * ENTRY, ENTRY)]
    return entries


def files_put(transfer, name, path):
    data_crc, _, length = digest_file(path)
    name_bytes = name.encode()
    transfer.call('files_begin', 0, length, name_bytes)
    with Path(path).open('rb') as source:
        written = 0
        while written < length:
            chunk = source.read(MAX_PAYLOAD)
            _, written, _, _ = transfer.call('files_write', written, 0, chunk)
    entry = decode_entry(transfer.call('files_commit', 0, data_crc)[3])
    # Read the committed file back and compare.
    stat = decode_entry(transfer.call('files_stat', payload=name_bytes)[3])
    if (stat['length'], stat['crc32']) != (length, f'{data_crc:08x}'):
        raise RuntimeError('committed file does not match')
    value, offset = 0, 0
    while offset < length:
        data = transfer.call('files_read', offset, MAX_PAYLOAD, name_bytes)[3]
        if not data:
            raise RuntimeError('short file readback')
        value = crc(data, value)
        offset += len(data)
    if value != data_crc:
        raise RuntimeError('file readback differs')
    return {**entry, 'name': name}


def files_get(transfer, name, output):
    name_bytes = name.encode()
    stat = decode_entry(transfer.call('files_stat', payload=name_bytes)[3])
    partial = Path(f'{output}.partial')
    value, offset = 0, 0
    with partial.open('wb') as out:
        while offset < stat['length']:
            data = transfer.call('files_read', offset, MAX_PAYLOAD, name_bytes)[3]
            if not data:
                raise RuntimeError('short file read')
            out.write(data)
            value = crc(data, value)
            offset += len(data)
    if f'{value:08x}' != stat['crc32']:
        partial.unlink()
        raise RuntimeError('file read does not match its CRC')
    partial.replace(output)
    return {**stat, 'name': name}


RIDES_NONE = 0xFFFF


def rides_read(transfer, store, first, count):
    """Records `first` to `first + count` of the RIDES log epoch `store`: each its payload, or None when its
    sector holds no valid record of that epoch."""
    records = []
    while len(records) < count:
        at = first + len(records)
        _, _, sent, data = transfer.call('rides_read', at, count - len(records), struct.pack('<Q', store))
        if sent == 0:
            raise RuntimeError(f'rides_read returned no record at {at}')
        offset = 0
        for _ in range(sent):
            (length,) = struct.unpack_from('<H', data, offset)
            offset += 2
            if length == RIDES_NONE:
                records.append(None)
                continue
            records.append(data[offset : offset + length])
            offset += length
    return records


TRACES = 'traces/'


def store_list(transfer, directory=''):
    """Files in `directory` (a prefix ending in `/`, or empty for all) and below."""
    _, _, count, data = transfer.call('store_list', payload=directory.encode())
    entries = []
    for offset in range(0, count * STORE_ENTRY, STORE_ENTRY):
        entry = data[offset : offset + STORE_ENTRY]
        file_id, chunks = struct.unpack('<II', entry[NAME:])
        entries.append({'name': entry[:NAME].rstrip(b'\0').decode(), 'id': file_id, 'chunks': chunks})
    return sorted(entries, key=lambda entry: entry['id'])


def trace_pull(transfer, name=None, directory=Path('.local/traces')):
    """Pull the ride trace `name` from STORE into `directory`, or the newest when no name is given."""
    if name is None:
        names = [entry['name'] for entry in store_list(transfer, TRACES)]
        if not names:
            raise ValueError(f'STORE holds no file in {TRACES}')
        name = max(names, key=lambda name: name[len(TRACES) :].split('-')[0])
    elif '/' not in name:
        name = TRACES + name
    directory.mkdir(parents=True, exist_ok=True)
    return {**store_get(transfer, name, directory / Path(name).name), 'path': str(directory / Path(name).name)}


def store_get(transfer, name, output):
    """Pull every record of `name` that reads back into `output`.

    The pull skips the records the medium lost and lists each hole in the
    result, with its byte offset in `output`. A sector read that fails ends
    the pull: `output` keeps every record before it and the result marks it
    incomplete. Any other failure, or one before the first record, leaves
    `output` as it was.
    """
    name_bytes = name.encode()
    partial = Path(f'{output}.partial')
    record, records, length, holes, incomplete = 0, 0, 0, [], None
    batch = STORE_RECORDS
    try:
        with partial.open('wb') as out:
            while True:
                status, arg, count, data = transfer.call(
                    'store_read', record, batch, name_bytes, allow=('hole', 'media')
                )
                if status == 'media' and batch > 1:
                    # The device drops a whole request at a failed read; retry
                    # one record at a time to keep the records before it.
                    batch = 1
                    continue
                if status == 'media':
                    if records == 0:
                        raise TransferError('store_read', STATUS.index(status))
                    incomplete = {'record': record}
                    break
                batch = STORE_RECORDS
                if status == 'hole':
                    if arg + count <= record:
                        raise RuntimeError(f'store_read reported a hole that does not move on: {count} from {arg}')
                    holes.append({'record': arg, 'records': count, 'offset': length})
                    record = arg + count
                    continue
                if count == 0:
                    break
                out.write(data)
                record, records, length = arg, records + count, length + len(data)
    except BaseException:
        partial.unlink(missing_ok=True)
        raise
    partial.replace(output)
    result = {'name': name, 'records': records, 'bytes': length}
    if holes:
        result['holes'] = holes
    if incomplete:
        result['incomplete'] = incomplete
    return result


LINE_ACTIONS = {
    ('init', None): 'VOLUME INIT',
    ('store', 'format'): 'STORE FORMAT CONFIRM',
}


def run(args, port):
    command = LINE_ACTIONS.get((args.action, getattr(args, 'verb', None)))
    if command == 'STORE FORMAT CONFIRM' and not args.confirm:
        raise ValueError('store format erases every file; pass --confirm')
    log_dir = private_path(ROOT / '.local' / 'volumes')
    log_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    # Hash packs before the transfer session starts, so its idle timeout cannot expire meanwhile.
    digest = digest_file(args.file) if args.action in ('terrain-write', 'terrain-verify') else None
    with UsbConnection(port, log_dir / f'usb-{time.time_ns()}.log') as connection:
        if command:
            reply = connection.terminal_command(command)
            if reply['status'] != 'OK':
                raise RuntimeError(f'{command}: {reply["status"]} {reply["data"]}')
            return {'status': reply['data']}
        if args.action == 'trace-pull':
            from cycling_devtools.device import trace_media

            return trace_media.pull(connection, args.name)
        transfer = open_session(connection)
        try:
            result = in_session(args, transfer, digest)
        finally:
            transfer.call('end')
        if changes_today(args):
            # VANA reads today's workout once; one the host changed under it
            # is read again now, as `cycling workout-load` has it read.
            reply = connection.terminal_command('WORKOUT LOAD')
            result['today'] = f'{reply["status"]} {reply["data"]}'.rstrip()
        return result


def changes_today(args):
    """Whether this FILES action can change today's workout."""
    if args.action != 'files':
        return False
    return args.verb == 'format' or (args.verb in ('put', 'delete') and args.name == TODAY_WORKOUT)


def in_session(args, transfer, digest):
    if args.action == 'inspect':
        return inspect(transfer)
    if args.action == 'terrain-write':
        return terrain_write(transfer, args.file, args.tag, not args.restart, args.verify, args.force, digest)
    if args.action == 'terrain-verify':
        return terrain_verify(transfer, args.file, digest)
    if args.action == 'files':
        if args.verb == 'list':
            return files_list(transfer)
        if args.verb == 'put':
            return files_put(transfer, args.name, args.path)
        if args.verb == 'get':
            return files_get(transfer, args.name, args.path)
        if args.verb == 'delete':
            transfer.call('files_delete', payload=args.name.encode())
            return {'deleted': args.name}
        if args.verb == 'format':
            if not args.confirm:
                raise ValueError('files format erases every file; pass --confirm')
            transfer.call('files_format', int.from_bytes(os.urandom(8), 'little'))
            return {'formatted': True}
    if args.action == 'store':
        if args.verb == 'list':
            return store_list(transfer, args.directory)
        if args.verb == 'get':
            return store_get(transfer, args.name, args.path)
        if args.verb == 'delete':
            transfer.call('store_delete', payload=args.name.encode())
            return {'deleted': args.name}
    raise AssertionError(args.action)


def main():
    parser = Parser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    add_port_argument(parser)
    actions = parser.add_subparsers(dest='action', required=True)
    actions.add_parser('inspect', help='volume table, terrain pack and file store')
    actions.add_parser('init', help='write the default volume table over a blank or lost region')
    write = actions.add_parser('terrain-write', help='install a terrain pack from a file (resumable)')
    write.add_argument('file', type=Path)
    write.add_argument('--tag', required=True, help='pack format tag, up to 16 ASCII characters')
    write.add_argument('--verify', action='store_true', help='read every sector back afterwards')
    write.add_argument('--restart', action='store_true', help='rewrite from the start instead of resuming')
    write.add_argument('--force', action='store_true', help='rewrite even if this pack is installed')
    verify = actions.add_parser('terrain-verify', help='compare the installed pack with a file')
    verify.add_argument('file', type=Path)
    files = actions.add_parser('files', help='list, put, get, delete or format FILES')
    verbs = files.add_subparsers(dest='verb', required=True)
    verbs.add_parser('list')
    put = verbs.add_parser('put')
    put.add_argument('name')
    put.add_argument('path', type=Path)
    get = verbs.add_parser('get')
    get.add_argument('name')
    get.add_argument('path', type=Path)
    delete = verbs.add_parser('delete')
    delete.add_argument('name')
    fmt = verbs.add_parser('format')
    fmt.add_argument('--confirm', action='store_true')
    store = actions.add_parser('store', help='list, get or delete files in STORE, or erase it')
    verbs = store.add_subparsers(dest='verb', required=True)
    listing = verbs.add_parser('list')
    listing.add_argument('directory', nargs='?', default='', help='a prefix ending in /, such as traces/')
    get = verbs.add_parser('get')
    get.add_argument('name')
    get.add_argument('path', type=Path)
    delete = verbs.add_parser('delete')
    delete.add_argument('name')
    fmt = verbs.add_parser('format', help='erase every file and start an empty store')
    fmt.add_argument('--confirm', action='store_true')
    pull = actions.add_parser(
        'trace-pull',
        help='pull a ride trace from STORE into .local/traces/',
    )
    pull.add_argument('name', nargs='?', help='the trace, such as 000042-1a2b3c4d.trace; the newest by default')
    pull.add_argument(
        '--json',
        action='store_true',
        help='print only the result, one JSON document, without the marks listed after it; a failure is {"error"}',
    )
    pull.add_argument(
        '--copy-only',
        action='store_true',
        help='copy the trace and judge nothing; `cargo dev device trace pull` judges it where it runs',
    )
    args = parser.parse_args()
    for path in (getattr(args, 'file', None),):
        if path is not None and not path.is_file():
            parser.error(f'{path} is not a file')
    if args.action == 'trace-pull':
        return pull_trace(args, parser)
    result = run(args, selected_port(parser, args.port))
    print(json.dumps(result, indent=2))
    if isinstance(result, dict) and (problems := lost(result, result.get('path', getattr(args, 'path', None)))):
        raise SystemExit(problems)


def lost(result, path):
    """What the device could not read back for `result`, in one message, or None."""
    problems = [f'the device lost {h["records"]} record(s) from record {h["record"]}' for h in result.get('holes', [])]
    if 'incomplete' in result:
        problems.append(f'a sector read failed at record {result["incomplete"]["record"]}, so the pull stopped there')
    if not problems:
        return None
    return f'{result["name"]}: {"; ".join(problems)}; {path} holds the {result["records"]} records that read back'


def pull_trace(args, parser):
    """The result is the one document on stdout, naming a lost record as its "error". Without --json the marks
    follow on stderr and a failure is raised; with it a failure is {"error": ...} and exit status 2, as for the
    trace commands."""
    port = selected_port(parser, args.port)
    try:
        result = run(args, port)
    except Exception as error:
        if not args.json:
            raise
        result = {'error': str(error) or type(error).__name__}
    else:
        if problems := lost(result, result['path']):
            result['error'] = problems
    finish_pull(result, args.json, judge=not args.copy_only)


def finish_pull(result, as_json, judge=True):
    """Judge a copied trace on this machine, then print the result as `cycling trace pull` does."""
    from cycling_devtools.device import trace_media

    if judge and 'path' in result:
        try:
            trace_media.judge(result)
        except Exception as error:
            if not as_json:
                raise
            result['error'] = str(error) or type(error).__name__
    if not as_json and (bug := trace_media.recording_bug(result)):
        print(bug, file=sys.stderr)
    print(json.dumps(result, indent=2))
    if not as_json and 'marks' in result:
        print(trace_media.marks_text(result['marks']), file=sys.stderr)
    if 'error' in result:
        raise SystemExit(2 if as_json else result['error'])


class Parser(argparse.ArgumentParser):
    """Under --json a usage error is one {"error": ...} document too, with argparse's exit status 2."""

    def error(self, message):
        if '--json' not in sys.argv[1:]:
            super().error(message)
        print(json.dumps({'error': message}, indent=2))
        raise SystemExit(2)


if __name__ == '__main__':
    main()
