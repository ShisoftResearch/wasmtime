#!/usr/bin/env python3
"""Freeze final inputs and build campaign executables; never run a benchmark."""
import argparse
import hashlib
import importlib.util
import itertools
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tomllib

from component_matrix import HERE, ROOT, plan


def digest(path):
    h = hashlib.sha256()
    with Path(path).open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            h.update(block)
    return h.hexdigest()


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(',', ':')).encode()


def save(path, value):
    temporary = path.with_suffix(path.suffix + '.tmp')
    with temporary.open('w') as stream:
        json.dump(value, stream, indent=2, sort_keys=True)
        stream.write('\n')
        stream.flush()
        os.fsync(stream.fileno())
    temporary.replace(path)


def capture(command, cwd):
    return subprocess.check_output(command, cwd=cwd, text=True).strip()


def source_identity(root):
    """Include dirty and nonignored untracked files, not just HEAD's tree."""
    names = subprocess.check_output(
        ['git', 'ls-files', '-c', '-o', '--exclude-standard', '-z'], cwd=root
    ).decode().split('\0')
    # Independent package lockfiles and local Cargo configuration may be ignored
    # by Git; Cargo still consumes them. Freeze them explicitly.
    names += ['Cargo.lock', '.cargo/config', '.cargo/config.toml']
    if (root / 'crates/wasmtime/Cargo.toml').is_file():
        locks = [f'experiments/transaction-components/{package}/Cargo.lock'
                 for package in ('gc-comparison', 'policy-store', 'offset-store')]
        for name in locks:
            if not (root / name).is_file():
                raise ValueError(f'missing campaign package lockfile: {root / name}')
        names += locks
    files, links = {}, {}
    for name in sorted(set(filter(None, names))):
        path = root / name
        if path.is_symlink():
            if not path.resolve().is_relative_to(root.resolve()):
                raise ValueError(f'external source symlink needs explicit packaging review: {path}')
            links[name] = os.readlink(path)
        if path.is_file():
            files[name] = digest(path)
    if 'Cargo.lock' not in files:
        raise ValueError(f'no frozen Cargo.lock in {root}')
    return dict(revision=capture(['git', 'rev-parse', 'HEAD'], root),
                status=capture(['git', 'status', '--short', '--untracked-files=all'], root),
                files=files, links=links, tree_sha256=hashlib.sha256(canonical(files)).hexdigest(),
                links_sha256=hashlib.sha256(canonical(links)).hexdigest())


def verify_sources(frozen, root, wasm_tools):
    for label, base in [('wasmtime', root), ('wasm_tools', wasm_tools)]:
        item = frozen[label]
        if hashlib.sha256(canonical(item['files'])).hexdigest() != item['tree_sha256']:
            raise ValueError(f'invalid source inventory: {label}')
        links = item.get('links', {})
        if links:
            if hashlib.sha256(canonical(links)).hexdigest() != item['links_sha256']:
                raise ValueError(f'invalid symlink inventory: {label}')
            for name, target in links.items():
                path = base / name
                if (Path(name).is_absolute() or '..' in Path(name).parts or not path.is_symlink()
                        or not path.resolve().is_relative_to(base.resolve()) or os.readlink(path) != target):
                    raise ValueError(f'source symlink changed: {label}/{name}')
        for name, expected in item['files'].items():
            path = base / name
            if Path(name).is_absolute() or '..' in Path(name).parts or (path.is_symlink() and name not in links):
                raise ValueError(f'unsafe frozen source path: {name}')
            if digest(path) != expected:
                raise ValueError(f'source changed since freeze: {label}/{name}')
        for name in ('.cargo/config', '.cargo/config.toml'):
            if (base / name).exists() and name not in item['files']:
                raise ValueError(f'Cargo configuration added after freeze: {label}/{name}')
        if (base / '.git').exists():
            inventory = source_identity(base)
            if (inventory['files'] != item['files'] or inventory['links'] != links
                    or inventory['revision'] != item['revision']):
                raise ValueError(f'source inventory changed since freeze: {label}')


