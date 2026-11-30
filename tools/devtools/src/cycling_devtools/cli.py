"""The dev shell puts `cycling` on PATH (nix/shell.nix) and starts it in the locked
tools/devtools environment, so devtools steps call `python -m` directly. A task
is shell steps run in order; arguments reach the last one as "$@" unless a step
names them itself. `needs` run first, side by side, each line prefixed.
"""

import os
import subprocess
import sys
from dataclasses import dataclass

from cycling_devtools.workspace import ROOT

DEV = 'python -m cycling_devtools.'
# The terrain pack builder has its own environment (osmium, numpy, tifffile).
TERRAIN = 'uv run --project tools/terrain --locked'
# BlueZ tools need the distribution's D-Bus and GLib bindings, which only the
# system Python provides; they use the source tree instead of the uv environment.
SYSTEM_PYTHON = 'PYTHONPATH=tools/devtools/src /usr/bin/python3 -m cycling_devtools.'
TRACE = 'bash tools/simulator/trace.sh'
FUZZ = 'cargo run -q -p shell-simulator --locked --no-default-features --bin fuzz --'
PRIMARY_CHECKOUT_RIDE_TRACES = (
    '"$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")/.local/ride-trace"'
)


@dataclass(frozen=True)
class Task:
    name: str
    help: str
    steps: tuple[str, ...] = ()
    needs: tuple[str, ...] = ()
    alias: str | None = None
    takes_device: bool = False


def task(name, help, *steps, needs=(), alias=None, takes_device=False):
    return Task(name, help, steps, tuple(needs), alias, takes_device)


