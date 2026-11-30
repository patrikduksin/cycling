"""The bridge's task table: which tasks run here and which go to cargo dev."""

import unittest
from unittest.mock import patch

from cycling_devtools import cli


class Exec(Exception):
    pass


class DispatchTests(unittest.TestCase):
    def run_task(self, *argv, flasher=None):
        calls = []

        def record(path, args, env):
            calls.append((args, env))
            raise Exec

        environ = {'PATH': '/bin'} | ({'CYCLING_FLASHER': flasher} if flasher else {})
        with (
            patch.dict(cli.os.environ, environ, clear=True),
            patch.object(cli.os, 'chdir'),
            patch.object(cli.os, 'execve', record),
            patch.object(cli.os, 'execvpe', record),
            patch.object(cli.subprocess, 'run') as run,
        ):
            run.return_value.returncode = 0
            with self.assertRaises(Exec):
                cli.main(list(argv))
        ((args, env),) = calls
        return args, env, [call.args[0] for call in run.call_args_list]

    def test_console_tasks_are_cargo_dev_even_behind_the_bridge(self):
        args, _, _ = self.run_task('terminal', 'INFO', flasher='/tmp/door')
        self.assertEqual(args, ['cargo', 'dev', 'terminal', 'INFO'])

    def test_firmware_tasks_without_the_page_are_cargo_dev(self):
        args, _, _ = self.run_task('backup', '--port', '/dev/ttyACM0')
        self.assertEqual(args, ['cargo', 'dev', 'backup', '--port', '/dev/ttyACM0'])

    def test_a_bridged_flash_builds_then_flashes_through_the_page(self):
        args, env, builds = self.run_task('flash', '--release', '--device', 'c606', flasher='/tmp/door')
        self.assertEqual(builds, [['cargo', 'dev', 'build', '--release']])
        self.assertEqual(args[1:], ['-m', 'cycling_devtools.device.firmware', 'flash'])
        self.assertEqual(env['CYCLING_DEVICE'], 'c606')

    def test_a_bridged_flash_image_does_not_build(self):
        args, _, builds = self.run_task('flash-image', flasher='/tmp/door')
        self.assertEqual(builds, [])
        self.assertEqual(args[1:], ['-m', 'cycling_devtools.device.firmware', 'flash'])

    def test_remote_runs_the_bridge(self):
        args, _, _ = self.run_task('remote', '7KQM-4XP2', '--', 'cycling', 'backup')
        self.assertEqual(
            args[1:], ['-m', 'cycling_devtools.device.browser_bridge', '7KQM-4XP2', '--', 'cycling', 'backup']
        )

    def test_an_unknown_task_lists_the_tasks(self):
        with patch.object(cli.os, 'chdir'):
            self.assertEqual(cli.main(['verify']), 2)


if __name__ == '__main__':
    unittest.main()
