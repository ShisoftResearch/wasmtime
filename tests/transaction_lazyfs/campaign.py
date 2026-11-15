#!/usr/bin/env python3
"""Run checked FileBacked transactions through real LazyFS daemon failures."""
import argparse
import json
import os
import platform
from pathlib import Path
import re
import shutil
import tempfile
import time

from harness import CACHE, Fixture, LazyMount, save, sha


def image_files(directory):
    return {str(p.relative_to(directory)): dict(bytes=p.stat().st_size, sha256=sha(p))
            for p in sorted(directory.rglob('*')) if p.is_file()}


def value_from(text, action):
    match = re.search(r'ACK action=' + re.escape(action) + r' value=(-?\d+)\r?\n', text)
    if not match:
        raise RuntimeError('complete acknowledgment line missing')
    return int(match.group(1))


def operations(text, path):
    result = []
    for line in text.splitlines():
        match = re.search(r'lfs_(write|fsync)\(path=' + re.escape(str(path)) +
                          r',(?:(?:size=(\d+),off=(\d+))|(?:isdatasync=(\d+)))\)', line)
        if match:
            result.append(dict(op=match[1], size=int(match[2]) if match[2] else None,
                               offset=int(match[3]) if match[3] else None,
                               datasync=int(match[4]) if match[4] else None))
    return result


