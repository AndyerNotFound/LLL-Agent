#!/usr/bin/env python3
"""Package an already-built Android binary. Never compiles or invokes Cargo."""
import argparse
import math
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

PREFIX = '/data/data/com.termux/files/usr'
REPOSITORY = 'https://github.com/AndyerNotFound/LLL-Agent'
VERSION_PATTERN = r'[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9]+(?:[.-][A-Za-z0-9]+)*)?'


def deb_version(version):
    if not re.fullmatch(VERSION_PATTERN, version):
        raise ValueError('invalid CLI version')
    return version.replace('-', '~', 1)


def verify_android(binary):
    if binary.is_symlink() or not binary.is_file():
        raise ValueError('binary must be a regular file')
    result = subprocess.run(['readelf', '-h', '-l', '-d', str(binary)],
                            check=True, capture_output=True, text=True, timeout=30)
    output = result.stdout
    if not re.search(r'Machine:\s+AArch64', output):
        raise ValueError('Termux DEB requires AArch64 ELF')
    if '[Requesting program interpreter: /system/bin/linker64]' not in output:
        raise ValueError('Android/Bionic interpreter is required; Linux binaries are forbidden')
    needed = set(re.findall(r'\(NEEDED\).*\[([^]]+)\]', output))
    if not needed or not needed <= {'libc.so', 'libdl.so', 'libm.so', 'liblog.so', 'libandroid.so'}:
        raise ValueError('binary requires an unbundled non-system library')


def build(binary, version, output_dir):
    version_deb = deb_version(version)
    verify_android(binary)
    output_dir.mkdir(parents=True, exist_ok=True)
    output = output_dir / f'lll-agent_{version_deb}_aarch64.deb'
    if output.exists() or output.is_symlink():
        raise ValueError('refusing to overwrite an existing package')
    with tempfile.TemporaryDirectory(prefix='lll-agent-deb-') as temporary:
        root = Path(temporary) / 'root'
        control = root / 'DEBIAN'
        bindir = root / PREFIX.lstrip('/') / 'bin'
        docdir = root / PREFIX.lstrip('/') / 'share/doc/lll-agent'
        for directory in (control, bindir, docdir):
            directory.mkdir(parents=True, exist_ok=True)
            directory.chmod(0o755)
        shutil.copyfile(binary, bindir / 'lll-agent')
        (bindir / 'lll-agent').chmod(0o755)
        license_file = Path(__file__).resolve().parents[2] / 'LICENSE'
        shutil.copyfile(license_file, docdir / 'LICENSE')
        (docdir / 'LICENSE').chmod(0o644)
        size = math.ceil((binary.stat().st_size + license_file.stat().st_size) / 1024)
        (control / 'control').write_text(
            f'Package: lll-agent\nVersion: {version_deb}\nArchitecture: aarch64\n'
            f'Maintainer: LLL-Agent contributors <AndyerNotFound@users.noreply.github.com>\n'
            f'Installed-Size: {size}\nHomepage: {REPOSITORY}\n'
            'Section: utils\nPriority: optional\n'
            'Description: Native LLL-Agent CLI preview for Termux\n'
            ' Offline SQLite diagnostics and real hierarchical tool-approval demonstrations.\n'
            ' No model requests or API keys are used in this preview. Android 7+ required.\n',
            encoding='utf-8')
        (control / 'control').chmod(0o644)
        # Guard direct `apt install ./...deb` too, not only the convenience installer.
        (control / 'preinst').write_text(f'''#!{PREFIX}/bin/sh
set -eu
[ "${{PREFIX:-}}" = '{PREFIX}' ] || {{ echo 'Requires standard com.termux prefix.' >&2; exit 1; }}
[ "$(dpkg --print-architecture)" = aarch64 ] || {{ echo 'Requires aarch64 Termux userspace.' >&2; exit 1; }}
[ ! -e '{PREFIX}/bin/.lll-agent-receipt' ] || {{ echo 'Remove the script-managed installation first.' >&2; exit 1; }}
if [ -e '{PREFIX}/bin/lll-agent' ] || [ -L '{PREFIX}/bin/lll-agent' ]; then
    dpkg-query -S '{PREFIX}/bin/lll-agent' 2>/dev/null | grep -q '^lll-agent:' || {{ echo 'Refusing to overwrite a foreign binary.' >&2; exit 1; }}
fi
''', encoding='utf-8')
        (control / 'preinst').chmod(0o755)
        env = dict(os.environ, SOURCE_DATE_EPOCH=os.environ.get('SOURCE_DATE_EPOCH', '0'))
        subprocess.run(['dpkg-deb', '--root-owner-group', '-Zxz', '--build', str(root), str(output)],
                       check=True, env=env, timeout=60)
    return output


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', required=True, type=Path)
    parser.add_argument('--version', required=True)
    parser.add_argument('--output-dir', required=True, type=Path)
    args = parser.parse_args()
    print(build(args.binary, args.version, args.output_dir))


if __name__ == '__main__':
    main()
