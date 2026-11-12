#!/usr/bin/env python3
"""Run all bounded models, verify unchanged sources, and bundle exact evidence."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
HERE = Path(__file__).resolve().parent

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def sources():
    paths = [*HERE.glob('*.tla'),*HERE.glob('*.cfg'),*HERE.glob('*.py'),HERE/'README.md']
    return {p.name:sha(p) for p in sorted(paths)}

def main():
    before = sources()
    codes = []
    for runner in ['check.py','check_refinements.py']:
        codes.append(subprocess.run([sys.executable,str(HERE/runner)],cwd=HERE).returncode)
    after = sources()
    evidence = HERE/'evidence'
    reports = [json.loads((evidence/name).read_text()) for name in ['checks.json','refinement-checks.json']]
    results = [r for report in reports for r in report['results']]
    passed = before == after and codes == [0,0] and all(r['passed'] for r in results)
    summary = {'passed':passed,'runner_exit_codes':codes,'sources_unchanged':before==after,
               'source_sha256':after,'jar_sha256':reports[0]['jar_sha256'],
               'java':reports[0]['java'],'results':results,
               'log_sha256':{p.name:sha(p) for p in sorted(evidence.glob('*.log'))}}
    (evidence/'summary.json').write_text(json.dumps(summary,indent=2)+'\n')
    print(json.dumps({'passed':passed,'checks':len(results),'sources_unchanged':before==after}),flush=True)
    return 0 if passed else 1
if __name__ == '__main__':
    raise SystemExit(main())
