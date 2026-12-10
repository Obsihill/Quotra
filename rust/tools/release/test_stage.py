"""Offline synthetic integration tests: no compiler, network, or widget is run."""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest import mock
import zipfile

import stage


@unittest.skipUnless(os.name == 'nt', 'staging is Windows-only')
class StagingIntegrationTests(unittest.TestCase):
    def setUp(self):
        stage.SCRATCH.mkdir(parents=True, exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(prefix='quotra-stage-test-', dir=stage.SCRATCH)
        self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name)
        self.repo = self.base / 'repo'
        self.scratch = self.base / 'scratch'
        self.scratch.mkdir()
        crate = self.repo / 'rust' / 'crates' / 'quotra-widget'
        crate.mkdir(parents=True)
        (crate / 'Cargo.toml').write_text('[package]\nname="synthetic"\n', encoding='utf-8')
        (crate / 'Cargo.lock').write_bytes(b'fixture-lock')
        catalog = self.repo / 'rust' / 'crates' / 'quotra-widget' / 'assets' / 'providers.json'
        catalog.parent.mkdir(parents=True)
        catalog.write_text('{}', encoding='utf-8')
        icon = self.repo / 'rust' / 'crates' / 'quotra-widget' / 'assets' / 'Quotra.ico'
        icon.parent.mkdir(parents=True, exist_ok=True)
        icon.write_bytes(b'synthetic icon, never decoded')
        self.calls = []
        self.commands = []
        self.relocated_failure = None
        self.staged_failure = None

    def fake_command(self, command, cwd, env, log, timeout):
        self.commands.append([str(arg) for arg in command])
        log.write_text('synthetic command\n', encoding='utf-8')
        if command[:2] == ['cargo', 'build']:
            built = Path(env['CARGO_TARGET_DIR']) / stage.TARGET / 'release' / 'quotra-widget.exe'
            built.parent.mkdir(parents=True)
            built.write_bytes(b'synthetic exe, never launched')
        elif command[:2] == ['cargo', 'generate-lockfile']:
            manifest = Path(command[-1])
            (manifest.parent / 'Cargo.lock').write_bytes(b'refreshed-fixture-lock')

    def fake_smoke(self, exe, cwd, env, timeout, log=None):
        exe, cwd = Path(exe), Path(cwd)
        self.calls.append((exe, cwd, env.copy(), timeout))
        self.assertEqual(exe.read_bytes(), b'synthetic exe, never launched')
        self.assertTrue((exe.parent / 'assets' / 'Quotra.ico').is_file())
        self.assertEqual(timeout, 60)
        self.assertNotIn('QUOTRA_TEST_SECRET', env)
        self.assertNotIn('QUOTRA_TEST_OVERRIDE', env)
        self.assertEqual(Path(env['HOME']), self.scratch / 'test-run' / 'isolated-user' / 'home')
        log = log or cwd / 'smoke.log'
        is_relocated = exe.parent.name == 'relocated-payload'
        failure = self.relocated_failure if is_relocated else self.staged_failure
        log.write_text('no marker' if failure == 'marker' else stage.SMOKE_MARKER, encoding='utf-8')
        return {'exit_code': 7 if failure == 'exit' else 0,
                'timed_out': failure == 'timeout', 'sampled_module_paths': [],
                'log': str(log), 'working_directory': str(cwd)}

    def run_main(self, extra=()):
        patches = [mock.patch.object(stage, 'REPO', self.repo),
                   mock.patch.object(stage, 'SCRATCH', self.scratch),
                   mock.patch.object(stage, 'run_capture', side_effect=self.fake_command),
                   mock.patch.object(stage, 'pe_imports', return_value={'machine': 'synthetic', 'imports': [], 'delay_imports': []}),
                   mock.patch.object(stage, 'smoke', side_effect=self.fake_smoke),
                   mock.patch.dict(os.environ, {'QUOTRA_TEST_SECRET': 'do-not-pass', 'QUOTRA_TEST_OVERRIDE': 'do-not-pass'}),
                   mock.patch('sys.argv', ['stage.py', '--name', 'test-run', *extra])]
        with contextlib.ExitStack() as stack:
            for patch in patches:
                stack.enter_context(patch)
            return stage.main()

    def report(self):
        root = self.scratch / 'test-run'
        return json.loads((root / 'stage' / 'diagnostic.json').read_text(encoding='utf-8'))

    def assert_archive_matches(self):
        root = self.scratch / 'test-run'
        with zipfile.ZipFile(root / 'diagnostic.zip') as archive:
            self.assertIsNone(archive.testzip())
            for name in archive.namelist():
                self.assertEqual(archive.read(name), (root / 'stage' / name).read_bytes())
            self.assertFalse(any(name.startswith(('snapshot/', 'isolated-user/')) for name in archive.namelist()))
            return set(archive.namelist())

    def test_success_round_trips_payload_and_launches_from_separate_cwd(self):
        self.assertEqual(self.run_main(), 0)
        report = self.report()
        self.assertEqual(report['status'], 'smoke_passed_not_self_contained')
        self.assertEqual(report['relocation']['status'], 'smoke_passed')
        self.assertEqual(len(self.calls), 2)
        first, second = self.calls
        self.assertEqual(first[0].parent, first[1])
        self.assertNotEqual(second[0].parent, second[1])
        self.assertEqual(second[0].parent.name, 'relocated-payload')
        self.assertEqual(second[1].name, 'relocation-working-directory')
        self.assertFalse((second[1] / 'assets').exists())
        for name in stage.PAYLOAD:
            file = self.scratch / 'test-run' / 'stage' / name
            self.assertEqual(report['relocation']['payload_sha256'][name], hashlib.sha256(file.read_bytes()).hexdigest())
        entries = self.assert_archive_matches()
        self.assertTrue({'quotra-widget.exe', 'assets/Quotra.ico', 'diagnostic.json', 'smoke.log', 'relocated-smoke.log'} <= entries)
        for command in self.commands:
            if command[0] == 'cargo' and command[1] in ('build', 'tree'):
                self.assertIn('--offline', command)
                self.assertIn('--locked', command)
        self.assertEqual((self.repo / 'rust' / 'crates' / 'quotra-widget' / 'Cargo.lock').read_bytes(), b'fixture-lock')

    def test_relocated_failure_is_recorded_and_diagnostic_is_archived(self):
        for failure in ('marker', 'exit', 'timeout'):
            with self.subTest(failure=failure):
                self.relocated_failure = failure
                self.assertEqual(self.run_main(), 1)
                report = self.report()
                self.assertEqual(report['status'], 'incomplete')
                self.assertEqual(report['relocation']['status'], 'incomplete')
                self.assertIn('smoke failed', report['error'])
                self.assertIn('relocated-smoke.log', self.assert_archive_matches())
                # Each run requires a new scratch name; reset the synthetic root.
                shutil.rmtree(self.scratch / 'test-run')
                self.calls.clear()
                self.commands.clear()

    def test_initial_failure_never_attempts_relocation(self):
        self.staged_failure = 'marker'
        self.assertEqual(self.run_main(), 1)
        report = self.report()
        self.assertEqual(report['status'], 'incomplete')
        self.assertNotIn('relocation', report)
        self.assertEqual(len(self.calls), 1)
        self.assertIn('smoke.log', self.assert_archive_matches())

    def test_relocated_hash_mismatch_prevents_launch(self):
        digest = stage.digest

        def bad_digest(path):
            if 'relocated-payload' in Path(path).parts:
                return 'different'
            return digest(path)

        with mock.patch.object(stage, 'digest', side_effect=bad_digest):
            self.assertEqual(self.run_main(), 1)
        report = self.report()
        self.assertIn('differs from staged files', report['error'])
        self.assertEqual(report['relocation']['status'], 'incomplete')
        self.assertEqual(len(self.calls), 1)
        self.assertIn('diagnostic.json', self.assert_archive_matches())

    def test_missing_icon_fails_before_any_commands_and_archives_report(self):
        (self.repo / 'rust' / 'crates' / 'quotra-widget' / 'assets' / 'Quotra.ico').unlink()
        self.assertEqual(self.run_main(), 1)
        self.assertEqual(self.calls, [])
        self.assertEqual(self.commands, [])
        self.assertEqual(self.report()['status'], 'incomplete')
        self.assertIn('diagnostic.json', self.assert_archive_matches())

    def test_refresh_changes_only_snapshot_lock(self):
        self.assertEqual(self.run_main(('--refresh-snapshot-lock',)), 0)
        self.assertEqual((self.repo / 'rust' / 'crates' / 'quotra-widget' / 'Cargo.lock').read_bytes(), b'fixture-lock')
        self.assertEqual((self.scratch / 'test-run' / 'stage' / 'Cargo.lock').read_bytes(), b'refreshed-fixture-lock')
        self.assertTrue(self.report()['lock_refreshed_in_snapshot'])
        self.assertIn('lock.log', self.assert_archive_matches())