TASKS = [
    task(
        'build',
        "Build a device's firmware and its application image; --variant NAME adds a [build].variants image",
        'cargo dev build',
        takes_device=True,
    ),
    task(
        'build-maintenance',
        'Build the MMC maintenance image (binary USB protocol, no console) into .local/cycling.bin',
        'cargo dev build --variant maintenance',
        takes_device=True,
    ),
    task(
        'devices',
        "With --check, compare the attached unit's FITTED reply with its devices/*/device.toml",
        f'{DEV}devices',
        takes_device=True,
    ),
    task(
        'stack-frames',
        "Report a firmware ELF's largest stack frames against its device's stack-frames.toml; --suggest prints new budgets",
        'cargo dev stack-frames',
        takes_device=True,
    ),
    task(
        'fmt',
        'Format Rust, Python and web code',
        'cargo fmt --all',
        'ruff format tools/devtools',
        f'{TERRAIN} ruff format tools/terrain',
        'bun install --frozen-lockfile --silent',
        'bun run format',
    ),
    task(
        'check-firmware',
        "cargo check of a device's firmware for its target, without the link",
        'cargo dev check-firmware',
    ),
    task('terrain', 'Build, validate or trace offline terrain packs (docs/terrain.md)', f'{TERRAIN} cycling-terrain'),
    task(
        'backup',
        'Browser bridge only, else cargo dev backup: Read and verify a private full-flash backup from stock',
        f'{DEV}device.firmware backup',
        takes_device=True,
    ),
    task(
        'flash',
        'Browser bridge only, else cargo dev flash: Flash cycling into the inactive A/B slot, boot it, and reselect the old slot if its console stays silent',
        f'{DEV}device.firmware flash',
        needs=['build'],
        takes_device=True,
    ),
    task(
        'flash-maintenance',
        'Browser bridge only, else cargo dev flash-maintenance: Build the MMC maintenance image and flash it into the inactive slot as flash does',
        f'{DEV}device.firmware flash',
        needs=['build-maintenance'],
        takes_device=True,
    ),
    task(
        'flash-image',
        'Browser bridge only, else cargo dev flash-image: Flash the already built .local/cycling.bin like flash does, without building (device hosts receive images)',
        f'{DEV}device.firmware flash',
        takes_device=True,
    ),
    task(
        'device',
        'Run a device task on CYCLING_DEVICE_HOST, the machine with the C606 (device flash builds here, flashes there)',
        f'{DEV}device.remote',
        takes_device=True,
    ),
    task(
        'rollback',
        'Browser bridge only, else cargo dev rollback: Boot the previous cycling image in the other A/B slot after validating it',
        f'{DEV}device.firmware rollback',
        takes_device=True,
    ),
    task(
        'stock',
        'Browser bridge only, else cargo dev stock: Restore the complete verified 16 MiB stock backup (confirmation required; cycling rides and settings are lost)',
        f'{DEV}device.firmware stock',
        takes_device=True,
    ),
    task(
        'stock-select',
        'Browser bridge only, else cargo dev stock-select: Boot stock in slot A without rewriting flash, while slot A still holds the verified stock image',
        f'{DEV}device.firmware stock-select',
        alias='boot-stock',
        takes_device=True,
    ),
    task(
        'monitor',
        'Browser bridge only, else cargo dev monitor: Read USB logs without resetting the device',
        f'{DEV}device.firmware monitor',
        takes_device=True,
    ),
    task(
        'flasher',
        "Ask any ESP32 esptool detects, here or through a visitor's page: flasher info|read ADDR SIZE PATH|verify ADDR PATH|reboot",
        f'{DEV}device.flasher_cli',
    ),
    task(
        'remote',
        "Use a device plugged into a visitor's browser at cycling.computer as a local port: remote <code> [-- <cmd>]",
        f'{DEV}device.browser_bridge',
    ),
    task('wifi-setup', 'Save current NetworkManager Wi-Fi credentials privately', f'{DEV}connectivity.wifi setup'),
    task(
        'ride-export',
        'Export the complete read-only ride prefix as private raw, JSON and GPX files',
        f'{DEV}rides.export',
    ),
    task(
        'ride-clear',
        'Clear the owned ride journal after verifying a named complete export',
        f'{DEV}rides.clear',
    ),
    task(
        'time-sync',
        "Browser bridge only, else cargo dev time-sync: Set the device clock from this machine's clock and read it back (flash does this after it boots)",
        f'{DEV}terminal.time_sync',
    ),
    task(
        'workout-load',
        "Put a workout JSON file on the device as today's workout, which Home's WORKOUT starts (--dry-run prints the file)",
        f'{DEV}workouts.load',
    ),
    task(
        'ble-http',
        'Send HTTP requests over the bonded, encrypted Bluetooth link as the phone does: ble-http GET /api/status',
        f'{SYSTEM_PYTHON}connectivity.ble_http',
    ),
    task(
        'ble-security',
        'Check the phone link refuses unbonded access: ble-security refused | pair [--forget-first] | served | notified',
        f'{SYSTEM_PYTHON}connectivity.ble_security',
    ),
    task(
        'ble-simulator',
        'Advertise deterministic HRS and CSC fixtures from this laptop',
        f'{SYSTEM_PYTHON}connectivity.ble_sensor_sim',
    ),
    task(
        'logs',
        'Capture private JSON logs without resetting; send optional commands once',
        'cargo dev logs',
    ),
    task(
        'backtrace',
        'Decode code addresses in device logs (files or stdin) against .local/cycling.elf',
        'cargo dev backtrace',
    ),
    task('terminal', 'Run a command or open the interactive no-reset USB terminal', 'cargo dev terminal'),
    task(
        'fuzz',
        'Random rides, faults and button presses in the twin, each session reproducible from its seed; '
        'findings go to .local/fuzz ([--minutes N | --seed S | --seeds A-B | --fixed] [--jobs N])',
        f'{FUZZ} --corpus {PRIMARY_CHECKOUT_RIDE_TRACES} --out .local/fuzz',
    ),
    task(
        'corpus',
        "Replay the private corpus's 10 newest real rides (--all for every one) under this build: a stop is "
        'printed for the review, a panic or broken invariant fails',
        f'{DEV}corpus',
    ),
    task(
        'redraw-probe',
        'Report how much of the screen each page changes from frame to frame under a sensor feed: redraw-probe [seconds] [case filter]',
        'cargo run -q -p shell-simulator --locked --no-default-features --bin redraw-probe --',
    ),
    task(
        'trace',
        'Read a ride trace as text, or one JSON document with --json: summary, timeline, find, otlp, replay, '
        'diff <a> <b>, cut, shrink, dump, undump (--help; skill: ride-trace); upgrade <trace>... brings private traces '
        "to this format; nightly [--install] pulls and checks the day's rides; pull [file] copies the newest or a named "
        'device trace into .local/traces/ and checks it replays faithfully under the build that recorded it',
        f'{TRACE} trace',
    ),
    task(
        'replay',
        'Replay a ride trace under this build, stopping where it leaves the recorded world: replay <trace> '
        '--from T --to T [--mode auto|faithful|changed] [--model] [--set T:<kind>=drop|<hex>] [--against REV]',
        f'{TRACE} replay',
    ),
    task(
        'bundle',
        'One file a failure replays from on any machine: bundle <trace> [--out FILE] packs the trace, its TERRAIN '
        "pack and its build's source tree; bundle run <file> rebuilds that build and says whether it reproduced",
        f'{DEV}bundle',
    ),
    task(
        'harness',
        'Run a named or structured C606/virtual harness scenario and return compact JSON',
        f'{DEV}harness.runner',
    ),
    task(
        'screenshot',
        'Save the next frame pushed to the C606 panel as a PNG; --scale 2, --press BUTTON',
        f'{DEV}harness.screenshot',
    ),
    task(
        'latency',
        'Time button press to finished frame on the C606 and the idle frame rate; --press, --setup',
        f'{DEV}harness.latency',
    ),
    task(
        'volumes',
        'Inspect the MMC volume table, terrain pack and file store (inspect|init|terrain-write|terrain-verify|files|store)',
        f'{DEV}device.volumes',
    ),
    task(
        'terrain-write',
        'Install a terrain pack file into the MMC TERRAIN volume, resumable, with --verify readback',
        f'{DEV}device.volumes terrain-write',
    ),
    task(
        'terrain-verify',
        'Compare the installed TERRAIN pack with a file, chunk by chunk on the device',
        f'{DEV}device.volumes terrain-verify',
    ),
    task(
        'files',
        'List, put, get, delete or format files in the MMC FILES store (list|put name path|get name path|delete name|format --confirm)',
        f'{DEV}device.volumes files',
    ),
    task(
        'format',
        "Report what each of VANA's stores holds; --confirm erases rides, settings and files and restarts the device",
        'cargo dev format',
    ),
    task(
        'store',
        'List, get or delete files in the MMC STORE, such as ride traces, or erase it (list [dir/]|get name path|delete name|format --confirm)',
        f'{DEV}device.volumes store',
    ),
    task(
        'mmc-maintenance',
        'Back up or explicitly write MMC using the dedicated maintenance image',
        f'{DEV}device.mmc_maintenance',
    ),
    task(
        'device-port',
        "Browser bridge only, else cargo dev device-port: Resolve the backed-up C606's current USB port without opening it",
        f'{DEV}device.port',
    ),
]
BY_NAME = {t.name: t for t in TASKS} | {t.alias: t for t in TASKS if t.alias}


