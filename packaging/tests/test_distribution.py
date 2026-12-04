"""Pure release-tool tests; no network, native compilation or published releases."""
import contextlib
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]


def load(name, relative):
    spec = importlib.util.spec_from_file_location(name, ROOT / relative)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


DIST = load('pinned_dist', 'packaging/install_dist.py')
ASSEMBLE = load('assemble_dist', 'packaging/assemble.py')


class DistributionTests(unittest.TestCase):
    def test_msi_is_per_user_with_stable_component_ownership(self):
        import xml.etree.ElementTree as xml
        root = xml.parse(ROOT / 'crates/lll-agent-cli/wix/main.wxs').getroot()
        namespace = {'w': 'http://schemas.microsoft.com/wix/2006/wi'}
        package = root.find('w:Product/w:Package', namespace)
        self.assertEqual(package.attrib['InstallScope'], 'perUser')
        self.assertEqual(package.attrib['InstallPrivileges'], 'limited')
        self.assertIsNotNone(root.find('.//w:Directory[@Id="LocalAppDataFolder"]', namespace))
        for component in root.findall('.//w:Component', namespace):
            # WiX CNDL0230: file + registry keypath components need fixed GUIDs.
            self.assertNotEqual(component.attrib['Guid'], '*')
        for entry in root.findall('.//w:Environment', namespace):
            self.assertEqual(entry.attrib.get('System'), 'no')

    def test_checksum_gate_rejects_upstream_bytes_before_extraction(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary) / 'tools'
            with patch.object(sys, 'argv', ['install_dist.py', str(output)]), \
                    patch.object(DIST.platform, 'system', return_value='Linux'), \
                    patch.object(DIST.platform, 'machine', return_value='aarch64'), \
                    patch.object(DIST.urllib.request, 'urlopen', return_value=io.BytesIO(b'invalid tool')):
                with self.assertRaises(ValueError):
                    DIST.main()
            self.assertFalse(output.exists())

    def test_pinned_upstream_extracts_only_the_expected_binary(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary) / 'tools'
            data = io.BytesIO()
            with tarfile.open(fileobj=data, mode='w:xz') as archive:
                for name, content in [('cargo-dist-test/dist', b'fixture executable'), ('unwanted', b'never extracted')]:
                    info = tarfile.TarInfo(name)
                    info.size = len(content)
                    archive.addfile(info, io.BytesIO(content))
            payload = data.getvalue()
            pins = {('Linux', 'aarch64'): ('test', hashlib.sha256(payload).hexdigest())}
            with patch.object(sys, 'argv', ['install_dist.py', str(output)]), \
                    patch.object(DIST.platform, 'system', return_value='Linux'), \
                    patch.object(DIST.platform, 'machine', return_value='aarch64'), \
                    patch.object(DIST, 'PINS', pins), \
                    patch.object(DIST.urllib.request, 'urlopen', return_value=io.BytesIO(payload)), \
                    contextlib.redirect_stdout(io.StringIO()):
                DIST.main()
            self.assertEqual(sorted(p.name for p in output.iterdir()), ['dist'])

    def test_incomplete_bundle_cannot_get_a_release_checksum(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary)
            with patch.object(sys, 'argv', ['assemble.py', str(output)]), self.assertRaises(ValueError):
                ASSEMBLE.main()
            self.assertFalse((output / 'SHA256SUMS').exists())

    def test_complete_bundle_checksums_match_every_published_asset(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary)
            expected = ['lll-agent-' + target + ('.zip' if 'windows' in target else '.tar.gz') for target in ASSEMBLE.TARGETS]
            expected += ['lll-agent-x86_64-pc-windows-msvc.msi', 'lll-agent_0.1.0~preview.1_aarch64.deb']
            for name in expected:
                (output / name).write_bytes(b'test fixture, not an actual release')
            with patch.object(sys, 'argv', ['assemble.py', str(output)]), contextlib.redirect_stdout(io.StringIO()):
                ASSEMBLE.main()
            lines = (output / 'SHA256SUMS').read_text().splitlines()
            for line in lines:
                checksum, name = line.split('  ')
                self.assertEqual(hashlib.sha256((output / name).read_bytes()).hexdigest(), checksum)
            manifest = json.loads((output / 'release-manifest.json').read_text())
            self.assertEqual(len(manifest['targets']), 6)
            self.assertFalse(manifest['model_runtime'])
            self.assertFalse(manifest['desktop_code_signing'])
            self.assertEqual(len(lines), len(list(output.iterdir())) - 1)


if __name__ == '__main__':
    unittest.main()
