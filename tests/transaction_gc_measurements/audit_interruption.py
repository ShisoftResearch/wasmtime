#!/usr/bin/env python3
"""Audit a completed transaction-gc-interruption-v2 ledger without opening native files.

Use --require-cuts to require both optional interruption fixtures. Oracle success
is checked against child records; payloads are not independently replayed here.
"""
import argparse
import collections
import json
import pathlib
import sys
import time


def check(ok, message):
    if not ok:
        raise AssertionError(message)


def load(path):
    raw = path.read_bytes()
    check(raw.endswith(b'\n'), 'ledger ends in a partial line')
    return [json.loads(line) for line in raw.splitlines()]


def audit(path, require_cuts=False):
    rows = load(path)
    check(bool(rows), 'empty ledger')
    run = rows[0]
    check(run['record'] == 'run' and run['format'] == 'transaction-gc-interruption-v2', 'wrong schema')
    check(rows[-1] == {'record': 'complete', 'format': run['format']}, 'missing terminal completion')
    batch_enabled = run.get('mark_batch_cut', False)
    cases, restarts, reuse = run['cases'], run['restarts'], run['reuse_rounds']
    recovery = run['recovery_interruption'].startswith('requested:')
    if require_cuts:
        check(batch_enabled is True and recovery, 'both marking-batch and recovery cuts are required')
    check(cases and len(cases) == len(set(cases)) and set(cases) <= {'chain', 'shared-cycle', 'largearray'}, 'invalid case selection')
    check(restarts > 0 and reuse > 0 and run['nodes'] >= 2, 'invalid run settings')
    check(sum(r['record'] == 'run' for r in rows) == 1, 'multiple run headers')
    check(sum(r['record'] == 'complete' and 'label' not in r for r in rows) == 1, 'multiple terminal completions')
    allowed_records = {'run', 'seed', 'cold_open', 'gc_progress', 'complete', 'final_reopen', 'primary_complete', 'scenario_complete', 'mark_exit', 'batch_cut', 'pending_publication_exit', 'recovery_interruption', 'comparison'}
    for row in rows:
        check(row['record'] in allowed_records, 'unexpected record type')
        if 'label' in row:
            check(row['label']['case'] in cases and row['label']['arm'] in ('uninterrupted', 'interrupted'), 'unexpected case/arm')
        for snap in [x for x in (row.get('snapshot'), row.get('before'), row.get('progress', {}).get('before'), row.get('progress', {}).get('after')) if x is not None]:
            q = snap['physical']
            check(sum(q.get(k + '_blocks', 0) for k in ('free', 'active', 'sealed', 'retired')) == q['total_blocks'], 'physical state partition')
            check(sum(q.get('payload_' + k + '_blocks', 0) for k in ('free', 'active', 'sealed', 'retired')) == q['total_blocks'] - q['metadata_blocks'], 'physical payload/metadata partition')
            check(q.get('payload_active_blocks', 0) + q.get('payload_sealed_blocks', 0) == q['occupied_payload_blocks'], 'occupied payload partition')
            check(q['mapped_bytes'] == q['total_blocks'] * 512 * 1024, 'native mapped block size')
    results = []
    for case in cases:
        for arm in ('uninterrupted', 'interrupted'):
            rr = [r for r in rows if r.get('label', {}).get('case') == case and r['label']['arm'] == arm]
            get = lambda kind: [r for r in rr if r['record'] == kind]
            # Check the exact serial child schedule, not only aggregate counts.
            child_records = {'seed', 'mark_exit', 'batch_cut', 'complete', 'final_reopen', 'pending_publication_exit', 'recovery_interruption'}
            child_terminals = [r for r in rr if r['record'] in child_records]
            expected_schedule = [('seed', 0)]
            if arm == 'interrupted':
                for i in range(restarts):
                    expected_schedule.append(('mark_exit', i))
                    if batch_enabled:
                        expected_schedule.append(('batch_cut', i))
            expected_schedule += [('complete', restarts), ('verify', 0), ('verify', 1)]
            expected_schedule += [('complete', restarts + 1 + i) for i in range(reuse)]
            if arm == 'interrupted' and recovery:
                expected_schedule += [('prepare_recovery_cut', 0), ('recovery_cut', 0), ('complete', restarts + reuse + 1)]
            expected_schedule += [('verify', 2), ('verify', 3)]
            check([(r['label']['stage'], r['label']['restart']) for r in child_terminals] == expected_schedule, f'{case}/{arm}: serial child schedule')
            for r in get('complete'):
                check(r['validation']['exact_live_set'] is True and r['progress']['incomplete_marking'] is False, f'{case}/{arm}: completion/live set oracle')
            seed, = get('seed')
            oracle = seed['oracle']
            expected_roots = {oracle['nodes'][0], oracle['nodes'][-1], oracle['array']}
            array_len = run['array_len'] if case == 'largearray' else 2
            checks = [r['validation'] for r in rr if 'validation' in r]
            for v in checks:
                check(v['nodes_checked'] == run['nodes'] and v['array_slots_checked'] == array_len, f'{case}/{arm}: oracle size')
                check(v['values_edges_numeric_identity_and_aliases'] is True, f'{case}/{arm}: values/aliases')
            for r in get('final_reopen'):
                check(r['guest_values_and_identity'] is True and r['validation']['exact_live_set'] is True, f'{case}/{arm}: final guest/live-set check')
            check(len(get('final_reopen')) == 4, f'{case}/{arm}: expected four final reopens')
            marks = get('mark_exit')
            expected_exits = restarts if arm == 'interrupted' else 0
            check(len(marks) == expected_exits, f'{case}/{arm}: marking exit count')
            check([r['label']['restart'] for r in marks] == list(range(expected_exits)), f'{case}/{arm}: restart order')
            epoch = None
            previous = None
            cuts = []
            for r in marks:
                p = r['progress']
                before, after, total = p['before'], p['after'], p['totals']
                b, a = before['checkpoint'], after['checkpoint']
                check(p['incomplete_marking'] is True and a['phase'] == 'Marking' and a['pending'] > 0, f'{case}/{arm}: completed/nonmarking cut')
                check(total['durable_batches'] >= 1, f'{case}/{arm}: exit without durable batch')
                check(a['work'] > (b['work'] if b else 0), f'{case}/{arm}: no committed work growth')
                check(a['sequence'] - (b['sequence'] if b else 0) == total['durable_batches'], f'{case}/{arm}: sequence/batch mismatch')
                check(total['control_retired_bytes'] == 0, f'{case}/{arm}: postmark retirement during marking')
                if epoch is None:
                    epoch = a['epoch']
                check(a['epoch'] == epoch, f'{case}/{arm}: interrupted cycle epoch changed')
                if previous:
                    for k in ('epoch', 'sequence', 'work', 'root_cursor', 'pending', 'discovered', 'birth_frontier', 'captured_root_ids'):
                        check(b[k] == previous[k], f'{case}/{arm}: cold restart changed committed {k}')
                for snap in (before, after):
                    check(set(snap['persistent_root_object_ids']) == expected_roots, f'{case}/{arm}: root IDs')
                    cp = snap['checkpoint']
                    if cp:
                        check(cp['captured_root_count'] == 3 and set(cp['captured_root_ids']) == expected_roots, f'{case}/{arm}: captured roots')
                        check(cp['birth_frontier'] > max(oracle['nodes'] + [oracle['array']]), f'{case}/{arm}: birth frontier')
                cuts.append({'restart': r['label']['restart'], 'epoch': a['epoch'], 'phase': a['phase'], 'sequence': a['sequence'], 'sequence_delta': total['durable_batches'], 'work': a['work'], 'work_delta': a['work'] - (b['work'] if b else 0), 'pending': a['pending'], 'metadata_bytes': total['durable_metadata_bytes'], 'pgc_log_entries': after['physical']['pgc_log_entries'], 'occupied_payload_blocks': after['physical']['occupied_payload_blocks']})
                previous = a
            batches = get('batch_cut')
            expected_batches = expected_exits if batch_enabled else 0
            check(len(batches) == expected_batches, f'{case}/{arm}: batch-cut exit count')
            batch_details = []
            for r in batches:
                restart = r['label']['restart']
                mark, = [m for m in marks if m['label']['restart'] == restart]
                before, after = r['before'], r['snapshot']
                check(before['checkpoint'] == mark['progress']['after']['checkpoint'], f'{case}/{arm}: batch-cut predecessor')
                check(before['checkpoint'] == after['checkpoint'] and after['checkpoint']['phase'] == 'Marking', f'{case}/{arm}: failed attempt changed checkpoint')
                check(bool(after['checkpoint']['manifest_ref']), f'{case}/{arm}: missing full manifest reference')
                for key in ('application_frontier', 'forgotten_application_commits', 'persistent_root_object_ids'):
                    check(before[key] == after[key], f'{case}/{arm}: batch cut changed {key}')
                check(r['selected_checkpoint_unchanged'] is True and r['application_data_and_frontier_unchanged'] is True, f'{case}/{arm}: batch cut assertions')
                check('injected actual mapping FenceData fault After' in r['failed_call']['error'], f'{case}/{arm}: wrong batch-cut error')
                for key in ('durable_metadata_bytes', 'slices', 'durable_batches'):
                    check(r['failed_call'][key] is None, f'{case}/{arm}: fabricated failed-call {key}')
                check(r['successful_call_totals']['durable_batches'] == 0, f'{case}/{arm}: failed attempt published')
                check(r['attempted_gc_calls'] == r['successful_call_totals']['calls'] + 1, f'{case}/{arm}: attempt count')
                following = rr[rr.index(r) + 1]
                check(following['record'] == 'cold_open', f'{case}/{arm}: missing next cold recovery')
                check(following['snapshot']['checkpoint'] == after['checkpoint'], f'{case}/{arm}: recovery changed failed-attempt checkpoint')
                for key in ('application_frontier', 'forgotten_application_commits', 'persistent_root_object_ids'):
                    check(following['snapshot'][key] == after[key], f'{case}/{arm}: recovery changed {key}')
                batch_details.append({'restart': restart, 'sequence': after['checkpoint']['sequence'], 'work': after['checkpoint']['work'], 'successful_calls': r['successful_call_totals']['calls'], 'known_metadata_bytes': r['successful_call_totals']['durable_metadata_bytes'], 'failed_gc_api_ns': r['failed_call']['gc_api_ns'], 'before_physical': before['physical'], 'after_physical': after['physical']})
            cold = get('cold_open')
            expected_cold = reuse + 5 + (restarts + expected_batches + (2 if recovery else 0) if arm == 'interrupted' else 0)
            check(len(cold) == expected_cold, f'{case}/{arm}: cold opens {len(cold)} != {expected_cold}')
            for r in cold:
                check(set(r['snapshot']['persistent_root_object_ids']) == expected_roots, f'{case}/{arm}: cold root IDs')
            rc = get('recovery_interruption')
            expected_recovery = int(arm == 'interrupted' and recovery)
            check(len(rc) == expected_recovery and len(get('pending_publication_exit')) == expected_recovery, f'{case}/{arm}: recovery cut count')
            for r in rc:
                check(r['status'] == 'covered' and 'injected actual mapping FenceData fault After' in r['error'], f'{case}/{arm}: wrong recovery fault')
                check('error return' in r['scope'] and 'no claim' in r['scope'], f'{case}/{arm}: recovery cut qualification')
            primary, = get('primary_complete')
            scenario, = get('scenario_complete')
            pidx = rr.index(primary)
            primary_rows = rr[:pidx]
            terminal = [r for r in primary_rows if r['record'] in ('mark_exit', 'complete', 'batch_cut')]
            check(len([r for r in terminal if r['record'] == 'complete']) == 1, f'{case}/{arm}: primary completion')
            totals = collections.defaultdict(int)
            for r in terminal:
                child_totals = r['successful_call_totals'] if r['record'] == 'batch_cut' else r['progress']['totals']
                for k, v in child_totals.items():
                    if type(v) is int:
                        totals[k] = max(totals[k], v) if k == 'max_gc_api_ns' else totals[k] + v
            pcold = [r for r in primary_rows if r['record'] == 'cold_open']
            totals['cold_opens'] = len(pcold)
            totals['cold_open_ns'] = sum(r['recovery_ns'] for r in pcold)
            check(dict(totals) == primary['summary']['totals'], f'{case}/{arm}: primary totals mismatch')
            check(primary['summary']['batch_cut_process_exits'] == expected_batches and primary['summary']['failed_gc_calls'] == expected_batches, f'{case}/{arm}: failed-call phase counts')
            check(primary['summary']['failed_gc_api_ns'] == sum(r['failed_call']['gc_api_ns'] for r in batches), f'{case}/{arm}: failed-call timing')
            check(primary['summary']['failed_call_metadata_bytes'] is None, f'{case}/{arm}: fabricated failed-call byte total')
            check(primary['summary']['marking_process_exits'] == expected_exits, f'{case}/{arm}: primary exit total')
            snapshots = [r['snapshot'] for r in primary_rows if 'snapshot' in r]
            peak_occupied = max(s['physical']['occupied_payload_blocks'] for s in snapshots)
            peak_pgc = max(s['physical']['pgc_log_entries'] for s in snapshots)
            check(primary['summary']['sampled_peak_occupied_payload_blocks'] == peak_occupied and primary['summary']['sampled_peak_pgc_log_entries'] == peak_pgc, f'{case}/{arm}: primary occupancy peak')
            for snap in [r['snapshot'] for r in rr if 'snapshot' in r]:
                for key in ('exact_live_checkpoint_bytes', 'retained_obsolete_gc_bytes', 'staged_or_abandoned_page_bytes', 'replayed_record_count', 'repeated_trace_work'):
                    check(snap['unavailable'][key] is None, f'{case}/{arm}: invented {key}')
            # Independently recompute generation reuse across all emitted physical samples.
            seen, reused, advances = {}, set(), 0
            for r in rr:
                sample = r.get('snapshot', r.get('progress', {}).get('after', {}))
                for hi, lo, region, block, gen, state in sample.get('block_generations', []):
                    key = hi, lo, region, block
                    old = seen.get(key)
                    if old is not None:
                        check(gen >= old, f'{case}/{arm}: generation regression')
                        if gen > old:
                            reused.add(key)
                            advances += gen - old
                    seen[key] = gen
            gr = scenario['generation_reuse']
            check(gr['distinct_reused_block_keys'] == len(reused) and gr['observed_generation_advances'] == advances, f'{case}/{arm}: reuse summary mismatch')
            total_retired = sum(r['progress']['totals']['control_retired_bytes'] for r in get('complete'))
            results.append({'case': case, 'arm': arm, 'mark_exits': len(marks), 'batch_cuts': len(batches), 'batch_attempts': batch_details, 'recovery_cuts': len(rc), 'cold_opens': len(cold), 'final_reopens': 4, 'validation_records': len(checks), 'all_values_aliases_roots': True, 'marking_cuts': cuts, 'primary': primary['summary'], 'primary_wall_ns': primary['wall_ns'], 'all_cycles_control_retired_bytes': total_retired, 'generation_reuse': gr, 'final_physical': get('final_reopen')[-1]['snapshot']['physical']})
        comparison, = [r for r in rows if r['record'] == 'comparison' and r['case'] == case]
        check(len(comparison['arms']) == 2, f'{case}: incomplete comparison')
        for arm_record in comparison['arms']:
            matching = [r for r in rows if r['record'] == 'primary_complete' and r['label'] == arm_record['label']]
            check(matching == [arm_record], f'{case}: comparison differs from primary')
    check(len([r for r in rows if r['record'] == 'scenario_complete']) == 2 * len(cases), 'scenario count')
    return {'audit': 'PASS', 'format': run['format'], 'qualification': 'V2_ledger_audit', 'ledger': str(path.resolve()), 'rows': len(rows), 'settings': {**{k: run[k] for k in ('nodes', 'array_len', 'restarts', 'reuse_rounds', 'log_blocks', 'transaction_mvcc', 'runner_provenance')}, 'mark_batch_cut': batch_enabled}, 'record_counts': dict(collections.Counter(r['record'] for r in rows)), 'arms': results, 'limits': ['Read-only ledger audit: process exit status remains evidenced by successful parent driver completion, not independently observed here.', 'Oracle success is asserted by executed children; raw object payloads are not stored in JSONL for independent re-execution.', 'Recovery cut is mapping-I/O error return from open followed by process exit; not a mid-syscall kill.', 'Exact checkpoint dependency-closure/obsolete/staged bytes and replay-work counters remain unavailable.', 'Process-cold opens allow a warm OS page cache; occupancy is sampled, not an internal instantaneous peak.']}


