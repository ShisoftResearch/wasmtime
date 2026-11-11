#!/usr/bin/env python3
"""Verify a completed check.py run, gzip logs, remove TLC scratch, hash archive."""
import argparse
import gzip
import hashlib
import json
from pathlib import Path
import shutil


def digest(data):
    return hashlib.sha256(data).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output_dir', type=Path)
    args = parser.parse_args()
    out = args.output_dir.resolve()
    root = Path(__file__).resolve().parent
    if out.parent != root:
        raise SystemExit('Archive must be a direct child of this model folder')
    report = json.loads((out/'report.json').read_text())
    freeze = json.loads((out/'freeze.json').read_text())
    if not report['matched'] or not report['frozen_inputs_unchanged']:
        raise SystemExit('Refusing to archive an unsuccessful run')
    for name, expected in freeze['inputs'].items():
        if digest((out/'inputs'/name).read_bytes()) != expected:
            raise SystemExit('Frozen input changed: '+name)
    logs = {}
    # Verify every original before changing any file.
    for case in report['checks']:
        log = out/case['name']/'tlc.log'
        compressed = log.with_suffix('.log.gz')
        raw = log.read_bytes() if log.exists() else gzip.decompress(compressed.read_bytes())
        if digest(raw) != case['log_sha256']:
            raise SystemExit('Log changed: '+case['name'])
        logs[case['name']] = raw
    for name, raw in logs.items():
        folder = out/name
        (folder/'tlc.log.gz').write_bytes(gzip.compress(raw, mtime=0))
        (folder/'tlc.log').unlink(missing_ok=True)
        for scratch in ('states', 'tmp'):
            if (folder/scratch).exists():
                shutil.rmtree(folder/scratch)
    hashes = {str(p.relative_to(out)): digest(p.read_bytes())
              for p in sorted(out.rglob('*'))
              if p.is_file() and p.name != 'archive.json'}
    (out/'archive.json').write_text(json.dumps({
        'sha256': hashes,
        'log_original_sha256': {name: digest(raw) for name, raw in logs.items()},
        'note': 'report.json log_sha256 hashes decompressed bytes; commands are original run commands.'
    }, indent=2)+'\n')
    print(f'Archived and verified {len(logs)} TLC logs')


if __name__ == '__main__':
    main()
