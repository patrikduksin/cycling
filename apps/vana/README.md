# VANA

The `vana` crate owns the cycling application: its runtime, the tile
composition and the screens. It builds on two crates below it.
[vana-domain](../vana-domain/src/lib.rs) holds rides, courses, workouts, sensors
and the files VANA keeps, and reaches neither the app nor drawing.
[vana-draw](../vana-draw/src/lib.rs) holds the drawing primitives the screens
paint with: canvas, chrome, themes, icons, key cues and panel scaling.

Start with `src/app.rs`. Its `Runtime` handles input, advances recording and sensor
state, presents screens through the shell, and handles application commands.
Firmware and simulator composition call it directly. The private `src/app/`
modules group input, sensor links, sensor readings, recording, presentation and
command handling; they implement the same runtime without exposing its state.

- `src/compose/` lays screens out as trees of tiles.
- `src/screens/` owns workout and sensor presentation.

VANA consumes device contracts and the shared shell. It must not import a board or
HAL. Hardware acquisition continues independently of the active screen.

Preserve existing ride records and terminal wire formats when changing these
modules. The BLE profile selector VANA interprets is stored in the
[shell settings envelope](../../packages/shell/README.md).

Run host checks with `cargo t`. See [ride recording](../../docs/ride-recording.md)
for persistence and export guarantees, and [architecture](../../docs/architecture.md)
for package boundaries.
