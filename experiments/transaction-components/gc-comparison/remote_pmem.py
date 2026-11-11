#!/usr/bin/env python3
"""Qualify native cache-line persistence only after all GC timing has finished."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import time

WORK = Path.home() / '.cache/wasmtime-gc-comparison'
SOURCE = WORK / 'src'
LOGS = WORK / 'pmem-results'
LOGS.mkdir(exist_ok=True)
for phase, count in [('matrix', 288), ('full', 72)]:
    rows = json.loads((WORK / 'results' / phase / 'results.json').read_text())
    assert len(rows) == count and all(r['exit_code'] == 0 for r in rows), phase
    assert 'completed_utc' in json.loads((WORK / 'results' / phase / 'metadata.json').read_text())

# Only two committed test bodies/helpers differ from the measured runtime.
inputs = json.loads((WORK / 'pmem-test-inputs.json').read_text())
assert hashlib.sha256((WORK / 'pmem-test-patch.tar.gz').read_bytes()).hexdigest() == inputs['archive_sha256']
allowed = {'crates/wasmtime/src/runtime/transaction/persist.rs',
           'crates/wasmtime/src/runtime/vm/memory/tmemory/block_region.rs'}
assert set(inputs['files']) == allowed
with tarfile.open(WORK / 'pmem-test-patch.tar.gz') as archive:
    members = archive.getmembers()
    assert len(members) == 2 and {m.name for m in members} == allowed
    assert all(m.isfile() for m in members)
    archive.extractall(SOURCE, filter='data')
for name, digest in inputs['files'].items():
    assert hashlib.sha256((SOURCE / name).read_bytes()).hexdigest() == digest, name
    # Reproducible archives have epoch timestamps. Cargo's source freshness
    # check must see these verified replacements as newer than prior artifacts.
    os.utime(SOURCE / name, None)

base = Path('/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft')
assert base.is_dir() and base.stat().st_uid == os.getuid()
run_dir = Path(tempfile.mkdtemp(prefix='pmem-native-', dir=base)) / 'pmem0'
run_dir.mkdir(mode=0o700)
env = dict(os.environ, WASMTIME_TEST_REAL_PMEM='1', WASMTIME_TEST_DAX_PMEM_DIR=str(run_dir),
           TMPDIR=str(run_dir), RUSTFLAGS='-C target-cpu=native', CARGO_PROFILE_RELEASE_DEBUG='1')
for key in ['WASMTIME_DAX_STRESS_DIRS', 'WASMTIME_DAX_STRESS_BYTES']:
    env.pop(key, None)
meta = dict(utc=time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()),
            runtime_commit='8795edc61a', test_patch_commit=inputs['commit'], manifest_commit=inputs['manifest_commit'], data_dir=str(run_dir),
            rustc=subprocess.check_output(['rustc', '-vV'], text=True),
            mount=subprocess.check_output(['findmnt', '-T', str(run_dir), '-o', 'TARGET,SOURCE,FSTYPE,OPTIONS,UUID'], text=True),
            source_sha256={p: hashlib.sha256((SOURCE / p).read_bytes()).hexdigest() for p in [
                'crates/wasmtime/src/runtime/transaction/persist.rs',
                'crates/wasmtime/src/runtime/vm/memory/tmemory/block_region.rs']})
cmd = ['cargo', 'test', '--release', '--locked', '-j16', '--target-dir', str(WORK / 'target'),
       '-p', 'wasmtime', '--features', 'transaction-gc-reference,transaction-gc-parallel',
       '--lib', '--no-run', '--message-format=json']
meta['root_manifest_sha256'] = hashlib.sha256((SOURCE / 'Cargo.toml').read_bytes()).hexdigest()
meta['root_lock_sha256'] = hashlib.sha256((SOURCE / 'Cargo.lock').read_bytes()).hexdigest()
meta['cargo_config'] = (SOURCE / '.cargo/config.toml').read_text() if (SOURCE / '.cargo/config.toml').exists() else None
meta['build_command'] = cmd
(LOGS / 'metadata.json').write_text(json.dumps(meta, indent=2) + '\n')
print('Building optimized native PMem test binary', flush=True)
p = subprocess.run(cmd, cwd=SOURCE, env=env, capture_output=True, text=True)
(LOGS / 'build.stdout.jsonl').write_text(p.stdout)
(LOGS / 'build.stderr.log').write_text(p.stderr)
assert p.returncode == 0, p.stderr[-6000:]
paths = set()
for line in p.stdout.splitlines():
    try:
        r = json.loads(line)
    except ValueError:
        continue
    if (r.get('reason') == 'compiler-artifact' and r.get('target', {}).get('name') == 'wasmtime'
            and r.get('profile', {}).get('test') and r.get('executable')):
        paths.add(r['executable'])
assert len(paths) == 1, paths
binary = paths.pop()
meta['binary'] = binary
meta['binary_sha256'] = hashlib.sha256(Path(binary).read_bytes()).hexdigest()
(LOGS / 'metadata.json').write_text(json.dumps(meta, indent=2) + '\n')
results = []

def run(test, label, ignored=True, more_env=None):
    cmd = ['numactl', '--physcpubind=0-7', '--membind=0', binary, '--exact', test,
           '--nocapture', '--test-threads=1']
    if ignored:
        cmd.append('--ignored')
    started = time.monotonic()
    p = subprocess.run(cmd, env=dict(env, **(more_env or {})), capture_output=True, text=True, timeout=900)
    text = p.stdout + p.stderr
    (LOGS / (label + '.stdout')).write_text(p.stdout)
    (LOGS / (label + '.stderr')).write_text(p.stderr)
    row = dict(label=label, command=cmd, environment=more_env or {}, exit_code=p.returncode,
               process_wall_seconds=time.monotonic() - started)
    results.append(row)
    (LOGS / 'results.json').write_text(json.dumps(results, indent=2) + '\n')
    assert p.returncode == 0 and 'running 1 test' in text and test in text, text[-6000:]
    assert re.search(r'test result: ok\. 1 passed; 0 failed;', text), text[-6000:]
    assert 'set WASMTIME_TEST_REAL_PMEM=1' not in text
    print(label, 'PASS', round(row['process_wall_seconds'], 3), 'seconds', flush=True)
    return text, row

run('runtime::transaction::persist::tests::dax_stress_recovery_selects_all_published_ids_and_validates_samples',
    'inventory-regression', ignored=False)
run('runtime::transaction::persist::tests::file_backed_durable_log_selected_objects_validate_retired_chunk_reuse_after_reopen',
    'chunk-reuse-regression', ignored=False)
tests = [
    'runtime::vm::memory::tmemory::block_region::tests::dax_pmem_mapping_accepts_real_fsdax_path',
    'runtime::vm::memory::tmemory::tests::dax_pmem_fsdax_commit_survives_reopen',
    'runtime::vm::memory::tmemory::tests::dax_pmem_fsdax_growth_survives_reopen',
    'runtime::vm::memory::tmemory::tests::dax_pmem_fsdax_zero_capacity_grows_after_reopen',
    'runtime::transaction::persist::tests::dax_pmem_fsdax_durable_log_reuses_retired_object_chunk_after_reopen',
]
for test in tests:
    text, _ = run(test, test.split('::')[-1])
    if 'mapping_accepts' in test:
        assert 'mode=RequireDaxPmem flush_kind=X86Clwb' in text
        assert 'reopened_exact_bytes=true' in text

# Keep only instruction sites, rather than megabytes of unrelated disassembly.
meta['static_disassembly_available'] = bool(shutil.which('objdump'))
meta['static_disassembly_validated'] = False
if shutil.which('objdump'):
    dis = subprocess.Popen(['objdump', '-Cd', '--no-show-raw-insn', binary], stdout=subprocess.PIPE, text=True)
    sites, symbol = [], ''
    for line in dis.stdout:
        if re.search(r'^[0-9a-f]+ <.*>:$', line):
            symbol = line.strip()
        if re.search(r'^\s*[0-9a-f]+:\s+(clwb|clflushopt|clflush|sfence)\b', line):
            sites.append(dict(symbol=symbol, instruction=line.strip()))
    assert dis.wait() == 0
    (LOGS / 'instruction-sites.json').write_text(json.dumps(sites, indent=2) + '\n')
    assert any('clwb ' in s['instruction'] for s in sites), sites
    assert any('sfence' in s['instruction'] for s in sites), sites
    meta['static_disassembly_validated'] = True

# Break at the actual inline-assembly source sites; this also handles inlining.
if shutil.which('gdb'):
    try:
        file = SOURCE / 'crates/wasmtime/src/runtime/vm/memory/tmemory/block_region.rs'
        lines = file.read_text().splitlines()
        clwb_line = next(i for i, s in enumerate(lines, 1) if '"clwb [{}]"' in s)
        sfence_line = next(i for i, s in enumerate(lines, 1) if 'asm!("sfence"' in s)
        script = f'''set pagination off
    set confirm off
    set disable-randomization off
    set $flush_hits = 0
    set $fence_hits = 0
    break {file}:{clwb_line}
    commands
    silent
    set $flush_hits = $flush_hits + 1
    continue
    end
    break {file}:{sfence_line}
    commands
    silent
    set $fence_hits = $fence_hits + 1
    continue
    end
    run
    printf "PMEM_INFERIOR_EXIT=%d\\n", $_exitcode
    printf "PMEM_EXECUTION_WITNESS flush_site_hits=%d fence_site_hits=%d\\n", $flush_hits, $fence_hits
    '''
        gdb_file = LOGS / 'flush-witness.gdb'
        gdb_file.write_text(script)
        cmd = ['numactl', '--physcpubind=0-7', '--membind=0', 'gdb', '--batch', '-x', str(gdb_file),
               '--args', binary, '--exact', tests[0], '--ignored', '--nocapture', '--test-threads=1']
        p = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=180)
        text = p.stdout + p.stderr
        (LOGS / 'flush-witness.log').write_text(text)
        match = re.search(r'PMEM_EXECUTION_WITNESS flush_site_hits=(\d+) fence_site_hits=(\d+)', text)
        witnessed = p.returncode == 0 and match and all(int(x) > 0 for x in match.groups()) and '1 passed; 0 failed' in text and 'PMEM_INFERIOR_EXIT=0' in text
        meta['debugger_execution_witness'] = bool(witnessed)
        if witnessed:
            meta['debugger_site_hits'] = list(map(int, match.groups()))
        print('debugger execution witness', bool(witnessed), flush=True)
    except (OSError, subprocess.TimeoutExpired, StopIteration) as error:
        meta['debugger_execution_witness'] = False
        meta['debugger_limit'] = str(error)
        def readable(value):
            return value.decode(errors='replace') if isinstance(value, bytes) else (value or '')
        partial = readable(getattr(error, 'stdout', '')) + readable(getattr(error, 'stderr', ''))
        (LOGS / 'flush-witness.log').write_text(partial + '\nOPTIONAL_WITNESS_ERROR ' + str(error) + '\n')
        print('debugger execution witness unavailable:', type(error).__name__, flush=True)

else:
    meta['debugger_execution_witness'] = False
    meta['debugger_limit'] = 'gdb unavailable; strict hardware-mode test retained; see static disassembly flags'

(LOGS / 'metadata.json').write_text(json.dumps(meta, indent=2) + '\n')

for budget in ['256MiB', '4GiB']:
    for trial in range(1, 4):
        text, row = run('runtime::transaction::persist::tests::dax_pmem_fsdax_persistent_data_stress',
                        f'stress-{budget}-t{trial}', more_env=dict(WASMTIME_DAX_STRESS_BYTES=budget,
                        WASMTIME_DAX_STRESS_SEED='0x5eeddacc20260621', WASMTIME_DAX_STRESS_OBJECT_ONLY='0',
                        WASMTIME_DAX_STRESS_KEEP_FILES='0'))
        summaries = [line for line in text.splitlines() if 'dax-stress root[0]' in line]
        assert len(summaries) == 1, text[-6000:]
        line = summaries[0]
        objects, recovered = map(int, re.search(r'objects=(\d+) recovered=(\d+)', line).groups())
        assert objects == recovered and objects > 0
        assert int(re.search(r'linear_samples=(\d+)', line)[1]) > 0
        assert int(re.search(r'object_samples=(\d+)', line)[1]) > 0
        row['summary'] = line
        (LOGS / 'results.json').write_text(json.dumps(results, indent=2) + '\n')
meta['completed_utc'] = time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())
meta['leftover_files'] = [str(p.relative_to(run_dir)) for p in run_dir.rglob('*') if p.is_file()]
(LOGS / 'metadata.json').write_text(json.dumps(meta, indent=2) + '\n')
print('Native PMem qualification and six sized stress runs complete', flush=True)
