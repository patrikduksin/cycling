# Bridge tools

The Python behind the `cycling remote` USB bridge ([web/README](../../web/README.md)),
which goes away with the web rewrite. Every other device op is `cargo dev`
([tools/device](../device/src/lib.rs)).

The dev shell's `cycling` command runs [cli.py](src/cycling_devtools/cli.py) in
this package's locked uv environment and brings its own Python. Behind the
bridge (`CYCLING_FLASHER` set), `backup`, `flash`, `flash-image`, `rollback`,
`stock` and `stock-select` reach the chip through the visitor's page: esptool-js
runs next to the chip, and [page_flasher.py](src/cycling_devtools/device/page_flasher.py)
asks for each verb. Without the bridge they, and the console tasks, run as
`cargo dev`. `cycling flasher` reads any ESP32 here or through the page.

| Module | Owns |
| --- | --- |
| `device/firmware.py` | Backup, A/B flash, rollback and stock restore through the page; the safety checks beside each |
| `device/flasher.py`, `page_flasher.py` | The Flasher protocol and its esptool and page backends |
| `device/flasher_cli.py` | `cycling flasher`: info, read, verify and reboot |
| `device/browser_bridge.py` | `cycling remote`: the relay token, then web/agent under bun |
| `device/port.py`, `terminal/` | Port selection, the shared device lock, the no-reset console for INFO and the clock |
| `devices.py` | The flash layout from `devices/<name>/device.toml` |
| `workspace.py` | Checkout location and the rule that private evidence stays inside ignored `.local/` |

No gate runs the tests. Run them in `nix develop .#python`:

```sh
uv run --project tools/devtools --locked pytest -q -n auto tools/devtools
uv run --project tools/devtools --locked ruff check tools/devtools
```

web/'s end-to-end runs (`web/agent/test/e2e-page.sh`, and
`web/relay/test/offline-smoke.sh web/agent/test/e2e-relay.ts`) drive this
package through a simulated chip and page; run them there too.
