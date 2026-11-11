#!/usr/bin/env python3
"""Freeze this model/configs, run real TLC, require exact expected violations."""
import argparse
import concurrent.futures
import hashlib
import json
from pathlib import Path
import re
import subprocess
import time


def digest(data):
    return hashlib.sha256(data).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output-dir', type=Path, required=True)
    parser.add_argument('--jar', type=Path, default=Path.home()/'.cache/wasmtime-gc-tlc/scan-capture-supersession-parent-final/tools/tla2tools.jar')
    parser.add_argument('--timeout', type=int, default=120)
    args = parser.parse_args()
    root = Path(__file__).resolve().parent
    out = args.output_dir.resolve()
    out.mkdir(parents=True, exist_ok=False)
    inputs = out/'inputs'
    inputs.mkdir()
    sources = {p.name: p.read_bytes() for p in root.iterdir() if p.suffix in ('.tla','.cfg') or p.name in ('check.py','checks.json')}
    for name, data in sources.items():
        (inputs/name).write_bytes(data)
        (inputs/name).chmod(0o444)
    jar = args.jar.resolve()
    freeze = {'inputs': {n:digest(b) for n,b in sources.items()}, 'jar':str(jar), 'jar_sha256':digest(jar.read_bytes()), 'java':subprocess.run(['java','-version'],capture_output=True,text=True).stderr}
    (out/'freeze.json').write_text(json.dumps(freeze,indent=2)+'\n')
    cases = json.loads(sources['checks.json'])
    def run(case):
        folder = out/case['name']
        folder.mkdir()
        (folder/'tmp').mkdir()
        command=['java','-Djava.io.tmpdir='+str(folder/'tmp'),'-Xmx512m','-XX:+UseParallelGC','-cp',str(jar),'tlc2.TLC','-workers','2','-seed','1','-fp','0','-metadir',str(folder/'states'),'-config',str(inputs/(case['name']+'.cfg')),str(inputs/case['module'])]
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
        elif case['expect']=='temporal':
            matched=code==13 and 'Temporal properties were violated' in txt and len(trace)>1
        else:
            matched=code==12 and violations==[case['invariant']] and len(trace)>1
        result={**case,'matched':bool(matched),'returncode':code,'counts':counts[-1] if counts else None,'depth':int(depth[-1]) if depth else None,'violations':violations,'trace':trace,'seconds':time.monotonic()-start,'command':command,'log_sha256':digest(data)}
        print(('PASS ' if matched else 'FAIL ')+case['name'],flush=True)
        return result
    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        results=list(pool.map(run,cases))
    unchanged=all(digest((inputs/n).read_bytes())==v for n,v in freeze['inputs'].items()) and digest(jar.read_bytes())==freeze['jar_sha256']
    report={'matched':unchanged and all(r['matched'] for r in results),'frozen_inputs_unchanged':unchanged,'checks':results}
    (out/'report.json').write_text(json.dumps(report,indent=2)+'\n')
    return 0 if report['matched'] else 1

if __name__=='__main__':
    raise SystemExit(main())