class SmokeProcessTests(unittest.TestCase):
    def test_exact_command_cwd_and_timeout_kill(self):
        stage.SCRATCH.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='quotra-smoke-test-', dir=stage.SCRATCH) as temp:
            root = Path(temp)
            exe, cwd, log = root / 'payload' / 'quotra-widget.exe', root / 'cwd', root / 'result.log'
            cwd.mkdir()
            process = mock.Mock(pid=42)
            process.poll.return_value = None
            process.wait.return_value = 1
            env = {'PATH': 'isolated'}
            with mock.patch.object(stage.subprocess, 'Popen', return_value=process) as popen, \
                 mock.patch.object(stage, 'observed_modules', return_value=['sample.dll']), \
                 mock.patch.object(stage.time, 'monotonic', side_effect=[100.0, 101.0]):
                result = stage.smoke(exe, cwd, env, 1, log)
            self.assertEqual(popen.call_args.args[0], [str(exe), '--smoke-test'])
            self.assertEqual(popen.call_args.kwargs['cwd'], cwd)
            self.assertEqual(popen.call_args.kwargs['env'], env)
            self.assertTrue(result['timed_out'])
            self.assertEqual(result['sampled_module_paths'], ['sample.dll'])
            process.kill.assert_called_once_with()
            process.wait.assert_called_once_with()


if __name__ == '__main__':
    unittest.main()