def cc_module(root):
    sys.path.insert(0, str(root / 'scripts'))
    spec = importlib.util.spec_from_file_location('campaign_transaction_cc', root / 'scripts/transaction-cc-bench.py')
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def native_gc_profiles(matrix):
    """Keep the 28 ordinary profiles and add the 14 admitted moving-offset builds."""
    profiles = [dict(profile, moving_offsets=False) for profile in matrix['profiles']]
    manifest = tomllib.loads((HERE / 'Cargo.toml').read_text())
    if not {'offsets', 'wasmtime/transaction-gc-offset-moving'} <= set(manifest['features']['moving-offsets']):
        raise ValueError('moving-offsets no longer selects the checked offset mover')
    moving = []
    for profile in profiles:
        if profile['addressing'] != 'offset':
            continue
        features = [*profile['features'], 'moving-offsets']
        moving.append(dict(profile, id=profile['id'] + '-moving', moving_offsets=True,
                           features=features, cargo_arguments=['--no-default-features', '--features', ','.join(features)]))
    if len(profiles) != 28 or len(moving) != 14:
        raise ValueError('native GC build inventory changed; review moving profile synthesis')
    return profiles + moving


def jobs(root=ROOT):
    matrix = plan()
    gc = root / HERE.relative_to(ROOT) / 'Cargo.toml'
    policy = root / 'experiments/transaction-components/policy-store/Cargo.toml'
    offset = root / 'experiments/transaction-components/offset-store/Cargo.toml'
    result = []

    def add(name, manifest, features, targets, tests=False, native=False):
        command = ['cargo', 'test' if tests else 'build', '--release', '--locked',
                   '--manifest-path', str(manifest), '--no-default-features',
                   '--features', ','.join(features), *targets]
        if tests:
            command.append('--no-run')
        command.append('--message-format=json')
        result.append(dict(id=name, command=command, features=features, tests=tests, native=native))

    for profile in native_gc_profiles(matrix):
        add('gc-' + profile['id'], gc, profile['features'], ['--bin', 'wasmtime-gc-compare'], native=True)
    cc = cc_module(root)
    for policy_name in cc.POLICIES:
        add('cc-' + policy_name, root / 'Cargo.toml', cc.features_for(policy_name),
            ['-p', 'wasmtime', '--lib'], tests=True, native=True)
    add('logging', policy, ['comparison'], ['--bin', 'policy-store'])
    add('logging-tests', policy, ['comparison'], ['--bin', 'policy-store'], tests=True)
    for addressing, feature in [('offset', 'address-offset'), ('table', 'address-object-table')]:
        add('offset-' + addressing, offset, [feature], ['--example', 'relocate'])
        add('offset-tests-' + addressing, offset, [feature], ['--test', 'collector'], tests=True)
    for naming, resolver, encoding in itertools.product(('monotonic', 'qualified'), ('sparse', 'dense'), ('whole', 'delta')):
        features = ['logging-zero', 'object-table-indexed', 'probe-policies',
                    'naming-' + naming, 'resolver-' + resolver, 'encoding-' + encoding]
        add(f'probe-{naming}-{resolver}-{encoding}', policy, features,
            ['--test', 'naming-policies', '--test', 'resolver-policies', '--test', 'encoding-policies'], tests=True)
    return result


def outside(path, roots):
    path = path.resolve()
    if any(path == root.resolve() or path.is_relative_to(root.resolve()) for root in roots):
        raise ValueError('campaign outputs must be outside both source trees')
    return path


