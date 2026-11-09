from pathlib import Path
import json
import re

out = Path(__file__).parent
root = Path('/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/gc-interleaving')
s = json.loads((out / 'completion-summary.json').read_text())
t = (out / 'completion-report-template.md').read_text()
def table(headers, rows):
    return '\n'.join(['| ' + ' | '.join(headers) + ' |',
                      '| ' + ' | '.join('---' for _ in headers) + ' |',
                      *['| ' + ' | '.join(map(str, row)) + ' |' for row in rows]])
def audit(label):
    return json.loads((out / (label + '-audit.json')).read_text())
suite_rows = []
for label, name in [('full-default-final', 'Default'), ('full-mvcc-final', '`transaction-mvcc`')]:
    text = (out / (label + '.log')).read_text()
    matches = re.findall(r'test result: ok\. (\d+) passed; (\d+) failed; (\d+) ignored;', text)
    assert len(matches) == 1 and matches[0][1] == '0'
    suite_rows.append([name, *matches[0]])
replacements = {'SUITES': table(['Feature set', 'Passed', 'Failed', 'Ignored'], suite_rows)}
matrix_rows, replay_rows, storage_rows, release_rows = [], [], [], []
failed_bytes = dict.fromkeys(['produced_record_bytes', 'produced_published_record_bytes',
                             'produced_unpublished_record_bytes', 'produced_publication_unknown_record_bytes'], 0)
largest_normal_blocks = 0
for matrix in s['matrices']:
    label = matrix['label']
    a = audit(label)
    config = matrix['settings']
    counts = matrix['record_counts']
    profile = 'release' if label.startswith('normal-release') else 'debug'
    mode = 'MVCC/open marking' if config['mvcc_interleaving'] else 'exclusive'
    names = ', '.join(x['case'] for x in matrix['arms'] if x['arm'] == 'uninterrupted')
    matrix_rows.append([label, str(config['nodes']) + ' / ' + str(config['array_len']),
                        profile + ', ' + mode, names,
                        ' / '.join(str(counts.get(k, 0)) for k in ('mark_exit', 'batch_cut', 'phase_exit', 'recovery_interruption')),
                        counts.get('cold_open', 0)])
    for arm in matrix['arms']:
        for k in failed_bytes:
            failed_bytes[k] += arm['failed_attempt_images'][k]
        assert arm['final_physical']['pgc_log_entries'] == 0
        assert arm['final_physical']['pgc_data_extent_tail_bytes'] == 28
        assert arm['generation_reuse']['distinct_reused_block_keys'] > 0
        if arm['arm'] != 'interrupted':
            continue
        name = label + ' / ' + arm['case']
        trace = arm['trace']
        if label.startswith('late-'):
            replay_rows.append([name, f"{arm['native_open_retrievals']:,}",
                                f"{arm['native_open_repeated_entries']:,}",
                                f"{trace['unique_logical_work']:,} / {trace['repeated_logical_work']:,}",
                                f"{trace['failed_batch_accepted_work']} / {trace['discarded_work_revisited_later']}"])
        p, r = arm['protection_peaks'], arm['retirement']
        storage_rows.append([name, f"{p['directly_protected_record_bytes']/2**10:.1f}",
                             f"{p['unknown_record_bytes']/2**20:.2f}",
                             f"{r['retired_extent_bytes']/2**20:.1f} / {r['retired_extents']}",
                             arm['generation_reuse']['distinct_reused_block_keys']])
    if label.startswith('normal-release'):
        largest_normal_blocks = max(largest_normal_blocks, *(arm['all_cycle_peak_occupied_blocks'] for arm in matrix['arms']))
        for u in (arm for arm in matrix['arms'] if arm['arm'] == 'uninterrupted'):
            i = next(arm for arm in matrix['arms'] if arm['arm'] == 'interrupted' and arm['case'] == u['case'])
            release_rows.append([str(config['nodes']) + ' / ' + str(config['array_len'] if u['case'] == 'largearray' else 2) + ' / ' + u['case'],
                f"{u['gc_seconds']:.3f} / {i['gc_seconds']:.3f}",
                f"{u['gc_calls']:,} / {i['gc_calls']:,}",
                f"{u['max_gc_call_ms']:.2f} / {i['max_gc_call_ms']:.2f}",
                f"{u['all_cycle_peak_occupied_blocks']} / {i['all_cycle_peak_occupied_blocks']}",
                f"{u['metadata_payload_bytes']/2**20:.2f} / {i['metadata_payload_bytes']/2**20:.2f}",
                f"{u['generation_reuse']['distinct_reused_block_keys']} / {i['generation_reuse']['distinct_reused_block_keys']}"])
    # The final independent cold verification has no remaining validated PGC records.
    rows = [json.loads(line) for line in (out / (label + '.jsonl')).read_text().splitlines()]
    for arm in matrix['arms']:
        finals = [row for row in rows if row['record'] == 'final_reopen' and row['label']['case'] == arm['case'] and row['label']['arm'] == arm['arm']]
        assert len(finals) == 4 and finals[-1]['snapshot']['history']['records']['total']['record_bytes'] == 0
