"""Regress GitHub's tilde normalization before any draft can become public."""
import copy
import hashlib
import importlib.util
from pathlib import Path
import tempfile
import unittest
import subprocess
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / 'verify_published.py'
SPEC = importlib.util.spec_from_file_location('verify_published', SCRIPT)
VERIFY = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(VERIFY)
TAG = 'cli-v0.1.0-preview.4'


class PublicationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.directory = Path(self.temp.name)
        self.name = 'lll-agent_0.1.0-preview.4_aarch64.deb'
        data = b'unit fixture, not a real package'
        (self.directory / self.name).write_bytes(data)
        (self.directory / 'SHA256SUMS').write_text(f'{hashlib.sha256(data).hexdigest()}  {self.name}\n')
        self.metadata = {'tag_name': TAG, 'draft': True, 'assets': [
            {'name': name, 'size': size, 'digest': digest}
            for name, (size, digest) in VERIFY.expected_assets(self.directory).items()]}

    def tearDown(self):
        self.temp.cleanup()

    def test_draft_is_resolved_by_numeric_release_id_not_public_tag_endpoint(self):
        api = 'https://api.github.com/repos/AndyerNotFound/LLL-Agent/releases/123'
        responses = [subprocess.CompletedProcess([], 0, api + '\n'),
                     subprocess.CompletedProcess([], 0, '{"draft":true}')]
        with patch.object(VERIFY.subprocess, 'run', side_effect=responses) as run:
            self.assertEqual(VERIFY.load_metadata(TAG), {'draft': True})
        self.assertEqual(run.call_args_list[1].args[0], ['gh', 'api', api])
        self.assertNotIn('/releases/tags/', str(run.call_args_list))

    def test_unexpected_draft_resolver_location_is_rejected(self):
        response = subprocess.CompletedProcess([], 0, 'https://attacker.invalid/releases/1')
        with patch.object(VERIFY.subprocess, 'run', return_value=response), self.assertRaises(ValueError):
            VERIFY.load_metadata(TAG)

    def test_exact_draft_payload_passes(self):
        self.assertEqual(VERIFY.verify(self.directory, self.metadata, TAG), 2)

    def test_github_renaming_is_a_hard_failure(self):
        altered = copy.deepcopy(self.metadata)
        altered['assets'][0]['name'] = 'lll-agent_0.1.0.preview.4_aarch64.deb'
        with self.assertRaises(ValueError):
            VERIFY.verify(self.directory, altered, TAG)

    def test_tilde_is_forbidden_in_attachment_checksum_names(self):
        sums = self.directory / 'SHA256SUMS'
        sums.write_text(sums.read_text().replace('0.1.0-preview.4', '0.1.0~preview.4'))
        with self.assertRaises(ValueError):
            VERIFY.expected_assets(self.directory)

    def test_missing_duplicate_altered_digest_or_size_cannot_publish(self):
        mutations = [lambda x: x['assets'].pop(),
                     lambda x: x['assets'].append(x['assets'][0]),
                     lambda x: x['assets'][0].update(digest='sha256:' + '0' * 64),
                     lambda x: x['assets'][0].update(size=0)]
        for mutate in mutations:
            altered = copy.deepcopy(self.metadata)
            mutate(altered)
            with self.assertRaises(ValueError):
                VERIFY.verify(self.directory, altered, TAG)

    def test_already_public_or_wrong_tag_is_not_accepted_as_a_verified_draft(self):
        for values in [{'draft': False}, {'tag_name': 'cli-v0.0.0'}]:
            altered = copy.deepcopy(self.metadata)
            altered.update(values)
            with self.assertRaises(ValueError):
                VERIFY.verify(self.directory, altered, TAG)


if __name__ == '__main__':
    unittest.main()
