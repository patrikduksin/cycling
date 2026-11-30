"""`cycling`: the tasks of the `cycling remote` USB bridge, which go away with the web rewrite.

Every other device op is `cargo dev <op>`. Behind the bridge (CYCLING_FLASHER set) the
firmware tasks reach the chip through the visitor's page in this Python; without it
they run as `cargo dev`. The console tasks are `cargo dev` either way: it opens
CYCLING_PORT, the bridge's pty, like a local tty.
"""

import os
import subprocess
import sys

from cycling_devtools.workspace import ROOT

PYTHON = {
    'remote': (
        'cycling_devtools.device.browser_bridge',
        "a device plugged into a visitor's browser at cycling.computer as a local port: remote <code> [-- <cmd>]",
    ),
    'flasher': (
        'cycling_devtools.device.flasher_cli',
        'info|read ADDR SIZE PATH|verify ADDR PATH|reboot on any ESP32, here or through the page',
    ),
}
# Each bridged firmware task and the firmware.py action it runs.
FIRMWARE = {
    'backup': 'backup',
    'flash': 'flash',
    'flash-image': 'flash',
    'rollback': 'rollback',
    'stock': 'stock',
    'stock-select': 'stock-select',
}
CONSOLE = ('terminal', 'logs', 'monitor', 'time-sync', 'device-port')


def usage():
    rows = [f'  {name:<13} {help}' for name, (_, help) in PYTHON.items()]
    rows.append(f'  {" ".join(FIRMWARE)}')
    rows.append(f'  {"":<13} through the page when CYCLING_FLASHER is set, else cargo dev')
    rows.append(f'  {" ".join(CONSOLE)}')
    rows.append(f'  {"":<13} cargo dev, on CYCLING_PORT')
    return (
        'usage: cycling <task> [args...]\n\n'
        'The cycling remote USB bridge (web/README.md) until the web rewrite; every other op is cargo dev.\n\n'
        + '\n'.join(rows)
    )


def take_device(args, env):
    """--device NAME becomes CYCLING_DEVICE, which firmware.py and cargo dev build read."""
    rest, items = [], iter(args)
    for arg in items:
        if arg == '--device':
            env['CYCLING_DEVICE'] = next(items, '')
        elif arg.startswith('--device='):
            env['CYCLING_DEVICE'] = arg.removeprefix('--device=')
        else:
            rest.append(arg)
    return rest


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    if not argv or argv[0] in {'-h', '--help', 'help'}:
        print(usage())
        return 0
    name, args = argv[0], argv[1:]
    env = dict(os.environ)
    os.chdir(ROOT)
    if name in PYTHON:
        os.execve(sys.executable, [sys.executable, '-m', PYTHON[name][0], *args], env)
    if name in CONSOLE or (name in FIRMWARE and not env.get('CYCLING_FLASHER')):
        os.execvpe('cargo', ['cargo', 'dev', name, *args], env)
    if name not in FIRMWARE:
        print(f'cycling: unknown task {name!r}\n\n{usage()}', file=sys.stderr)
        return 2
    args = take_device(args, env)
    if name == 'flash':
        build = ['cargo', 'dev', 'build', *(['--release'] if '--release' in args else [])]
        args = [arg for arg in args if arg != '--release']
        if code := subprocess.run(build, env=env).returncode:
            return code
    module = 'cycling_devtools.device.firmware'
    os.execve(sys.executable, [sys.executable, '-m', module, FIRMWARE[name], *args], env)


if __name__ == '__main__':
    sys.exit(main())
