#!/usr/bin/env python3
"""Install the actual native release archive, run diagnostics/demo, then uninstall."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('archive', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='lll-native-smoke-') as temporary:
        root = Path(temporary).resolve()
        source = root / 'source/cli-v0.1.0-preview.2'
        source.mkdir(parents=True)
        shutil.copyfile(args.archive, source / args.archive.name)
        (source / 'SHA256SUMS').write_text(f'{hashlib.sha256(args.archive.read_bytes()).hexdigest()}  {args.archive.name}\n')
        directory = root / 'install with spaces'
        env = dict(os.environ, HOME=str(root), SHELL='/bin/sh')
        command = ['sh', str(ROOT / 'install/install.sh'), '--install-dir', str(directory),
                   '--allow-local-source', '--download-base', str(source.parent), '--no-modify-path']
        try:
            subprocess.run(command, check=True, env=env, timeout=40)
            binary = directory / 'lll-agent'
            for arguments in [['doctor', '--json'], ['demo', '--route', 'fallback', '--json'],
                              ['demo', '--decision', 'deny', '--json']]:
                report = json.loads(subprocess.check_output([str(binary)] + arguments, env=env, timeout=15))
                if not report['success']:
                    raise ValueError('native smoke report failed')
            subprocess.run(command, check=True, env=env, timeout=40)
        finally:
            if (directory / '.lll-agent-receipt').exists():
                subprocess.run(command + ['--uninstall'], check=True, env=env, timeout=15)
        if (directory / 'lll-agent').exists():
            raise ValueError('uninstall failed')
        print(f'PASS: real release install/doctor/approve/deny/reinstall/uninstall on {platform.system()}.')


if __name__ == '__main__':
    main()
