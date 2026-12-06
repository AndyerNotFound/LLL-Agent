import importlib.util
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / 'termux/build_deb.py'
SPEC = importlib.util.spec_from_file_location('termux_deb', SCRIPT)
DEB = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(DEB)
ANDROID = 'Machine: AArch64\n[Requesting program interpreter: /system/bin/linker64]\n (NEEDED) Shared library: [libc.so]\n'


class TermuxPackagingTests(unittest.TestCase):
    def test_prerelease_orders_before_final(self):
        self.assertEqual(DEB.deb_version('0.1.0-preview.2'), '0.1.0~preview.2')
        subprocess.run(['dpkg', '--compare-versions', DEB.deb_version('0.1.0-preview.2'), 'lt', '0.1.0'], check=True)
        for version in ['../escape', '1.0', '1.0.0\nDepends: bad', '1.0.0;sh']:
            with self.assertRaises(ValueError):
                DEB.deb_version(version)

    def test_elf_abi_and_dependency_gate(self):
        with tempfile.TemporaryDirectory() as temporary:
            binary = Path(temporary) / 'binary'
            binary.write_bytes(b'test fixture')
            for content, valid in [(ANDROID, True), (ANDROID.replace('AArch64', 'X86-64'), False),
                                   (ANDROID.replace('/system/bin/linker64', '/lib/ld-linux-aarch64.so.1'), False),
                                   (ANDROID + '(NEEDED) [libssl.so]\n', False)]:
                with self.subTest(valid=valid), patch.object(DEB.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, content)):
                    if valid:
                        DEB.verify_android(binary)
                    else:
                        with self.assertRaises(ValueError):
                            DEB.verify_android(binary)

    def test_real_deb_layout_and_no_user_data_removal_scripts(self):
        # Package a text fixture with the ELF check mocked ONLY in this unit test.
        # Release builds always run the real readelf gate against the Android ELF.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            binary = root / 'fixture'
            binary.write_text('fixture, not an executable')
            with patch.object(DEB, 'verify_android'):
                output = DEB.build(binary, '0.1.0-preview.2', root / 'packages')
            self.assertEqual(output.name, 'lll-agent_0.1.0-preview.2_aarch64.deb')
            self.assertNotIn('~', output.name)
            fields = subprocess.check_output(['dpkg-deb', '-f', str(output), 'Package', 'Version', 'Architecture'], text=True)
            self.assertIn('Package: lll-agent', fields)
            self.assertIn('Version: 0.1.0~preview.2', fields)
            self.assertIn('Architecture: aarch64', fields)
            listing = subprocess.check_output(['dpkg-deb', '-c', str(output)], text=True)
            self.assertIn('data/data/com.termux/files/usr/bin/lll-agent', listing)
            self.assertIn('share/doc/lll-agent/LICENSE', listing)
            control = root / 'control'
            subprocess.run(['dpkg-deb', '-e', str(output), str(control)], check=True)
            self.assertEqual(sorted(p.name for p in control.iterdir()), ['control', 'preinst'])
            guard = (control / 'preinst').read_text()
            self.assertIn('dpkg-query -S', guard)
            self.assertNotIn('rm ', guard)
            with patch.object(DEB, 'verify_android'), self.assertRaises(ValueError):
                DEB.build(binary, '0.1.0-preview.2', root / 'packages')


if __name__ == '__main__':
    unittest.main()
