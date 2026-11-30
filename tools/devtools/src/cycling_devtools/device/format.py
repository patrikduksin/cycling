"""Report what each of VANA's stores holds, or format them all.

    cycling format            every store: current, blank, foreign or unusable
    cycling format --confirm  erase the rides, the traces, the files and the settings, then wait for the restart

A store written by another firmware version reads `foreign`: the device keeps it and offers FORMAT on its
screen at boot. `--confirm` runs the same wipe from here, foreign data or not. It keeps the terrain pack
under a volume table of this version, unless the pack itself is of another version; any other table is
replaced, and the pack goes with it.
"""

import argparse
import contextlib
import json
import time

from cycling_devtools.device.port import DiscoveryError, add_port_argument, select_port, selected_port
from cycling_devtools.terminal.usb import UsbConnection, reply_fields
from cycling_devtools.workspace import ROOT, private_path

RESTART_S = 120
BEFORE_RESTART = ('running', 'done')


def reopen(port, directory, label, deadline=20):
    """Retry only opening a new read-only session, never replay a prior command.

    Without an explicit `port`, every attempt discovers the C606 again: a power
    cycle can renumber its tty.
    """
    stop = time.monotonic() + deadline
    attempt = 0
    while True:
        attempt += 1
        entered = False
        try:
            connection = UsbConnection(select_port(port), directory / f'{label}-{attempt}.bin')
            connection.__enter__()
            entered = True
            reply = connection.terminal_command('INFO')
            if reply.get('id') == 0 and reply['status'] == 'INVALID':
                # After a reset the device rejects the line the reset cut off, and
                # that id-0 reply answers the first request. INFO only reads.
                reply = connection.terminal_command('INFO')
            if reply['status'] != 'OK':
                raise AssertionError(f'terminal rejected request: {reply["status"]}')
            return connection
        except OSError, RuntimeError, TimeoutError, DiscoveryError:
            if entered:
                connection.__exit__(None, None, None)
            if time.monotonic() >= stop:
                raise
            time.sleep(0.25)


def poll_across_resets(connection, port, directory, label, seconds, probe):
    """Poll until `probe` is done, reconnecting whenever the C606 resets and the session drops.

    `probe` returns (done, observation). Gives up `seconds` after the start
    with the last observation.
    """
    deadline = time.monotonic() + seconds
    attempt = 0
    last = None
    while True:
        try:
            done, last = probe(connection)
            if done:
                return connection, last
        except OSError, RuntimeError, TimeoutError:
            connection.__exit__(None, None, None)
            attempt += 1
            connection = reopen(port, directory, f'{label}-{attempt}', max(deadline - time.monotonic(), 0))
        if time.monotonic() >= deadline:
            raise TimeoutError(f'{label}: gave up after {seconds} s: {last}')
        time.sleep(0.5)


def stores(reply):
    if reply['status'] != 'OK':
        raise RuntimeError(f'FORMAT: {reply["status"]} {reply["data"]}')
    return reply_fields(reply['data'])


def health(connection):
    return stores(connection.terminal_command('FORMAT'))


def finished(connection):
    reply = connection.terminal_command('FORMAT')
    if reply['status'] == 'BUSY':
        # On USB the software reset ends in charging standby, which answers BUSY until woken.
        if reply_fields(connection.terminal_command('COMPANION')['data']).get('startup') == 'charging':
            connection.terminal_command('POWER WAKE')
        return False, {'state': 'busy', 'reply': reply['data']}
    held = stores(reply)
    if held['state'] == 'failed':
        return True, held
    return held['state'] not in BEFORE_RESTART and 'unread' not in held.values(), held


def wipe(port, log_dir):
    with contextlib.ExitStack() as opened:
        connection = opened.enter_context(UsbConnection(port, log_dir / f'usb-{time.time_ns()}.log'))
        reply = connection.terminal_command('FORMAT CONFIRM')
        if reply['status'] != 'ACCEPTED':
            raise RuntimeError(f'FORMAT CONFIRM: {reply["status"]} {reply["data"]}')
        connection, after = poll_across_resets(connection, port, log_dir, 'format', RESTART_S, finished)
        opened.push(connection)
    if after['state'] == 'failed':
        raise RuntimeError('the wipe failed; power the device off and on, then format again')
    left = sorted(name for name, value in after.items() if value == 'foreign')
    if left:
        raise RuntimeError(f'still not formatted after the restart: {", ".join(left)}')
    return after


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    add_port_argument(parser)
    parser.add_argument(
        '--confirm', action='store_true', help='erase the rides, the traces, the settings and the files'
    )
    args = parser.parse_args(argv)
    port = selected_port(parser, args.port)
    log_dir = private_path(ROOT / '.local' / 'volumes')
    log_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    if args.confirm:
        result = wipe(port, log_dir)
    else:
        with UsbConnection(port, log_dir / f'usb-{time.time_ns()}.log') as connection:
            result = health(connection)
    print(json.dumps(result, indent=2))


if __name__ == '__main__':
    try:
        main()
    except (OSError, RuntimeError, ValueError, TimeoutError) as error:
        raise SystemExit(str(error)) from None
