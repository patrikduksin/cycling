"""Download the device's stored traces over Wi-Fi as the phone app does.

    cycling traces-wifi                   # the newest trace before this session's
    cycling traces-wifi 000147-927348ac.trace --offset 1000000 --length 300000

Over USB it opens a phone session on the home network (`PHONE START HOME`). Over
HTTP it lists `/api/traces` and times the answer: the list names every trace at
once, with a size only for those the device has read through this boot. It
downloads one trace whole in pieces of `--piece` bytes with `?offset=&length=`,
the way the phone resumes, waiting out each 503's Retry-After, and checks each
piece's Content-Length and X-Trace-Size. Then it lists again for the size the
device now gives, reads one range (`--offset`, `--length`), an offset past the
end (416) and a name that is not there (404), and closes the session.

The file, the range and report.json (the lists, sizes, SHA-256s and timings) go
to .local/tests/traces-wifi-<time>/. Compare the file with `cycling trace pull`.
This machine must be on the same network as the device.
"""

import argparse
import hashlib
import json
import time
import urllib.error
import urllib.request
from pathlib import Path

from cycling_devtools.connectivity.screens import check, session
from cycling_devtools.device.port import add_port_argument, selected_port
from cycling_devtools.terminal.usb import UsbConnection
from cycling_devtools.workspace import ROOT

HTTP_TIMEOUT_S = 60
PIECE = 256 * 1024


def fetch(base, token, path):
    """The status, headers and raw body of one GET."""
    request = urllib.request.Request(base + path, headers={'X-Session': token})
    try:
        with urllib.request.urlopen(request, timeout=HTTP_TIMEOUT_S) as response:
            return response.status, dict(response.headers), response.read()
    except urllib.error.HTTPError as error:
        return error.code, dict(error.headers), error.read()


def listing(base, token):
    """The status, the traces and the seconds to the first full answer, past any 503's Retry-After."""
    asked = time.monotonic()
    while True:
        status, headers, body = fetch(base, token, '/api/traces')
        if status != 503:
            break
        time.sleep(int(headers.get('Retry-After', '2')))
    traces = json.loads(body)['traces'] if status == 200 else None
    return status, traces, round(time.monotonic() - asked, 2)


def download(base, token, name, piece, report):
    """The whole trace `name`, read in pieces from the offset already held."""
    have = bytearray()
    size = None
    retries = {}
    started = time.monotonic()
    while size is None or len(have) < size:
        status, headers, body = fetch(base, token, f'/api/traces/{name}?offset={len(have)}&length={piece}')
        if status == 503:
            error = json.loads(body).get('error', '?')
            retries[error] = retries.get(error, 0) + 1
            time.sleep(int(headers.get('Retry-After', '2')))
            continue
        check(report, f'piece at {len(have)}', status == 200, status)
        check(report, f'length at {len(have)}', int(headers['Content-Length']) == len(body), headers)
        size = int(headers['X-Trace-Size']) if size is None else size
        if not body:
            break
        have += body
    report['download'] = {
        'name': name,
        'bytes': len(have),
        'sha256': hashlib.sha256(have).hexdigest(),
        'seconds': round(time.monotonic() - started, 1),
        'retries': retries,
    }
    return bytes(have)


def run(port, directory, args):
    report = {'checks': [], 'ok': False}
    connection = UsbConnection(port, directory / 'usb.bin').__enter__()
    try:
        base, token = session(connection)
        status, listed, report['list_seconds'] = listing(base, token)
        check(report, 'traces listed', status == 200, status)
        report['traces'] = listed
        closed = [trace for trace in listed if not trace['open']]
        name = args.name or (closed[0]['name'] if closed else None)
        check(report, 'a trace to download', name is not None, listed)
        whole = download(base, token, name, args.piece, report)
        (directory / name).write_bytes(whole)
        _, report['traces_after'], _ = listing(base, token)
        listed_size = next(trace.get('size') for trace in report['traces_after'] if trace['name'] == name)
        check(report, 'the size the list gave', len(whole) == listed_size, (len(whole), listed_size))

        status, headers, part = fetch(base, token, f'/api/traces/{name}?offset={args.offset}&length={args.length}')
        check(report, 'a range', status == 200 and part == whole[args.offset : args.offset + args.length], status)
        (directory / f'{name}.range').write_bytes(part)
        report['range'] = {
            'offset': args.offset,
            'bytes': len(part),
            'sha256': hashlib.sha256(part).hexdigest(),
            'size': int(headers['X-Trace-Size']),
        }
        status, _, _ = fetch(base, token, f'/api/traces/{name}?offset={len(whole) + 1}')
        check(report, 'an offset past the end', status == 416, status)
        status, _, _ = fetch(base, token, '/api/traces/000000-00000000.trace')
        check(report, 'a name that is not there', status == 404, status)
        report['ok'] = True
    finally:
        try:
            connection.terminal_command('PHONE STOP')
        finally:
            connection.__exit__(None, None, None)
        (directory / 'report.json').write_text(json.dumps(report, indent=2) + '\n')
        print(json.dumps(report, indent=2))
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    add_port_argument(parser)
    parser.add_argument('name', nargs='?', help='a trace in traces/, such as 000147-927348ac.trace')
    parser.add_argument('--offset', type=int, default=100_000)
    parser.add_argument('--length', type=int, default=50_000)
    parser.add_argument('--piece', type=int, default=PIECE)
    parser.add_argument('--output', type=Path, default=ROOT / '.local/tests' / f'traces-wifi-{int(time.time())}')
    args = parser.parse_args()
    port = selected_port(parser, args.port)
    args.output.mkdir(parents=True, exist_ok=False, mode=0o700)
    try:
        return run(port, args.output, args)
    except (AssertionError, OSError, RuntimeError, TimeoutError, KeyError, ValueError) as error:
        print(str(error))
        return 1


if __name__ == '__main__':
    raise SystemExit(main())
