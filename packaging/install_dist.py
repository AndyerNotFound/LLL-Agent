#!/usr/bin/env python3
"""Fetch a pinned upstream cargo-dist binary, verify SHA256, extract only that file."""
import argparse
import hashlib
import io
from pathlib import Path
import platform
import tarfile
import urllib.request
import zipfile

VERSION = '0.34.0'
PINS = {
    ('Linux', 'x86_64'): ('x86_64-unknown-linux-gnu', '7fee44ff3ff71ed0064b32d4ec62fee6b58bd37c5887b12a86aedddc5af0c7b5'),
    ('Linux', 'aarch64'): ('aarch64-unknown-linux-gnu', '58efb33edf01342875bfd0c3ce2befa9d73075579ca1b3e5dd75b98c88f92e83'),
    ('Darwin', 'x86_64'): ('x86_64-apple-darwin', '6aa89bb1e7c18f51ae8b148ce2fc6ab00ac46ed8173d4f2ed9afa12101218773'),
    ('Darwin', 'arm64'): ('aarch64-apple-darwin', 'd1eec30e63eed23e5a5bd48fe96eae314799811bffca254ec1d2264638ba1890'),
    ('Windows', 'AMD64'): ('x86_64-pc-windows-msvc', '7bb53fbc998321f77a3bbb044084a52747c8ed041cf6d6a604802aa57b9c80c6'),
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    args = parser.parse_args()
    target, digest = PINS[(platform.system(), platform.machine())]
    windows = platform.system() == 'Windows'
    extension = '.zip' if windows else '.tar.xz'
    name = f'cargo-dist-{target}{extension}'
    url = f'https://github.com/axodotdev/cargo-dist/releases/download/v{VERSION}/{name}'
    request = urllib.request.Request(url, headers={'User-Agent': 'LLL-Agent-CI'})
    with urllib.request.urlopen(request, timeout=120) as response:
        data = response.read(32 * 1024 * 1024)
        if response.read(1):
            raise ValueError('oversized upstream tool')
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError('upstream tool SHA256 mismatch')
    binary = 'dist.exe' if windows else 'dist'
    member = binary if windows else f'cargo-dist-{target}/{binary}'
    if windows:
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            content = archive.read(member)
    else:
        with tarfile.open(fileobj=io.BytesIO(data)) as archive:
            entry = archive.getmember(member)
            if not entry.isfile():
                raise ValueError('upstream tool is not a regular file')
            content = archive.extractfile(entry).read()
    args.directory.mkdir(parents=True, exist_ok=True)
    output = args.directory / binary
    output.write_bytes(content)
    output.chmod(0o755)
    print(f'Verified cargo-dist {VERSION}: {output}')


if __name__ == '__main__':
    main()
