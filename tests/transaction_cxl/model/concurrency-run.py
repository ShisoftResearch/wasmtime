#!/usr/bin/env python3
"""Bounded exhaustive TLC checks; exit nonzero on timeout or wrong counterexample."""
import hashlib, json, pathlib, re, shutil, subprocess, sys, tempfile, time
ROOT = pathlib.Path(__file__).resolve().parent
JAR = pathlib.Path('/home/shisoft/.cache/wasmtime-gc-tlc/relocation-packing-2026-11-09/tla2tools.jar')
SHA = '936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88'
assert hashlib.sha256(JAR.read_bytes()).hexdigest() == SHA, 'TLC jar hash mismatch'
expected = {'default': None, 'witness-partial': 'NoPartialWitness',
'witness-superseded': 'NoSupersededWitness', 'witness-late': 'NoLateWitness',
'witness-recovery': 'NoRecoveryWitness', 'witness-cas': 'NoCASWitness',
'negative-regress': 'NoRegression', 'negative-liveDrain': 'ExactSnapshot',
'negative-falseAck': 'FenceSound', 'negative-staleEpochAck': 'EpochSafety',
'negative-nonlinearCAS': 'CASLinearizable'}
CACHE = pathlib.Path.home() / '.cache/wasmtime-cxl-failures/tlc'
CACHE.mkdir(parents=True, exist_ok=True)
results = []
for case in (sys.argv[1:] or expected):
    wanted = expected[case]
    start = time.monotonic()
    with tempfile.TemporaryDirectory(prefix='concurrency-'+case+'-', dir=CACHE) as temporary:
        work = pathlib.Path(temporary)
        shutil.copy2(ROOT / 'Concurrency.tla', work)
        shutil.copy2(ROOT / ('concurrency-'+case+'.cfg'), work)
        (work / 'tmp').mkdir()
        command = ['java', '-Xmx1536m', '-Djava.io.tmpdir='+str(work / 'tmp'),
            '-cp', str(JAR), 'tlc2.TLC', '-workers', '1', '-cleanup',
            '-metadir', str(work / 'states'),
            '-config', 'concurrency-'+case+'.cfg', 'Concurrency.tla']
        try:
            run = subprocess.run(command, cwd=work, capture_output=True, text=True, timeout=55)
            output, code = run.stdout+run.stderr, run.returncode
        except subprocess.TimeoutExpired as exc:
            output = (exc.stdout or b'').decode()+(exc.stderr or b'').decode()
            code = 'timeout'
    (ROOT / ('concurrency-'+case+'.log')).write_text(output)
    ok = (code == 0 and 'Model checking completed. No error has been found.' in output) if wanted is None else (
        code == 12 and 'Invariant '+wanted+' is violated.' in output)
    counts = re.findall(r"(\d+) states generated, (\d+) distinct states found, (\d+) states left on queue", output)
    results.append(dict(case=case, expected=wanted, exit=code, passed=ok,
                        states=counts[-1] if counts else None,
                        seconds=round(time.monotonic()-start,2)))
    print(json.dumps(results[-1]), flush=True)
(ROOT / 'concurrency-results.json').write_text(json.dumps(dict(jar_sha256=SHA, model_sha256=hashlib.sha256((ROOT / "Concurrency.tla").read_bytes()).hexdigest(), results=results), indent=2)+'\n')
sys.exit(0 if all(r['passed'] for r in results) else 1)