def markdown(result):
    s = result['settings']
    out = [f"Audit PASS ({result['qualification']}): {result['rows']} rows; N={s['nodes']}, array slots={s['array_len']}, restarts={s['restarts']}, reuse rounds={s['reuse_rounds']}.", '', '| Case / arm | Mark / batch / recovery exits | Cold opens | Primary calls / batches | Metadata bytes | Peak occupied / PGC entries | Reused block keys |', '| --- | ---: | ---: | ---: | ---: | ---: | ---: |']
    for a in result['arms']:
        p, t = a['primary'], a['primary']['totals']
        out.append(f"| {a['case']} / {a['arm']} | {a['mark_exits']} / {a['batch_cuts']} / {a['recovery_cuts']} | {a['cold_opens']} | {t['calls']} / {t['durable_batches']} | {t['durable_metadata_bytes']} | {p['sampled_peak_occupied_payload_blocks']} / {p['sampled_peak_pgc_log_entries']} | {a['generation_reuse']['distinct_reused_block_keys']} |")
    out += ['', 'Every marking exit has committed batch/sequence growth, increasing committed work, phase Marking and pending work. Committed checkpoints match across cold restarts; all logged value/identity/alias/root checks pass. Four final cold reopens per arm check the exact live set and guest equality.', '', 'Primary timing and metadata totals exclude subsequent reuse cycles and the ancillary recovery-cut fixture. Cold-open counts in the table cover the entire arm. Metadata bytes are known successful-call public append payload counters, not occupied bytes; failed-call metadata bytes remain unknown. Occupancy columns are sampled native payload blocks / raw PGC log entries.', '']
    for case in dict.fromkeys(a['case'] for a in result['arms']):
        cuts = next(a['marking_cuts'] for a in result['arms'] if a['case'] == case and a['arm'] == 'interrupted')
        out.append(f"{case} marking checkpoints: " + '; '.join(f"r{x['restart']}: seq={x['sequence']} (+{x['sequence_delta']} batches), work={x['work']} (+{x['work_delta']}), pending={x['pending']}" for x in cuts) + '.')
    for a in result['arms']:
        if a['batch_attempts']:
            out.append(a['case'] + ' failed batch attempts: ' + '; '.join(f"r{x['restart']}: checkpoint seq={x['sequence']}, work={x['work']} unchanged; raw PGC extent tail={x['before_physical']['pgc_data_extent_tail_bytes']}->{x['after_physical']['pgc_data_extent_tail_bytes']}, log entries={x['before_physical']['pgc_log_entries']}->{x['after_physical']['pgc_log_entries']}" for x in a['batch_attempts']) + '.')
    out += ['', 'All failed attempts return the intended FenceData After error, preserve the full selected manifest and application state, and cold-resume that same checkpoint.' if result['settings']['mark_batch_cut'] else 'MARK_BATCH_CUT disabled: no abandoned checkpoint-attempt coverage.', '', *result['limits']]
    return '\n'.join(out) + '\n'