replacements['MATRICES'] = table(['Run', 'Configured nodes / ARRAY_LEN', 'Build / execution', 'Graphs', 'Mark / batch / phase / failed-open exits', 'Cold opens'], matrix_rows)
c = s['totals']
replacements['COUNTS'] = (f"{c['mark_exits']} committed-mark exits, {c['batch_cuts']} failed-checkpoint exits, "
    f"{c['phase_exits']} exclusive-phase exits, {c['pending_publication_exits']} pending-publication setup exits, {c['recovery_cuts']} interrupted-open exits, "
    f"{c['cold_opens']} successful cold opens and {c['final_reopens']} final cold verifications; "
    f"{c['committed_churn']} committed changes and {c['aborted_churn']} abort attempts")
replacements['REPLAY'] = table(['Interrupted run / graph', 'Retrieved entries', 'Repeated entry visits', 'Unique / repeated logical work', 'Failed / revisited work'], replay_rows)
replacements['FAILED_WORK'] = str(c['failed_batch_accepted_work'])
assert c['failed_batch_accepted_work'] == c['discarded_work_revisited_later']
replacements['STORAGE'] = table(['Second arm / graph', 'Peak directly protected KiB', 'Peak unknown MiB', 'Confirmed retired MiB / extents, primary', 'Reused block keys, all cycles'], storage_rows)
for key, field in [('FAILED_BYTES', 'produced_record_bytes'), ('PUBLISHED', 'produced_published_record_bytes'),
                   ('UNPUBLISHED', 'produced_unpublished_record_bytes'), ('PUB_UNKNOWN', 'produced_publication_unknown_record_bytes')]:
    replacements[key] = f'{failed_bytes[field]:,}'
replacements['RELEASE'] = ('U / I below denotes the first / second independent no-cut arm. A native block is 512 KiB.\n\n' +
    table(['Nodes / slots / graph', 'GC seconds U / I', 'GC calls U / I', 'Max GC call ms U / I', 'Sampled peak blocks, all cycles U / I', 'Successful metadata payload MiB U / I', 'Reused keys U / I'], release_rows))
assert largest_normal_blocks < 508
replacements['PRESSURE_DECISION'] = (
    f'The largest sampled normal-budget occupancy is {largest_normal_blocks} payload blocks '
    f'({largest_normal_blocks/2:.1f} MiB) in a 512-block mapping with four metadata blocks. '
    'All tested cycles finish, reclaim history and demonstrate reuse without a capacity error. '
    '**Keep the existing end-of-cycle history retirement.** These finite runs do not justify '
    'adding mid-mark trimming, another persistent directory or a second log. Revisit the decision '
    'if a representative workload actually exhausts space; the samples do not establish an endless-writer guarantee.')
for key, value in replacements.items():
    token = '{{' + key + '}}'
    assert token in t, key
    t = t.replace(token, value)
assert '{{' not in t
t += '\nImplementation/test tooling: `d82fb88066`; iterative promotion fix: `b853d38bb9`;\nfinal source with exhaustion diagnostics: `ca66da6b46`. Results, archive and the meeting\nchecklist are committed separately.\n'
(root / 'docs/shisoft/2026-11-09-gc-autopilot-completion-results.md').write_text(t)
print('Wrote final completion report; all counts and tables derived from completed audited ledgers.')
