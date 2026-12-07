"""Offline installer fault tests; fixture executables are shell text, never compiled."""
import hashlib
import io
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest

INSTALLER = Path(__file__).resolve().parents[1] / 'install.sh'
VERSION = '0.1.0-preview.4'
TARGET = 'x86_64-unknown-linux-musl'


class InstallerTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix='lll-installer-')
        self.root = Path(self.tmp.name).resolve()
        self.home = self.root / "home with spaces and 'quote"
        self.home.mkdir()
        self.directory = self.home / '.local/bin'
        self.source = self.root / 'releases'
        self.release = self.source / f'cli-v{VERSION}'
        self.release.mkdir(parents=True)
        self.tools = self.root / 'tools'
        self.tools.mkdir()
        self.command('uname', 'case "$1" in -s) echo Linux;; -m) echo x86_64;; -o) echo GNU/Linux;; esac')
        self.env = dict(os.environ, HOME=str(self.home), SHELL='/bin/bash',
                        PATH=str(self.tools) + ':' + os.defpath)
        for variable in ('TERMUX_VERSION', 'PREFIX', 'ANDROID_ROOT'):
            self.env.pop(variable, None)
        self.fixture()

    def tearDown(self):
        self.tmp.cleanup()

    def command(self, name, body):
        path = self.tools / name
        path.write_text('#!/bin/sh\n' + body + '\n')
        path.chmod(0o755)

    def fixture(self, version=VERSION, target=TARGET, member_type=None):
        self.asset = self.release / f'lll-agent-{target}.tar.gz'
        payload = f'#!/bin/sh\nprintf "lll-agent {version}\\n"\n'.encode()
        with tarfile.open(self.asset, 'w:gz') as archive:
            entry = tarfile.TarInfo(f'lll-agent-{target}/lll-agent')
            entry.mode = 0o755
            if member_type is not None:
                entry.type = member_type
                entry.linkname = '/etc/passwd'
            else:
                entry.size = len(payload)
            archive.addfile(entry, io.BytesIO(payload) if member_type is None else None)
        self.sums = self.release / 'SHA256SUMS'
        self.valid_sum = f'{hashlib.sha256(self.asset.read_bytes()).hexdigest()}  {self.asset.name}\n'
        self.sums.write_text(self.valid_sum)

    def run_installer(self, *options, success=True, modify=False):
        args = ['sh', str(INSTALLER), '--install-dir', str(self.directory),
                '--allow-local-source', '--download-base', str(self.source)]
        if not modify:
            args += ['--no-modify-path']
        result = subprocess.run(args + list(options), env=self.env,
                                text=True, capture_output=True, timeout=25)
        self.assertEqual(result.returncode == 0, success, result.stdout + result.stderr)
        return result

    def test_install_reinstall_uninstall_preserve_other_files(self):
        self.run_installer()
        old = (self.directory / 'lll-agent').read_bytes()
        self.run_installer()
        self.assertEqual(old, (self.directory / 'lll-agent').read_bytes())
        (self.directory / 'sentinel').write_text('keep')
        config = self.home / 'configuration'
        config.write_text('history')
        self.run_installer('--uninstall')
        self.assertFalse((self.directory / 'lll-agent').exists())
        self.assertEqual((self.directory / 'sentinel').read_text(), 'keep')
        self.assertEqual(config.read_text(), 'history')

    def test_checksum_failures_do_not_change_old_version(self):
        self.run_installer()
        binary = (self.directory / 'lll-agent').read_bytes()
        receipt = (self.directory / '.lll-agent-receipt').read_bytes()
        for bad in ['', self.valid_sum * 2, 'g' * 64 + '  ' + self.asset.name + '\n', '0' * 64 + '  ' + self.asset.name + '\n']:
            with self.subTest(checksum=bad[:8]):
                self.sums.write_text(bad)
                self.run_installer(success=False)
                self.assertEqual(binary, (self.directory / 'lll-agent').read_bytes())
                self.assertEqual(receipt, (self.directory / '.lll-agent-receipt').read_bytes())

    def test_missing_download_and_wrong_version_leave_old_untouched(self):
        self.run_installer()
        old = (self.directory / 'lll-agent').read_bytes()
        self.fixture(version='99.0.0')
        self.run_installer(success=False)
        self.asset.unlink()
        self.run_installer(success=False)
        self.assertEqual((self.directory / 'lll-agent').read_bytes(), old)

    def test_foreign_binary_and_receipt_are_refused(self):
        self.directory.mkdir(parents=True)
        foreign = self.directory / 'lll-agent'
        foreign.write_text('foreign')
        self.run_installer(success=False)
        self.run_installer('--uninstall', success=False)
        self.assertEqual(foreign.read_text(), 'foreign')

    def test_modified_managed_binary_is_never_removed(self):
        self.run_installer()
        binary = self.directory / 'lll-agent'
        binary.write_text('changed by user')
        self.run_installer(success=False)
        self.run_installer('--uninstall', success=False)
        self.assertEqual(binary.read_text(), 'changed by user')

    def test_symlink_directory_and_binary_are_refused(self):
        self.directory.parent.mkdir(parents=True)
        real = self.root / 'real'
        real.mkdir()
        self.directory.symlink_to(real, target_is_directory=True)
        self.run_installer(success=False)
        self.directory.unlink()
        self.directory.mkdir()
        (self.directory / 'lll-agent').symlink_to('/etc/passwd')
        self.run_installer(success=False)

    def test_archive_symlink_is_not_executed(self):
        self.fixture(member_type=tarfile.SYMTYPE)
        self.run_installer(success=False)
        self.assertFalse((self.directory / 'lll-agent').exists())

    def test_path_registration_is_idempotent_and_removed(self):
        profile = self.home / '.bashrc'
        profile.write_text('# user settings\n')
        self.run_installer(modify=True)
        first = profile.read_text()
        self.run_installer(modify=True)
        self.assertEqual(profile.read_text(), first)
        self.assertEqual(profile.read_text().count('# >>> LLL-Agent managed PATH >>>'), 1)
        # Check real shell quoting of spaces and single quotes in installation path.
        check = subprocess.run(['sh', '-c', '. "$HOME/.bashrc"; command -v lll-agent'],
                               env=self.env, capture_output=True, text=True, timeout=5)
        self.assertEqual(check.stdout.strip(), str(self.directory / 'lll-agent'), first)
        self.run_installer('--uninstall', modify=True)
        self.assertNotIn('LLL-Agent', profile.read_text())
        self.assertIn('# user settings', profile.read_text())

    def test_modified_profile_block_is_not_overwritten(self):
        self.run_installer(modify=True)
        profile = self.home / '.bashrc'
        profile.write_text(profile.read_text().replace('export PATH=', '# custom export PATH='))
        text = profile.read_text()
        self.run_installer(modify=True, success=False)
        self.assertEqual(profile.read_text(), text)

    def test_bad_version_and_unsupported_platform_fail_before_download(self):
        self.run_installer('--version', '../../escape', success=False)
        self.command('uname', 'echo unsupported')
        self.run_installer(success=False)
        self.assertFalse((self.directory / 'lll-agent').exists())

    def test_lock_is_not_silently_stolen(self):
        self.directory.mkdir(parents=True)
        (self.directory / '.lll-agent-install.lock').mkdir()
        self.run_installer(success=False)
        self.assertTrue((self.directory / '.lll-agent-install.lock').is_dir())

    def test_upgrade_to_a_pinned_new_version(self):
        self.run_installer()
        new_version = '0.2.0-preview.1'
        self.release = self.source / f'cli-v{new_version}'
        self.release.mkdir()
        self.fixture(version=new_version)
        self.run_installer('--version', new_version)
        self.assertIn(f'version={new_version}', (self.directory / '.lll-agent-receipt').read_text())
        self.run_installer('--uninstall')

    def test_receipt_swap_failure_rolls_back_old_install(self):
        self.run_installer()
        binary = (self.directory / 'lll-agent').read_bytes()
        receipt = (self.directory / '.lll-agent-receipt').read_bytes()
        self.command('mv', 'case "$*" in *new-receipt*) exit 1;; *) exec /bin/mv "$@";; esac')
        self.run_installer(success=False)
        self.assertEqual(binary, (self.directory / 'lll-agent').read_bytes())
        self.assertEqual(receipt, (self.directory / '.lll-agent-receipt').read_bytes())

    def test_incomplete_rollback_preserves_backups_and_lock(self):
        self.run_installer()
        binary = (self.directory / 'lll-agent').read_bytes()
        self.command('mv', 'case "$*" in *new-receipt*|*old-bin*) exit 1;; *) exec /bin/mv "$@";; esac')
        result = self.run_installer(success=False)
        self.assertIn('Recovery files and lock preserved', result.stderr)
        self.assertTrue((self.directory / '.lll-agent-install.lock').exists())
        stages = [p for p in self.directory.iterdir() if p.name.startswith('.lll-agent-stage.')]
        self.assertEqual(len(stages), 1)
        self.assertEqual((stages[0] / 'old-bin').read_bytes(), binary)

    def test_32_bit_linux_userspace_is_not_confused_with_64_bit_kernel(self):
        self.command('getconf', 'echo 32')
        result = self.run_installer(success=False)
        self.assertIn('64-bit userspace', result.stderr)

    def test_termux_is_not_misidentified_as_linux(self):
        self.env['TERMUX_VERSION'] = 'test'
        self.env['PREFIX'] = str(self.root / 'custom-prefix')
        result = self.run_installer(success=False)
        self.assertIn('standard com.termux prefix', result.stderr)


if __name__ == '__main__':
    unittest.main()