def terminal_ready(path):
    # Poll only the tail while the parent measures; parse the full ledger once.
    try:
        with path.open('rb') as f:
            f.seek(0, 2)
            f.seek(max(0, f.tell() - 4096))
            data = f.read()
        if not data.endswith(b'\n'):
            return False
        last = json.loads(data.splitlines()[-1])
        return last.get('record') == 'complete' and last.get('format') == 'transaction-gc-interruption-v2'
    except (FileNotFoundError, json.JSONDecodeError, IndexError, UnicodeDecodeError):
        return False


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('ledger', type=pathlib.Path)
    p.add_argument('--json-out', type=pathlib.Path)
    p.add_argument('--report-out', type=pathlib.Path)
    p.add_argument('--wait-seconds', type=float, default=0)
    p.add_argument('--require-cuts', dest='require_cuts', action='store_true', help='require both marking-batch and recovery cuts')
    args = p.parse_args()
    deadline = time.monotonic() + args.wait_seconds
    while True:
        ready = terminal_ready(args.ledger)
        if ready:
            break
        if time.monotonic() >= deadline:
            print('INCOMPLETE: terminal completion not present; no accepted-run verdict.', file=sys.stderr)
            return 2
        time.sleep(1)
    try:
        result = audit(args.ledger, require_cuts=args.require_cuts)
    except (AssertionError, KeyError, TypeError, ValueError) as e:
        print(f'AUDIT FAILURE: {e}', file=sys.stderr)
        return 1
    report = markdown(result)
    if args.json_out:
        args.json_out.write_text(json.dumps(result, indent=2) + '\n')
    if args.report_out:
        args.report_out.write_text(report)
    print(report)
    return 0


if __name__ == '__main__':
    sys.exit(main())
