#!/usr/bin/env python3
"""Fail closed unless all six target outputs exist, then create release checksums."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import tomllib

ROOT = Path(__file__).resolve().parents[1]
TARGETS = ['x86_64-pc-windows-msvc', 'x86_64-unknown-linux-musl',
           'aarch64-unknown-linux-musl', 'x86_64-apple-darwin', 'aarch64-apple-darwin']


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    args = parser.parse_args()
    version = tomllib.loads((ROOT / 'crates/lll-agent-cli/Cargo.toml').read_text())['package']['version']
    expected = [f'lll-agent-{t}' + ('.zip' if 'windows' in t else '.tar.gz') for t in TARGETS]
    expected += ['lll-agent-x86_64-pc-windows-msvc.msi',
                 f'lll-agent_{version}_aarch64.deb']
    for name in expected:
        if any(character not in 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._-' for character in name):
            raise ValueError('release filename would be normalized by GitHub')
        path = args.directory / name
        if path.is_symlink() or not path.is_file() or path.stat().st_size == 0:
            raise ValueError(f'missing or unsafe target output: {name}')
    for name in ['install.sh', 'install.ps1']:
        shutil.copyfile(ROOT / 'install' / name, args.directory / name)
        expected.append(name)
    manifest = {'schema': 1, 'version': version, 'preview': True,
                'targets': TARGETS + ['aarch64-linux-android'],
                'source': f'https://github.com/AndyerNotFound/LLL-Agent/tree/cli-v{version}',
                'desktop_code_signing': False, 'model_runtime': False,
                'termux': {'abi': 'Bionic', 'architecture': 'aarch64', 'android_min_api': 24,
                           'prefix': '/data/data/com.termux/files/usr', 'package_manager': 'apt'}}
    (args.directory / 'release-manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
    expected.append('release-manifest.json')
    sums = ''.join(f'{hashlib.sha256((args.directory / name).read_bytes()).hexdigest()}  {name}\n' for name in sorted(expected))
    (args.directory / 'SHA256SUMS').write_text(sums)
    print('Validated all six targets and wrote SHA256SUMS.')


if __name__ == '__main__':
    main()
