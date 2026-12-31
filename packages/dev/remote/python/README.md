# Bridge tools

The Python behind the `cycling remote` USB bridge ([web/README](../../../web/src/Usb/README.md)). Every other device op is `cargo dev`
([device](../../src/device/lib.rs)).

The dev shell's `cycling` command runs [cli.py](src/cycling_devtools/cli.py) in
this package's locked uv environment and brings its own Python. Behind the
bridge (`CYCLING_FLASHER` set), `backup`, `flash`, `flash-image`, `rollback`,
`stock` and `stock-select` reach the chip through the visitor's page: esptool-js
runs next to the chip, and [page_flasher.py](src/cycling_devtools/device/page_flasher.py)
asks for each verb. Run local and console tasks directly with `cargo dev`. `cycling flasher` reads any ESP32 here or through the page.

| Module                                 | Owns                                                                                          |
| -------------------------------------- | --------------------------------------------------------------------------------------------- |
| `device/firmware.py`                   | Backup, A/B flash, rollback and stock restore through the page; the safety checks beside each |
| `device/flasher.py`, `page_flasher.py` | The Flasher protocol and its esptool and page backends                                        |
| `device/flasher_cli.py`                | `cycling flasher`: info, read, verify and reboot                                              |
| `device/browser_bridge.py`             | `cycling remote`: the relay token, then packages/dev/remote under bun                         |
| `device/port.py`, `terminal/`          | Port selection, the shared device lock, the no-reset console for INFO and the clock           |
| `devices.py`                           | The flash layout from `packages/firmware/<name>/device.toml`                                  |
| `workspace.py`                         | Checkout location and the rule that private evidence stays inside ignored `.local/`           |

Run the tests in `nix develop .#python`:

```sh
uv run --project packages/dev/remote/python --locked pytest -q -n auto packages/dev/remote/python
uv run --project packages/dev/remote/python --locked ruff check packages/dev/remote/python
```

The [offline tests](../../../web/src/Usb/README.md#develop) exercise the bridge with a simulated chip.