def build(args):
    workspace = outside(args.workspace, [ROOT, args.wasm_tools])
    workspace.mkdir(parents=True, exist_ok=False)
    frozen = json.loads(args.freeze.read_text())
    verify_sources(frozen, ROOT, args.wasm_tools)
    # The native manifests have relative patches to this sibling tree.
    expected_tools = (ROOT.parent / 'wasm-tools-transaction').resolve()
    if args.wasm_tools.resolve() != expected_tools:
        raise ValueError(f'wasm-tools must occupy the native manifests\' patch path: {expected_tools}')
    shutil.copyfile(args.freeze, workspace / 'source-freeze.json')
    manifest = dict(schema_version=1, source_freeze_sha256=digest(args.freeze),
                    source_roots={'wasmtime': str(ROOT), 'wasm_tools': str(args.wasm_tools.resolve())},
                    rustc=capture(['rustc', '-vV'], ROOT), cargo=capture(['cargo', '-V'], ROOT),
                    environment={'RUSTFLAGS': args.rustflags, 'CARGO_INCREMENTAL': '0'},
                    status='building', jobs=[])
    sysroot = Path(capture(['rustc', '--print', 'sysroot'], ROOT))
    compiler = sysroot / 'bin' / 'rustc'
    manifest['compiler'] = dict(path=str(compiler), sha256=digest(compiler))
    manifest['lockfiles'] = {label: {name: value for name, value in frozen[label]['files'].items()
                                    if Path(name).name == 'Cargo.lock'}
                             for label in ('wasmtime', 'wasm_tools')}
    # Record inherited compiler/Cargo configuration that can affect codegen.
    manifest['inherited_build_environment'] = {k: v for k, v in os.environ.items()
        if k.startswith(('RUST', 'CARGO_PROFILE_', 'CARGO_TARGET_', 'CARGO_BUILD_')) or k == 'CARGO_HOME'}
    config_dirs = {p / '.cargo' for start in (ROOT, workspace) for p in (start, *start.parents)}
    config_dirs.add(Path(os.environ.get('CARGO_HOME', str(Path.home() / '.cargo'))))
    manifest['cargo_configuration_hashes'] = {str(p): digest(p) for directory in config_dirs
        for name in ('config', 'config.toml') if (p := directory / name).is_file()}
    save(workspace / 'build.json', manifest)
    (workspace / 'logs').mkdir()
    (workspace / 'bin').mkdir()
    for job in jobs():
        row = dict(job, status='failed', artifacts=[])
        manifest['jobs'].append(row)
        environment = dict(os.environ, **manifest['environment'])
        # This variable takes precedence over RUSTFLAGS; enforce the recorded flags.
        environment.pop('CARGO_ENCODED_RUSTFLAGS', None)
        if not job['native']:
            environment['CARGO_HOME'] = str(workspace / 'standalone-cargo-home')
        target = workspace / ('native-target' if job['native'] else 'standalone-target')
        command = [*job['command'], '--target-dir', str(target), '-j', str(args.jobs)]
        row['command'] = command
        save(workspace / 'build.json', manifest)
        stdout = workspace / 'logs' / (job['id'] + '.stdout')
        stderr = workspace / 'logs' / (job['id'] + '.stderr')
        try:
            with stdout.open('xb') as out, stderr.open('xb') as err:
                process = subprocess.run(command, cwd=ROOT if job['native'] else workspace,
                                         env=environment, stdout=out, stderr=err)
            row['exit_code'] = process.returncode
            if process.returncode == 0:
                for line in stdout.read_text().splitlines():
                    try:
                        artifact = json.loads(line)
                    except ValueError:
                        continue
                    if artifact.get('reason') != 'compiler-artifact' or not artifact.get('executable'):
                        continue
                    if bool(artifact['profile']['test']) != job['tests']:
                        continue
                    name = artifact['target']['name']
                    destination = workspace / 'bin' / (job['id'] + '--' + name)
                    shutil.copy2(artifact['executable'], destination)
                    row['artifacts'].append(dict(target=name, path=str(destination), sha256=digest(destination)))
                if row['artifacts']:
                    row['status'] = 'built'
                else:
                    row['error'] = 'Cargo succeeded but emitted no matching executable'
        except OSError as error:
            row['error'] = str(error)
        row['logs'] = {p.name: digest(p) for p in (stdout, stderr) if p.exists()}
        save(workspace / 'build.json', manifest)
        print(job['id'], row['status'], flush=True)
    verify_sources(frozen, ROOT, args.wasm_tools)
    if any(digest(path) != value for path, value in manifest['cargo_configuration_hashes'].items()):
        raise ValueError('Cargo configuration changed during build')
    manifest['source_verified_after_build'] = True
    manifest['status'] = 'built' if all(j['status'] == 'built' for j in manifest['jobs']) else 'build-failures'
    save(workspace / 'build.json', manifest)
    return int(manifest['status'] != 'built')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='action', required=True)
    freeze = sub.add_parser('freeze')
    freeze.add_argument('--wasm-tools', type=Path, required=True)
    freeze.add_argument('--output', type=Path, required=True)
    compile_parser = sub.add_parser('build')
    compile_parser.add_argument('--wasm-tools', type=Path, required=True)
    compile_parser.add_argument('--freeze', type=Path, required=True)
    compile_parser.add_argument('--workspace', type=Path, required=True)
    compile_parser.add_argument('--jobs', type=int, default=16)
    compile_parser.add_argument('--rustflags', default='-C target-cpu=native')
    args = parser.parse_args()
    if args.action == 'freeze':
        path = outside(args.output, [ROOT, args.wasm_tools])
        value = dict(schema_version=1, wasmtime=source_identity(ROOT), wasm_tools=source_identity(args.wasm_tools))
        with path.open('x') as stream:
            json.dump(value, stream, indent=2, sort_keys=True)
            stream.write('\n')
        return 0
    return build(args)


if __name__ == '__main__':
    raise SystemExit(main())
