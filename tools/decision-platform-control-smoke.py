"""Platform-control fixtures: fake launchctl only, no native app/process writes."""
import importlib.util
from pathlib import Path
import plistlib
import subprocess
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('control', Path(__file__).with_name('decision-platform-control.py'))
control = importlib.util.module_from_spec(spec)
spec.loader.exec_module(control)


class PlatformControlTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='linger-platform-')
        self.root = Path(self.temp.name).resolve()
        self.app = self.root / '中文 spaced path' / 'Linger.app'
        (self.app / 'Contents/MacOS').mkdir(parents=True)
        (self.app / 'Contents/Info.plist').write_bytes(plistlib.dumps({'CFBundleExecutable': 'linger'}))
        (self.app / 'Contents/MacOS/linger').write_bytes(b'private fixture, not executable')
        self.launcher = control.MacLauncher(self.root / 'launcher', uid=501)
        self.loaded = False
        self.fail_next = False
        self.calls = []

    def tearDown(self):
        self.temp.cleanup()

    def execute(self, args, check=True):
        self.calls.append(args)
        output, status = '', 0
        if args[0].endswith('launchctl'):
            if args[1] == 'print':
                output, status = ('pid = 123\n', 0) if self.loaded else ('', 113)
            elif args[1] == 'bootstrap':
                self.assertEqual(args[2], 'gui/501')
                self.assertEqual(args[3], str(self.launcher.plist))
                if self.fail_next:
                    self.fail_next = False
                    raise RuntimeError('injected bootstrap failure')
                self.loaded = True
            elif args[1] == 'bootout':
                self.assertEqual(args[2], 'gui/501/local.linger.decision-launch.501')
                self.loaded = False
            else:
                self.fail('unexpected launchctl mutation')
        return subprocess.CompletedProcess(args, status, output, '')

    def test_unicode_bundle_launch_is_independent_and_rollback_preserves_app(self):
        with patch.object(control, 'command', self.execute):
            result = self.launcher.start(self.app)
            self.assertTrue(result['loaded'])
            data = plistlib.loads(self.launcher.plist.read_bytes())
            self.assertEqual(data['ProgramArguments'], [str(self.app / 'Contents/MacOS/linger')])
            self.assertFalse(data['KeepAlive'])
            self.assertNotIn('EnvironmentVariables', data)
            self.assertTrue(self.launcher.rollback()['removed'])
            self.assertFalse(self.launcher.plist.exists())
            self.assertTrue(self.app.exists())
            self.assertFalse(self.launcher.rollback()['removed'])

    def test_failed_restart_restores_original_job(self):
        with patch.object(control, 'command', self.execute):
            self.launcher.start(self.app)
            previous = self.launcher.plist.read_bytes()
            self.fail_next = True
            with self.assertRaisesRegex(RuntimeError, 'bootstrap failure'):
                self.launcher.start(self.app, restart=True)
            self.assertTrue(self.loaded)
            self.assertEqual(previous, self.launcher.plist.read_bytes())

    def test_foreign_plist_and_unsigned_app_never_bootout(self):
        self.launcher.write({'Label': 'other.service'})
        with patch.object(control, 'command', self.execute):
            with self.assertRaisesRegex(ValueError, 'another service'):
                self.launcher.rollback()
        self.assertFalse(self.calls)
        self.launcher.plist.unlink()
        with patch.object(control, 'command', side_effect=RuntimeError('signature invalid')):
            with self.assertRaisesRegex(RuntimeError, 'signature'):
                self.launcher.start(self.app)
        self.assertFalse(self.launcher.plist.exists())

    def test_failed_initial_launch_removes_only_new_plist(self):
        with patch.object(control, 'command', self.execute):
            self.fail_next = True
            with self.assertRaises(RuntimeError):
                self.launcher.start(self.app)
            self.assertFalse(self.loaded)
            self.assertFalse(self.launcher.plist.exists())
            self.assertTrue(self.app.exists())

    def test_wrong_bundle_executable_rejected_before_process_action(self):
        (self.app / 'Contents/Info.plist').write_bytes(plistlib.dumps({'CFBundleExecutable': '../../outside'}))
        with patch.object(control, 'command', self.execute):
            with self.assertRaises(ValueError):
                self.launcher.start(self.app)
        self.assertFalse(self.calls)

    def test_existing_unmanaged_app_is_not_replaced(self):
        def execute(args, check=True):
            if args[0].endswith('/ps'):
                return subprocess.CompletedProcess(args, 0, '987 ' + str(self.app / 'Contents/MacOS/linger') + '\n', '')
            return self.execute(args, check)
        with patch.object(control, 'command', execute):
            with self.assertRaisesRegex(RuntimeError, 'outside this launcher'):
                self.launcher.start(self.app, restart=True)
        self.assertFalse(self.launcher.plist.exists())
        self.assertFalse(any(c[1] in ['bootstrap', 'bootout'] for c in self.calls))

    def test_concurrent_launch_actions_fail_without_touching_job(self):
        with self.launcher.mutation(), patch.object(control, 'command', self.execute):
            with self.assertRaisesRegex(RuntimeError, 'Another launch action'):
                self.launcher.start(self.app)
            with self.assertRaisesRegex(RuntimeError, 'Another launch action'):
                self.launcher.rollback()
        self.assertFalse(self.calls)


if __name__ == '__main__':
    unittest.main(verbosity=2)
