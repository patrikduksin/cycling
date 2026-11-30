# Device development tools

This Python package owns host access to firmware, private captures and scenario
execution. Use the `cycling` tasks (`cycling` lists them; [cli.py](src/cycling_devtools/cli.py)
defines them). Tools run in this
package's locked uv environment (`uv run --project tools/devtools --locked`),
which also provides esptool, pytest and ruff. The Bluetooth tasks
(`ble-http`, `ble-security`) instead use system Python for the
distribution's D-Bus and GLib bindings, with the source tree on `PYTHONPATH`.

Device access follows the [C606 skill](../../.agents/skills/c606/SKILL.md);
[device/port.py](src/cycling_devtools/device/port.py) implements its port selection.

## Where behavior lives

| Module | Owns |
| --- | --- |
| `device/` | Port discovery for the browser bridge, its protected flash operations and MMC maintenance. Flash safety checks stay beside the operation they protect. |
| `terminal/` | No-reset USB access, the device lock, command framing and logs |
| `connectivity/` | Bluetooth link checks (`ble-http`, `ble-security`) |
| `workspace.py` | Checkout location and the rule that private evidence stays inside ignored `.local/` |

Imports name the owning module; package initializers do not re-export symbols.
Moving a tool must not change its device lock or the location of existing
backups and credentials.

## Run and test

```sh
cargo dev             # device ops, then the tasks still here
cycling harness recipes
cycling fmt      # applies ruff format
uv run --project tools/devtools --locked pytest -q -n auto tools/devtools
```

No gate runs these tests: the tools are being ported to `cargo dev`
([tools/xtask](../xtask/src/main.rs)), and each port brings its tests with it.

Modules without a task run as
`uv run --project tools/devtools --locked python -m cycling_devtools.<module>`.
Tests use fake transports and temporary files and keep coverage for protected
flash, uncertain writes, backup verification and ride export/reclaim.

