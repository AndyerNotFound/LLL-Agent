#!/usr/bin/env python3
"""Gate publication against actual GitHub asset names, sizes and SHA256 digests."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess

REPOSITORY = 'AndyerNotFound/LLL-Agent'
SAFE_NAME = re.compile(r'[A-Za-z0-9][A-Za-z0-9._-]*')


def expected_assets(directory):
    expected = {}
    sums = directory / 'SHA256SUMS'
    for line in sums.read_text().splitlines():
        match = re.fullmatch(r'([0-9a-f]{64})  ([A-Za-z0-9][A-Za-z0-9._-]*)', line)
        if match is None:
            raise ValueError('unsafe GitHub filename or malformed checksum entry')
        digest, name = match.groups()
        if name in expected:
            raise ValueError('duplicate checksum name')
        path = directory / name
        if path.is_symlink() or not path.is_file():
            raise ValueError('missing or unsafe local asset')
        if hashlib.sha256(path.read_bytes()).hexdigest() != digest:
            raise ValueError('local asset digest changed')
        expected[name] = (path.stat().st_size, 'sha256:' + digest)
    expected['SHA256SUMS'] = (sums.stat().st_size, 'sha256:' + hashlib.sha256(sums.read_bytes()).hexdigest())
    return expected


def verify(directory, metadata, tag):
    if metadata.get('tag_name') != tag or not metadata.get('draft'):
        raise ValueError('only the exact draft release can pass the pre-publication gate')
    expected = expected_assets(directory)
    actual = {}
    for asset in metadata.get('assets', []):
        name = asset.get('name', '')
        if SAFE_NAME.fullmatch(name) is None or name in actual:
            raise ValueError('unsafe or duplicate remote attachment name')
        actual[name] = (asset.get('size'), asset.get('digest'))
    if actual != expected:
        raise ValueError('GitHub renamed, omitted or altered an attachment; draft will not be published')
    return len(actual)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('tag')
    args = parser.parse_args()
    if not re.fullmatch(r'cli-v[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9]+(?:[.-][A-Za-z0-9]+)*)?', args.tag):
        raise ValueError('unsafe release tag')
    result = subprocess.run(['gh', 'api', f'repos/{REPOSITORY}/releases/tags/{args.tag}'],
                            check=True, capture_output=True, text=True, timeout=60)
    count = verify(args.directory, json.loads(result.stdout), args.tag)
    print(f'PASS: all {count} draft attachment names, sizes and SHA256 digests match GitHub.')


if __name__ == '__main__':
    main()
