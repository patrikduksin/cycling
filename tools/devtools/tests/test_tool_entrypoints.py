"""Tool discovery must not initialize optional hardware integrations."""

import os
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
# -S skips site-packages, including the editable install; name the source directly.
SOURCE = ROOT / 'tools/devtools/src'


class EntrypointTests(unittest.TestCase):
    def test_bluetooth_import_and_help_without_dbus_dependencies(self):
        # -S excludes site packages, including D-Bus and GLib. Import and help
        # must succeed without even loading their hardware integration modules.
        for name in ('ble_http', 'ble_security', 'ble_sensor_sim'):
            module = f'cycling_devtools.connectivity.{name}'
            for args in (['-c', f'import {module}'], ['-m', module, '--help']):
                result = subprocess.run(
                    [sys.executable, '-S', *args],
                    cwd=ROOT,
                    capture_output=True,
                    text=True,
                    env=dict(os.environ, CYCLING_SIM_PROFILE='invalid', PYTHONPATH=str(SOURCE)),
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                if '--help' in args:
                    self.assertIn('usage:', result.stdout)


if __name__ == '__main__':
    unittest.main()
