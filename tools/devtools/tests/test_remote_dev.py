import hashlib
import io
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from cycling_devtools.device import remote
from workspace_fixture import init_checkout

IDENTITY = ['-c', 'user.name=t', '-c', 'user.email=t@t', '-c', 'commit.gpgsign=false']


def commit(root, message='base'):
    subprocess.run(['git', '-C', str(root), 'add', '-A'], check=True)
    subprocess.run(['git', '-C', str(root), *IDENTITY, 'commit', '-q', '-m', message], check=True)


class SnapshotTests(unittest.TestCase):
    def setUp(self):
        self.root = init_checkout(tempfile.mkdtemp())
        (self.root / 'tracked.txt').write_text('one\n')
        commit(self.root)
        self.patch = patch.object(remote, 'ROOT', self.root)
        self.patch.start()
        self.addCleanup(self.patch.stop)

    def git(self, *args):
        return subprocess.run(['git', '-C', str(self.root), *args], capture_output=True, text=True).stdout.strip()

    def test_clean_tree_is_head(self):
        self.assertEqual(remote.snapshot(), self.git('rev-parse', 'HEAD'))

    def test_edits_and_untracked_files_are_in_the_snapshot_but_not_the_index(self):
        (self.root / 'tracked.txt').write_text('two\n')
        (self.root / 'new.txt').write_text('new\n')
        (self.root / '.local' / 'private.bin').write_text('never sent\n')
        sha = remote.snapshot()
        self.assertEqual(self.git('rev-parse', f'{sha}^'), self.git('rev-parse', 'HEAD'))
        self.assertEqual(self.git('show', f'{sha}:tracked.txt'), 'two')
        self.assertEqual(self.git('show', f'{sha}:new.txt'), 'new')
        self.assertNotIn('.local', self.git('ls-tree', '-r', '--name-only', sha))
        self.assertEqual(self.git('status', '--porcelain'), 'M tracked.txt\n?? new.txt'.strip())


class RemoteScriptTests(unittest.TestCase):
    def test_task_settings_travel_but_machine_settings_do_not(self):
        env = {
            'CYCLING_PORT': '/dev/ttyACM0',
            'CYCLING_DEVICE_HOST': 'c606-host',
            'CYCLING_ESP_TOOLCHAIN': '/nix/store/x',
            'HOME': '/home/me',
        }
        with patch.dict(remote.os.environ, env, clear=True):
            script = remote.run('.local/remote/a', 'logs', ['STATUS', 'a b'])
        self.assertIn("env CYCLING_PORT=/dev/ttyACM0 cycling logs STATUS 'a b'", script)
        self.assertNotIn('CYCLING_DEVICE_HOST', script)
        self.assertNotIn('/nix/store', script)

    def test_build_is_refused_as_a_device_task(self):
        with patch.dict(remote.os.environ, {'CYCLING_DEVICE_HOST': 'h'}), self.assertRaises(SystemExit) as raised:
            remote.main(['build'])
        self.assertIn('cycling device flash', str(raised.exception))

    def test_flash_image_sends_the_image_built_here_without_building(self):
        with (
            patch.dict(remote.os.environ, {'CYCLING_DEVICE_HOST': 'h'}),
            patch.object(remote, 'snapshot', side_effect=RuntimeError('stop')),
            patch.object(remote.subprocess, 'run') as run,
            self.assertRaises(RuntimeError),
        ):
            remote.main(['flash-image'])
        run.assert_not_called()

    def test_each_flash_task_builds_its_own_image_here_first(self):
        for task, build in (('flash', 'build'), ('flash-maintenance', 'build-maintenance')):
            with (
                self.subTest(task=task),
                patch.dict(remote.os.environ, {'CYCLING_DEVICE_HOST': 'h'}),
                patch.object(remote.subprocess, 'run', side_effect=RuntimeError('stop')) as run,
                self.assertRaises(RuntimeError),
            ):
                remote.main([task])
            self.assertEqual(run.call_args.args[0], ['cycling', build])


class RemoteTracePullTests(unittest.TestCase):
    NAME = '000070-da24d9d9.trace'
    PULLED = b'the trace the device host pulled'

    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.local = self.root / '.local' / 'traces' / self.NAME

    def pull(self, args, rsync=0, returned=PULLED):
        copied = {
            'name': f'traces/{self.NAME}',
            'records': 2,
            'bytes': len(self.PULLED),
            'sha256': hashlib.sha256(self.PULLED).hexdigest(),
            'path': f'.local/traces/{self.NAME}',
        }
        scripts, judged = [], []

        def run(command, **kwargs):
            if command[0] == 'ssh':
                scripts.append(command[-1])
                return subprocess.CompletedProcess(command, 0, stdout=json.dumps(copied))
            if command[0] == 'rsync' and returned is not None:
                self.local.parent.mkdir(parents=True, exist_ok=True)
                self.local.write_bytes(returned)
            return subprocess.CompletedProcess(command, rsync)

        def judge(result):
            judged.append(result['path'])
            result.update(marks=[], faithful={'ok': True, 'ended': None, 'exclusions': []})
            return result

        with (
            patch.dict(remote.os.environ, {'CYCLING_DEVICE_HOST': 'h'}),
            patch.object(remote, 'ROOT', self.root),
            patch.object(remote, 'snapshot', return_value='ab' * 20),
            patch.object(remote.subprocess, 'run', side_effect=run),
            patch('cycling_devtools.device.trace_media.judge', side_effect=judge),
            patch('sys.stdout', new_callable=io.StringIO) as out,
            patch('sys.stderr', new_callable=io.StringIO),
        ):
            try:
                code = remote.main(['trace', 'pull', *args])
            except SystemExit as exit:
                code = exit.code
        return code, scripts, judged, out.getvalue()

    def test_the_device_host_only_copies_the_trace_and_this_machine_judges_it(self):
        code, scripts, judged, out = self.pull([self.NAME, '--json'])
        self.assertEqual(code, 0)
        self.assertIn(f'cycling trace pull {self.NAME} --json --copy-only', scripts[-1])
        self.assertEqual(judged, [str(self.local)])
        self.assertEqual(json.loads(out)['faithful'], {'ok': True, 'ended': None, 'exclusions': []})

    def test_a_failed_transfer_never_judges_an_older_local_copy(self):
        self.local.parent.mkdir(parents=True)
        self.local.write_bytes(b'an older pull of the same name')
        code, _, judged, out = self.pull([self.NAME, '--json'], rsync=23, returned=None)
        self.assertEqual((code, judged), (2, []))
        self.assertIn('rsync returned 23', json.loads(out)['error'])
        self.assertNotIn('faithful', json.loads(out))

    def test_a_returned_file_that_is_not_the_pulled_trace_is_never_judged(self):
        code, _, judged, out = self.pull([self.NAME, '--json'], returned=b'other bytes')
        self.assertEqual((code, judged), (2, []))
        self.assertIn('is not the trace the device host pulled', json.loads(out)['error'])


if __name__ == '__main__':
    unittest.main()