class Campaign:
    def __init__(self, args, output):
        self.args = args
        self.output = output
        self.results = []
        self.report = dict(scope='real FileBacked on LazyFS; cached-content failure/recovery',
                           addressing=args.addressing, fixture_sha256=sha(args.fixture),
                           lazyfs_sha256=sha(args.lazyfs), cases=self.results,
                           namespace_power_loss_qualified=False,
                           host_power_loss_qualified=False,
                           kernel_cache_reused=False,
                           teardown='stop all workload threads; kill/reap daemon; kill/reap workload; detach old mount',
                           assumed_torn_fragment_alignment=512)
        source = Path(__file__).resolve().parent
        self.report.update(
            host=dict(uname=list(platform.uname())),
            harness_sha256={p.name: sha(p) for p in source.glob('*.py')},
            fixture_source_sha256=sha(source.parents[1] /
                'crates/wasmtime/src/runtime/transaction/cxl_failure_tests.rs'),
            collector='retained', transaction_policy='lockbased', mvcc=False,
            logging='fixture default (zero)',
            # With --tmemory every transaction also writes two transactional
            # linear-memory granules (tmemory undo logging); the fixture's
            # value is -1 unless they agree with the object.
            tmemory=args.tmemory,
        )

    def record(self, result):
        self.results.append(result)
        save(self.output / 'report.json', self.report)
        print(json.dumps({k: result.get(k) for k in ['name', 'passed', 'value', 'error']}), flush=True)

    def case(self, name, baseline=None, injection=None):
        path = self.output / name
        mount = LazyMount(path, self.args.lazyfs)
        if baseline:
            shutil.copytree(baseline / 'store', mount.root / 'store')
        if injection:
            mount.injection = [injection(mount.root / 'store/log')]
        return mount

    def successful(self, name, action, expected, baseline=None):
        mount = self.case(name, baseline)
        fixture = None
        try:
            mount.start()
            fixture = Fixture(self.args.fixture, mount.mount / 'store', action,
                              mount.case / 'workload.log')
            fixture.ready()
            fixture.go()
            text = fixture.ack(expected, self.args.timeout)
            if value_from(text, action) != expected:
                raise RuntimeError('unexpected acknowledged value')
            reclaimed = None
            if action == 'gc':
                match = re.search(r'GC complete=true reclaimed_chunks=(\d+)', text)
                if not match or int(match[1]) <= 0:
                    raise RuntimeError('GC did not reclaim real chunks')
                reclaimed = int(match[1])
            mount.crash(fixture.process)
            fixture.close()
            fixture = None
            image = mount.case / 'crash-image'
            shutil.copytree(mount.root, image)
            layout = (image / 'store/log.module').read_bytes().split(b'\0', 1)[0]
            want = b'offset-chain64-health' if self.args.addressing == 'offset' else b'object-table-health'
            if want not in layout:
                raise RuntimeError('fixture addressing does not match requested profile')
            profile = operations(mount.ops.read_text(), mount.root / 'store/log')
            save(mount.case / 'operation-profile.json', profile)
            recovered = self.recover(mount, expected, gc=False)
            result = dict(name=name, passed=True, action=action, ack=expected,
                          value=recovered, image=image_files(image), profile=profile,
                          reclaimed_chunks=reclaimed, path=str(mount.case))
            self.record(result)
            return image, profile
        except Exception as error:
            self.record(dict(name=name, passed=False, error=str(error), path=str(mount.case)))
            raise
        finally:
            mount.crash(fixture.process if fixture else None)
            if fixture:
                fixture.close()

    def recover(self, mount, expected, gc=False):
        mount.start()
        fixture = None
        try:
            action = 'gc' if gc else 'read'
            fixture = Fixture(self.args.fixture, mount.mount / 'store', action,
                              mount.case / f'recovery-{mount.generation}.log')
            fixture.ready()
            fixture.go()
            text = fixture.ack(timeout=self.args.timeout)
            value = value_from(text, action)
            allowed = set(expected) if isinstance(expected, (set, tuple, list)) else {expected}
            if value not in allowed:
                raise RuntimeError(f'recovery returned {value}; expected {sorted(allowed)}')
            if gc and 'GC complete=true reclaimed_chunks=' not in text:
                raise RuntimeError('interrupted GC did not resume to completion')
            mount.crash(fixture.process)
            fixture.close()
            fixture = None
            if gc:
                return self.recover(mount, value, gc=False)
            return value
        finally:
            mount.crash(fixture.process if fixture else None)
            if fixture:
                fixture.close()

    def fault(self, name, action, baseline, *, dynamic=None, injection=None,
              dynamic_file='log'):
        mount = self.case(name, baseline, injection)
        fixture = None
        try:
            mount.start()
            fixture = Fixture(self.args.fixture, mount.mount / 'store', action,
                              mount.case / 'workload.log')
            deadline = time.monotonic() + self.args.timeout
            gate = False
            while time.monotonic() < deadline:
                text = fixture.text()
                if 'STORAGE_FIXTURE_WAITING_FOR_GO' in text:
                    gate = True
                    break
                if mount.process.poll() is not None:
                    break
                if fixture.process.poll() is not None:
                    raise RuntimeError('workload failed without a LazyFS fault: ' + text[-3000:])
                time.sleep(.02)
            else:
                raise TimeoutError('fixture did not reach gate or injection')
            if gate and mount.process.poll() is None:
                fixture.ready()
                if dynamic:
                    target = '^' + re.escape(str(mount.root / 'store' / dynamic_file)) + '$'
                    mount.arm(f'lazyfs::crash::timing={dynamic[0]}::op={dynamic[1]}::from_rgx={target}')
                fixture.go()
            while time.monotonic() < deadline and mount.process.poll() is None:
                if fixture.process.poll() is not None:
                    raise RuntimeError('workload exited before fault: ' + fixture.text()[-3000:])
                if re.search(r'ACK action=' + action + r' value=(-?\d+)\r?\n', fixture.text()):
                    # HOLD parks immediately after ACK; there are no future
                    # workload operations that could reach an unused rule.
                    raise RuntimeError('injection not reached before workload parked at ACK')
                time.sleep(.02)
            if mount.process.poll() is None:
                raise RuntimeError('injection not reached; not a passing crash test')
            if mount.process.returncode != -9:
                raise RuntimeError(f'LazyFS exit {mount.process.returncode} was not injected SIGKILL')
            mount.crash(fixture.process)
            # The workload can publish ACK between daemon death and SIGSTOP.
            # Its final log after reap is the acknowledgment authority.
            text = fixture.text()
            acked = re.search(r'ACK action=' + action + r' value=(-?\d+)\r?\n', text)
            acknowledged = int(acked[1]) if acked else None
            if acknowledged is not None and acknowledged != 42:
                raise RuntimeError(f'unexpected acknowledged update/GC value {acknowledged}')
            fixture.close()
            fixture = None
            image = mount.case / 'crash-image'
            shutil.copytree(mount.root, image)
            trace = mount.ops.read_text()
            profile = operations(trace, mount.root / 'store/log')
            save(mount.case / 'operation-profile.json', profile)
            if (f'Killing LazyFS pid {mount.process.pid}!' not in trace
                    or str(mount.root / 'store' / dynamic_file) not in trace):
                raise RuntimeError('fault trigger evidence missing')
            timing, operation = dynamic or (
                (injection(mount.root / 'store/log')['timing'], 'fsync')
                if injection(mount.root / 'store/log')['type'] == 'clear-cache'
                else ('after', 'write'))
            if f'Triggered fault condition (op={operation},timing={timing})' not in trace:
                raise RuntimeError('expected operation/timing trigger missing')
            if injection and injection(mount.root / 'store/log')['type'] == 'torn-op':
                writes = [op for op in profile if op['op'] == 'write']
                index = injection(mount.root / 'store/log')['occurrence'] - 1
                if index >= len(writes):
                    raise RuntimeError('torn callback not observed')
                operation = writes[index]
                if operation['offset'] % 512 or operation['size'] % 1024:
                    raise RuntimeError('actual torn operation violates sector-aligned profile')
                part = injection(mount.root / 'store/log')['persist'][0]
                length = operation['size'] // 2
                offset = operation['offset'] + (part - 1) * length
                marker = (f'Write to path {mount.root / "store/log"}: '
                          f'will persist {length} bytes from offset {offset}')
                if marker not in trace:
                    raise RuntimeError('successful exact torn fragment evidence missing')
            if injection and injection(mount.root / 'store/log')['type'] == 'clear-cache':
                rule = injection(mount.root / 'store/log')
                # Upstream's before hook compares fetch_add's OLD value;
                # its after hook compares the incremented value. Both leave
                # occurrence callback-entry logs before the cut. The after
                # trigger additionally confirms completion of that callback.
                observed = sum(op['op'] == rule['op'] for op in profile)
                if observed != rule['occurrence']:
                    raise RuntimeError(f'wrong static cut: {observed} callbacks, expected {rule}')
            expected = 42 if action == 'gc' or acknowledged is not None else {41, 42}
            value = self.recover(mount, expected, gc=action == 'gc')
            self.record(dict(name=name, passed=True, action=action, value=value,
                             ack_before_cut=acknowledged, reached_gate=gate,
                             daemon_returncode=-9, image=image_files(image),
                             observed_operations=len(profile), path=str(mount.case)))
            return image
        except Exception as error:
            self.record(dict(name=name, passed=False, error=str(error), path=str(mount.case)))
            raise
        finally:
            mount.crash(fixture.process if fixture else None)
            if fixture:
                fixture.close()

    def run(self):
        seed, _ = self.successful('ack-seed', 'seed', 41)
        updated, update_ops = self.successful('ack-update', 'update', 42, seed)
        _, gc_ops = self.successful('ack-gc', 'gc', 42, updated)
        for action, baseline in [('update', seed), ('gc', updated)]:
            for timing in ['before', 'after']:
                for operation in ['fsync', 'write']:
                    self.fault(f'{action}-{timing}-{operation}', action, baseline,
                               dynamic=(timing, operation))
        if self.args.tmemory:
            # The update's first memory-file sync is the in-place write of its
            # linear-memory granules (undo logging), made after their undo
            # images are durable and before the commit point. A crash right
            # after it leaves the new bytes in the home of an uncommitted
            # transaction; recovery must roll them back. Log-file cuts never
            # land inside this window.
            for timing in ['before', 'after']:
                self.fault(f'update-{timing}-memory-fsync', 'update', seed,
                           dynamic=(timing, 'fsync'), dynamic_file='memory')
        if not self.args.quick:
            for action, baseline, profile in [('update', seed, update_ops), ('gc', updated, gc_ops)]:
                count = sum(op['op'] == 'fsync' for op in profile)
                if not count:
                    raise RuntimeError('profile has no actual fsync callbacks')
                chosen = sorted({1, 2, max(1, count // 2), max(1, count - 1), count})
                for occurrence in chosen:
                    for timing in ['before', 'after']:
                        # The first before callback is covered dynamically:
                        # static occurrence=0 is rejected by pinned LazyFS.
                        if timing == 'before' and occurrence == 1:
                            continue
                        counter = occurrence - 1 if timing == 'before' else occurrence
                        def rule(path, n=counter, when=timing):
                            return dict(type='clear-cache', **{'from': str(path)},
                                        timing=when, op='fsync', occurrence=n, crash=True)
                        self.fault(f'{action}-{timing}-fsync-{occurrence}', action, baseline,
                                   injection=rule)
                writes = [op for op in profile if op['op'] == 'write']
                candidates = [i + 1 for i, op in enumerate(writes)
                              if op['offset'] % 512 == 0 and op['size'] >= 1024 and op['size'] % 1024 == 0]
                for occurrence in sorted({candidates[0], candidates[len(candidates) // 2]}) if candidates else []:
                    for part in [1, 2]:
                        def rule(path, n=occurrence, p=part):
                            return dict(type='torn-op', file=str(path), occurrence=n,
                                        parts=2, persist=[p])
                        self.fault(f'{action}-torn-{occurrence}-part-{part}', action, baseline,
                                   injection=rule)
            # Each next cut starts from the previous PRE-recovery crash image,
            # so this interrupts recovery repeatedly, rather than only testing
            # independent copies of the same healthy baseline.
            interrupted = updated
            for index, cut in enumerate([('after', 'write'), ('after', 'fsync'),
                                         ('before', 'write')], 1):
                interrupted = self.fault(f'gc-repeated-cut-{index}', 'gc', interrupted,
                                         dynamic=cut)
        self.report['passed'] = True
        save(self.output / 'report.json', self.report)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--fixture', required=True, type=Path)
    parser.add_argument('--lazyfs', type=Path)
    parser.add_argument('--addressing', choices=['offset', 'object-table'], required=True)
    parser.add_argument('--quick', action='store_true')
    parser.add_argument('--tmemory', action='store_true',
                        help='add transactional linear memory to every fixture transaction')
    parser.add_argument('--timeout', type=int, default=180)
    args = parser.parse_args()
    if args.tmemory:
        os.environ['CXL_GUEST_TMEMORY'] = '1'
    else:
        os.environ.pop('CXL_GUEST_TMEMORY', None)
    manifest = json.loads((CACHE / 'build-manifest.json').read_text())
    args.lazyfs = (args.lazyfs or Path(manifest['binary'])).resolve()
    args.fixture = args.fixture.resolve()
    if sha(args.lazyfs) != manifest['built_sha256'].get(str(args.lazyfs)):
        parser.error('LazyFS binary does not match pinned build manifest')
    for path, expected in manifest['built_sha256'].items():
        if sha(Path(path)) != expected:
            parser.error('LazyFS build dependency changed: ' + path)
    output = Path(tempfile.mkdtemp(prefix='campaign-' + args.addressing +
                                    ('-tmemory' if args.tmemory else '') + '-', dir=CACHE))
    save(output / 'lazyfs-build.json', manifest)
    save(output / 'invocation.json', {k: str(v) if isinstance(v, Path) else v for k, v in vars(args).items()})
    print(output, flush=True)
    campaign = Campaign(args, output)
    try:
        campaign.run()
    except Exception as error:
        campaign.report['passed'] = False
        campaign.report['error'] = str(error)
        save(output / 'report.json', campaign.report)
        raise


if __name__ == '__main__':
    main()
