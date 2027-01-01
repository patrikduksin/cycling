"""Isolate the public sensor client and its stock NimBLE host from the phone host."""

from pathlib import Path
import subprocess
import sys

EXPORTS = (
    "board_sensor_request", "board_sensor_next",
    "vana_sensor_init", "vana_sensor_run", "vana_sensor_stop", "vana_sensor_deinit",
    "vana_sensor_busy", "vana_sensor_ready",
)
VHCI = {
    "esp_vhci_host_check_send_available", "esp_vhci_host_register_callback", "esp_vhci_host_send_packet",
}
PLATFORM = (
    "__assert_func", "__atomic_", "__divdi3", "__udivdi3", "_frxt_setup_switch",
    "esp_log", "esp_rom_", "esp_timer_", "ets_", "heap_caps_",
    "memcmp", "memcpy", "memmove", "memset", "sprintf",
    "uxQueue", "vPort", "vQueue", "vTask", "xPort", "xQueue", "xTask",
)


def build(ld, objcopy, nm, ar, *objects):
    Path("exports").write_text("\n".join(EXPORTS) + "\n")
    roots = ["-u" + name for name in EXPORTS]
    subprocess.run([ld, "-r", "--gc-sections", *roots, "-o", "host.o", *objects], check=True)
    subprocess.run([objcopy, "--keep-global-symbols=exports", "host.o", "private.o"], check=True)
    # Strip after localization so unused references cannot resolve against the phone host.
    subprocess.run([objcopy, "--strip-unneeded", "private.o", "sensor.o"], check=True)

    def symbols(option):
        return set(subprocess.check_output([nm, "-gj", option, "sensor.o"], text=True).splitlines())

    exports = symbols("--defined-only")
    if exports != set(EXPORTS):
        sys.exit(f"Unexpected sensor host exports: {sorted(exports)}")
    imports = symbols("--undefined-only")
    external = {name for name in imports if not name.startswith(PLATFORM)}
    if external != VHCI:
        sys.exit(f"Unexpected sensor host imports: {sorted(external)}")
    subprocess.run([ar, "rcs", "libsensor.a", "sensor.o"], check=True)


if __name__ == "__main__":
    build(*sys.argv[1:])