def bash(step, task, args, last):
    """argv for one step; the last step gets the task's arguments unless it places them itself."""
    script = f'{step} "$@"' if last and '$1' not in step and '"$@"' not in step else step
    return ['bash', '-c', script, f'cycling {task.name}', *args]


def environment():
    """The steps' environment: no ambient PYTHONPATH shadows the locked uv environment, and
    VIRTUAL_ENV goes so nested `uv run --project` calls pick their own project."""
    return {k: v for k, v in os.environ.items() if k not in {'PYTHONPATH', 'VIRTUAL_ENV'}}


def run(task, args=(), env=None, replace=False):
    """Run needs, then steps in order. With replace, the last step takes over this process,
    so an interactive tool gets the terminal and its signals directly."""
    env = environment() if env is None else env
    if code := run_side_by_side(task.needs, env):
        return code
    for i, step in enumerate(task.steps):
        argv = bash(step, task, args, last=i == len(task.steps) - 1)
        if replace and i == len(task.steps) - 1:
            os.chdir(ROOT)
            os.execvpe('bash', argv, env)
        if code := subprocess.run(argv, cwd=ROOT, env=env).returncode:
            return code
    return 0


def run_side_by_side(names, env):
    """One need runs in the foreground; several run in parallel with prefixed output."""
    if not names:
        return 0
    if len(names) == 1:
        return run(BY_NAME[names[0]], env=env)
    import threading
    from concurrent.futures import ThreadPoolExecutor

    lock = threading.Lock()

    def prefixed(name):
        process = subprocess.Popen(
            [sys.executable, '-m', 'cycling_devtools.cli', name],
            cwd=ROOT,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            errors='replace',
        )
        for line in process.stdout:
            with lock:
                print(f'[{name}] {line}', end='', flush=True)
        return process.wait()

    with ThreadPoolExecutor(len(names)) as pool:
        codes = list(pool.map(prefixed, names))
    return next((code for code in codes if code), 0)


def take_device(args):
    rest, device = [], None
    items = iter(args)
    for arg in items:
        if arg == '--device':
            device = next(items, None)
            if not device:
                raise ValueError('--device needs a name from devices/<name>/device.toml')
        elif arg.startswith('--device='):
            device = arg.removeprefix('--device=')
        else:
            rest.append(arg)
    return rest, device


def usage():
    width = max(len(t.name) for t in TASKS)
    rows = [f'  {t.name:<{width}}  {t.help}' + (f' (alias: {t.alias})' if t.alias else '') for t in TASKS]
    return 'usage: cycling <task> [args...]\n\ntasks:\n' + '\n'.join(rows)


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    if not argv or argv[0] in {'-h', '--help', 'help'}:
        print(usage())
        return 0
    name, args = argv[0], argv[1:]
    # `mise run task -- args` habit: a leading -- separates nothing here.
    if args[:1] == ['--']:
        args = args[1:]
    if name not in BY_NAME:
        print(f'cycling: unknown task {name!r}\n\n{usage()}', file=sys.stderr)
        return 2
    task, env = BY_NAME[name], environment()
    if task.takes_device:
        try:
            args, device = take_device(args)
        except ValueError as error:
            print(f'cycling {name}: {error}', file=sys.stderr)
            return 2
        if device:
            env['CYCLING_DEVICE'] = device
    return run(task, args, env=env, replace=True)


if __name__ == '__main__':
    sys.exit(main())
