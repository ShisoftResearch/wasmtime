from pathlib import Path
import os, sys, json, subprocess, tempfile, tomllib, hashlib
ROOT = Path(__file__).resolve().parents[6]
sys.path.insert(0, str(ROOT / 'experiments/transaction-components/concurrent-gc/pause-reduction/measurements'))
from runner_metadata import source_hashes
TARGET = Path('/home/shisoft/.cache/wasmtime-other-component-modules/target')
HERE = Path(__file__).resolve().parent
DEFAULT = tomllib.loads((ROOT / 'crates/wasmtime/Cargo.toml').read_text())['features']['default']
BASE = [f for f in DEFAULT if f != 'transaction-gc-retained']
PROFILES = {
    'offset-mvcc': ([], ['transaction-gc-parallel', 'transaction-address-offset', 'transaction-mvcc']),
    'parallel-only-offset': (['--no-default-features'], BASE + ['transaction-gc-parallel', 'transaction-address-offset']),
    'without-persistent-collector': (['--no-default-features'], BASE),
}
sources = source_hashes(ROOT)
report = dict(scope='Production library compilation, no test-only cfg', source_sha256=sources, cases=[])
with tempfile.TemporaryDirectory(prefix='gc-pause-check-', dir=TARGET.parent) as temporary:
    for name, (options, features) in PROFILES.items():
        command = ['cargo', 'check', '--offline', '--locked', '-j4', '--target-dir', str(TARGET), '-p', 'wasmtime', *options, '--features', ','.join(features), '--lib']
        log = HERE / (name + '.log')
        print(name, 'running', flush=True)
        with log.open('w') as output:
            result = subprocess.run(command, cwd=ROOT, stdout=output, stderr=subprocess.STDOUT, env=dict(os.environ, TMPDIR=temporary))
        unchanged = source_hashes(ROOT) == sources
        report['cases'].append(dict(profile=name, command=command, exit_code=result.returncode, source_unchanged=unchanged, log_sha256=hashlib.sha256(log.read_bytes()).hexdigest()))
        (HERE / 'results.json').write_text(json.dumps(report, indent=2) + '\n')
        print(name, result.returncode, flush=True)
        if result.returncode or not unchanged:
            raise SystemExit(1)
