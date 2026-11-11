#!/usr/bin/env python3
"""Freeze real TLC inputs/source snapshots and require exact matrix outcomes."""
import argparse
import concurrent.futures
from datetime import datetime, timezone
import gzip
import hashlib
import json
from pathlib import Path
import platform
import re
import shutil
import subprocess
import time


def digest(data):
    return hashlib.sha256(data).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output-dir', type=Path, required=True)
    parser.add_argument('--jar', type=Path, default=Path(__file__).resolve().parent/'evidence-final/tools/tla2tools.jar')
    parser.add_argument('--timeout', type=int, default=120)
    parser.add_argument('--source-root', type=Path)
    args = parser.parse_args()
    root = Path(__file__).resolve().parent
    source_root = args.source_root or Path(subprocess.check_output(['git','rev-parse','--show-toplevel'],cwd=root,text=True).strip())
    out = args.output_dir.resolve()
    out.mkdir(parents=True, exist_ok=False)
    inputs = out/'inputs'
    inputs.mkdir()
    sources = {p.name: p.read_bytes() for p in root.iterdir() if p.suffix in ('.tla','.cfg') or p.name in ('check.py','checks.json','make_cases.py','source-files.json')}
    for name, data in sources.items():
        (inputs/name).write_bytes(data)
        (inputs/name).chmod(0o444)
    (out/'tools').mkdir()
    jar = out/'tools/tla2tools.jar'
    jar.write_bytes(args.jar.resolve().read_bytes())
    jar.chmod(0o444)
    runtime = {}
    for name in json.loads(sources['source-files.json']):
        data = (source_root/name).read_bytes()
        dest = out/'runtime-source'/name
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(data)
        dest.chmod(0o444)
        runtime[name] = digest(data)
    freeze = {'inputs': {n:digest(b) for n,b in sources.items()}, 'runtime_source':runtime,
              'jar':'tools/tla2tools.jar', 'jar_sha256':digest(jar.read_bytes()),
              'java':subprocess.run(['java','-version'],capture_output=True,text=True).stderr,
              'platform':platform.platform(), 'utc':datetime.now(timezone.utc).isoformat(),
              'head':subprocess.check_output(['git','rev-parse','HEAD'],cwd=source_root,text=True).strip(),
              'scope':'Bounded abstract protocol, no runtime edits or benchmark',
              'author':'Codex GPT-6', 'reviewer_model':'gpt-6-astra',
              'reviewer_thread':'01a1c82a-b384-7ab1-8b69-8d1529b1a299'}
    (out/'freeze.json').write_text(json.dumps(freeze,indent=2)+'\n')
    cases = json.loads(sources['checks.json'])
    def run(case):
        folder = out/case['name']
        folder.mkdir()
        (folder/'tmp').mkdir()
        command=['java','-Djava.io.tmpdir='+str(folder/'tmp'),'-Xmx512m','-XX:+UseParallelGC','-cp',str(jar),'tlc2.TLC','-workers','1','-seed','1','-fp','0','-metadir',str(folder/'states'),'-config',str(inputs/(case['name']+'.cfg')),str(inputs/case['module'])]
        start=time.monotonic()
        with (folder/'tlc.log').open('w') as log:
            try:
                code=subprocess.run(command,cwd=folder,stdout=log,stderr=subprocess.STDOUT,timeout=args.timeout,check=False).returncode
            except subprocess.TimeoutExpired:
                code=None
        data=(folder/'tlc.log').read_bytes()
        txt=data.decode(errors='replace')
        violations=re.findall(r'Error: Invariant (\w+) is violated',txt)
        trace=re.findall(r'State \d+: <([^>]+)>',txt)
        counts=re.findall(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue',txt)
        depth=re.findall(r'The depth of the complete state graph search is (\d+)',txt)
        if case['expect']=='pass':
            matched=code==0 and 'No error has been found' in txt and counts and counts[-1][2]=='0' and not violations
        else:
            matched=code==12 and violations==[case['invariant']] and len(trace)>1
        result={**case,'matched':bool(matched),'returncode':code,'counts':counts[-1] if counts else None,'depth':int(depth[-1]) if depth else None,'violations':violations,'trace':trace,'seconds':time.monotonic()-start,'command':command,'log_sha256':digest(data)}
        # Only checker logs are evidence; TLC's temporary queue/trace modules
        # are reproducible work files. All removals are under this fresh run.
        shutil.rmtree(folder)
        folder.mkdir()
        (folder/'tlc.log.gz').write_bytes(gzip.compress(data,mtime=0))
        print(('PASS ' if matched else 'FAIL ')+case['name'],flush=True)
        return result
    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        results=list(pool.map(run,cases))
    unchanged=all(digest((inputs/n).read_bytes())==v for n,v in freeze['inputs'].items()) and digest(jar.read_bytes())==freeze['jar_sha256']
    snapshot_unchanged=all(digest((out/'runtime-source'/n).read_bytes())==v for n,v in runtime.items())
    live_unchanged=all(digest((source_root/n).read_bytes())==v for n,v in runtime.items())
    report={'matched':unchanged and snapshot_unchanged and all(r['matched'] for r in results),
            'frozen_inputs_unchanged':unchanged,'frozen_source_unchanged':snapshot_unchanged,
            'live_source_unchanged_during_run':live_unchanged,'checks':results}
    (out/'report.json').write_text(json.dumps(report,indent=2)+'\n')
    manifest={str(p.relative_to(out)):digest(p.read_bytes()) for p in sorted(out.rglob('*')) if p.is_file()}
    (out/'SHA256.json').write_text(json.dumps(manifest,indent=2)+'\n')
    return 0 if report['matched'] else 1

if __name__=='__main__':
    raise SystemExit(main())
