import os
import subprocess
import sys

from cycling_devtools.workspace import ROOT

PYTHON = {
    'remote': (
        'cycling_devtools.device.browser_bridge',
        "a device plugged into a visitor's browser at cycling.computer/connect as a local port: remote <code> [-- <cmd>]",
    ),
    'flasher': (
        'cycling_devtools.device.flasher_cli',
        'info|read ADDR SIZE PATH|verify ADDR PATH|reboot on any ESP32, here or through the page',
    ),
}
FIRMWARE = ('backup', 'flash', 'flash-image', 'rollback', 'stock', 'stock-select')


def usage():
    rows = [f'  {name:<13} {help}' for name, (_, help) in PYTHON.items()]
    rows.append(f'  {" ".join(FIRMWARE)}')
    rows.append(f'  {"":<13} through the page with CYCLING_FLASHER set')
    return (
        'usage: cycling <task> [args...]\n\n'
        'The cycling remote USB bridge (packages/web/src/Usb/README.md). Run console and local operations with cargo dev.\n\n'
        + '\n'.join(rows)
    )


def take_device(args, env):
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
    if args[:1] == ['--']:
        args = args[1:]
    env = dict(os.environ)
    os.chdir(ROOT)
    if name in PYTHON:
        os.execve(sys.executable, [sys.executable, '-m', PYTHON[name][0], *args], env)
    if name not in FIRMWARE:
        print(f'cycling: unknown task {name!r}\n\n{usage()}', file=sys.stderr)
        return 2
    if not env.get('CYCLING_FLASHER'):
        print(f'Use cargo dev {name} for a local device', file=sys.stderr)
        return 2
    args = take_device(args, env)
    if name == 'flash':
        build = ['cargo', 'dev', 'build', *(['--release'] if '--release' in args else [])]
        args = [arg for arg in args if arg != '--release']
        if code := subprocess.run(build, env=env).returncode:
            return code
    module = 'cycling_devtools.device.firmware'
    os.execve(sys.executable, [sys.executable, '-m', module, 'flash' if name == 'flash-image' else name, *args], env)


if __name__ == '__main__':
    sys.exit(main())
