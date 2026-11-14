#!/usr/bin/env python3
"""Strict supplement JSON/value/timestamp/denominator/count validation."""
import json
from pathlib import Path

MASK = (1 << 64) - 1


def require(ok, message):
    if not ok:
        raise ValueError(message)


def eq(actual, expected, name):
    require(type(actual) is type(expected) and actual == expected,
            f"{name}: {actual!r} != {expected!r}")


def integer(value, name, minimum=0):
    require(type(value) is int and minimum <= value <= MASK, f"invalid {name}: {value!r}")
    return value


def pairs(value):
    require(isinstance(value, list), 'batch counters must be pairs')
    result = {}
    for pair in value:
        require(isinstance(pair, list) and len(pair) == 2 and isinstance(pair[0], str), 'invalid counter pair')
        require(pair[0] not in result, 'duplicate counter')
        result[pair[0]] = integer(pair[1], pair[0])
    return result


def counts_oracle(counts, operation, history, selection, n):
    for name in ['StructGet', 'ArrayGet', 'ArrayLen', 'CastRead', 'CastWrite']:
        eq(counts.get(name), 0, name)
    eq(counts.get('DirectDecode'), n if operation in ['select', 'project'] else 0, 'DirectDecode')
    if operation == 'select':
        hops = history * n if selection == 'old' else 0
        eq(counts.get('PredecessorHop'), hops, 'PredecessorHop')
        eq(counts.get('OutcomeCheck'), hops + n, 'OutcomeCheck')
        require(counts.get('FrameResolve', -1) >= n, 'missing select resolves')
    else:
        for name in ['ForwardHop', 'PredecessorHop', 'ForwardLoad', 'OutcomeCheck', 'CertificateLookup']:
            eq(counts.get(name), 0, name)
        eq(counts.get('FrameResolve'), n if operation == 'resolve' else 0, 'FrameResolve')
    if operation == 'admission':
        eq(counts.get('LiveAdmissionCheck'), n, 'LiveAdmissionCheck')


def validate_native(raw, expected):
    if isinstance(raw, (str, bytes)):
        raw = json.loads(raw)
    eq(raw['schema'], 'offset-read-snapshot-v1', 'schema')
    eq(raw['ok'], True, 'ok')
    eq(raw['kind'], 'registered_snapshot_physical_selection', 'kind')
    a, build, read, snapshot = (raw[k] for k in ['args', 'build', 'read', 'snapshots'])
    for key in ['operation', 'history', 'selection', 'iterations', 'calls', 'warmup']:
        eq(a[key], expected[key], 'args.' + key)
    op, history, selection, n, calls = (a[k] for k in ['operation', 'history', 'selection', 'iterations', 'calls'])
    require(op in ['select', 'admission', 'resolve', 'project'], 'unknown operation')
    require(history in [0, 1, 8, 64] and selection in ['old', 'current'], 'invalid history/selection')
    integer(n, 'iterations', 1); integer(calls, 'calls', 1)
    total = n * calls
    observe = expected['observe']
    eq(build['observe'], observe, 'observe')
    eq(build['addressing'], 'offset', 'addressing'); eq(build['visibility'], 'mvcc', 'visibility')
    eq(build['debug_assertions'], False, 'debug assertions')
    eq(build['compiled_components'], 'TransactionBuildComponents { concurrency_control: LockBased, visibility: Mvcc, addressing: PersistentOffset }', 'components')
    for key in ['old_registered_before_updates', 'both_registrations_retained_through_read_interval', 'explicitly_finished']:
        eq(snapshot[key], True, 'snapshots.' + key)
    old, current = (integer(snapshot[k], k) for k in ['old_timestamp', 'current_timestamp'])
    eq(current - old, history, 'visible commit timestamp delta')
    eq(snapshot['selected_timestamp'], old if selection == 'old' else current, 'selected timestamp')
    value = 7 if selection == 'old' else 7 + history
    fixture = raw['fixture']; oid = integer(fixture['object_id'], 'object id')
    integer(fixture['initial_raw_reference'], 'initial raw', 1)
    eq(fixture['initial_raw_reference'] & 3, 2, 'persistent raw tag')
    eq(fixture['committed_updates'], history, 'committed updates')
    eq(fixture['persistent_objects'], 1, 'objects'); eq(fixture['persistent_root_slots'], 1, 'roots')
    source = (Path(__file__).parent / 'fixtures/child.wat').read_bytes(); h = 0xcbf29ce484222325
    for b in source: h = ((h ^ b) * 0x100000001b3) & MASK
    eq(fixture['wat_fnv1a64'], f'{h:016x}', 'WAT hash'); eq(fixture['wat_bytes'], len(source), 'WAT bytes')
    factor = 1 if op == 'admission' else oid if op == 'resolve' else value
    for key, expected_value in {'operation': op, 'calls': calls, 'iterations_per_call': n, 'iterations': total,
        'operations': total, 'checksum_factor': factor, 'expected_value': value, 'checksum_mismatches': 0,
        'physical_selections': total if op == 'select' else 0,
        'frame_resolution_operations': total if op == 'resolve' else 0,
        'fast_admission_checks': total if op == 'admission' else 0,
        'scalar_projections': total if op in ['select', 'project'] else 0,
        'project_setup_selections_outside_batch_intervals': calls if op == 'project' else 0,
        'checksum_wrapping_u64': factor * total & MASK, 'expected_checksum_wrapping_u64': factor * total & MASK}.items():
        eq(read[key], expected_value, 'read.' + key)
    eq(len(read['batches']), calls, 'batch count'); elapsed_sum = 0; counters = {}
    for batch in read['batches']:
        eq(batch['iterations'], n, 'batch iterations')
        eq(batch['checksum'], factor * n & MASK, 'batch checksum')
        eq(batch['expected_checksum'], factor * n & MASK, 'batch expected checksum')
        elapsed_sum += integer(batch['elapsed_ns'], 'batch elapsed', 1)
        if observe:
            counts = pairs(batch['mechanism_counts']); counts_oracle(counts, op, history, selection, n)
            for name, count in counts.items(): counters[name] = counters.get(name, 0) + count
        else: eq(batch['mechanism_counts'], None, 'bare batch counts')
    eq(read['batch_elapsed_ns_sum'], elapsed_sum, 'batch elapsed sum')
    outer = integer(read['elapsed_ns'], 'outer elapsed', 1); require(outer >= elapsed_sum, 'batch timers exceed outer')
    eq(read['mechanism_counts'], counters if observe else None, 'aggregate counters')
    if observe: counts_oracle(counters, op, history, selection, total)
    v = raw['validation']
    for key, expected_value in {'ok': True, 'selected_value': value, 'current_wasm_value': 7 + history,
        'expected_current_value': 7 + history, 'automatic_gc': False, 'gc_maintenance_calls': 0,
        'gc_completed_cycles': 0, 'gc_last_error': None}.items(): eq(v[key], expected_value, 'validation.' + key)
    eq(raw['measurement']['additive_cost_claim'], False, 'additive claim')
    eq(raw['setup']['warmup_value'], value if a['warmup'] else None, 'warmup oracle')
    return {'operation': op, 'history': history, 'selection': selection, 'warmup': a['warmup'], 'observe': observe,
            'iterations_per_call': n, 'calls': calls, 'operations': total, 'elapsed_ns': elapsed_sum,
            'outer_elapsed_ns': outer, 'ns_per_operation': elapsed_sum / total,
            'outer_ns_per_operation': outer / total, 'checksum_factor': factor,
            'old_timestamp': old, 'current_timestamp': current, 'mechanism_counts': counters if observe else None}
