"""Summarize only the final, complete v4 runs; no estimates from partial ledgers."""
from pathlib import Path
import json

out = Path(__file__).parent
labels = [
    'late-array-mvcc', 'late-graphs-mvcc', 'phase-boundaries-mvcc',
    'late-array-default', 'late-graphs-default', 'normal-release-512',
    'normal-release-4096', 'normal-release-interleaved-16384',
]
summary = {'matrices': [], 'totals': {k: 0 for k in (
    'mark_exits', 'batch_cuts', 'phase_exits', 'recovery_cuts', 'cold_opens',
    'final_reopens', 'pending_publication_exits', 'committed_churn', 'aborted_churn',
    'failed_batch_accepted_work', 'discarded_work_revisited_later')},
    'qualification': 'Finite instrumented ext4 workloads; sampled space peaks and observed API durations, not resource bounds or device traffic.'}
for label in labels:
    audit = json.loads((out / (label + '-audit.json')).read_text())
    assert audit['audit'] == 'PASS' and audit['format'] == 'transaction-gc-interruption-v4'
    rows = [json.loads(line) for line in (out / (label + '.jsonl')).read_text().splitlines()]
    assert rows[-1] == {'record': 'complete', 'format': 'transaction-gc-interruption-v4'}
    matrix = {'label': label, 'settings': audit['settings'], 'record_counts': audit['record_counts'], 'arms': []}
    summary['totals']['pending_publication_exits'] += audit['record_counts'].get('pending_publication_exit', 0)
    for row in rows:
        if row['record'] == 'application_churn':
            summary['totals']['committed_churn'] += row['committed_transactions']
            summary['totals']['aborted_churn'] += row['aborted_attempts']
    for arm in audit['arms']:
        primary, m = arm['primary'], arm['measurements']
        totals = primary['totals']
        opened = m['recovery_read_sums']['cold_open']
        native = opened['native']
        failed = m['recovery_read_sums']['recovery_interruption']
        h = m['sampled_peak_exact_history']
        snapshot_rows = [r for r in rows if r.get('label', {}).get('case') == arm['case'] and r.get('label', {}).get('arm') == arm['arm']]
        snapshots = []
        for row in snapshot_rows:
            for value in [row.get('snapshot'), row.get('before'), row.get('progress', {}).get('before'), row.get('progress', {}).get('after')]:
                if isinstance(value, dict) and 'protection' in value:
                    snapshots.append(value)
        byte_fields = ['physical_bytes', 'record_bytes', 'directly_protected_record_bytes',
                       'obsolete_but_protected_record_bytes', 'unknown_record_bytes',
                       'reclaimable_record_bytes', 'reclaimable_extent_bytes']
        protection_peaks = {k: max((s['protection']['totals'][k] for s in snapshots), default=0) for k in byte_fields}
        images = [r['failed_attempt_images'] for r in snapshot_rows if r['record'] == 'batch_cut']
        attempts = {k: sum(i[k] for i in images) for k in (
            'produced_record_bytes', 'produced_published_record_bytes', 'produced_unpublished_record_bytes',
            'produced_publication_unknown_record_bytes', 'preexisting_newly_published_record_bytes', 'disappeared_record_bytes')}
        assert all(i['exact'] for i in images)
        item = {
            'case': arm['case'], 'arm': arm['arm'],
            'gc_seconds': totals['gc_api_ns'] / 1e9,
            'max_gc_call_ms': totals['max_gc_api_ns'] / 1e6,
            'primary_open_seconds': totals['cold_open_ns'] / 1e9,
            'gc_calls': totals['calls'], 'durable_batches': totals['durable_batches'],
            'metadata_payload_bytes': totals['durable_metadata_bytes'],
            'peak_occupied_blocks': primary['sampled_peak_occupied_payload_blocks'],
            'peak_pgc_entries': primary['sampled_peak_pgc_log_entries'],
            'all_cycle_peak_occupied_blocks': max(s['physical']['occupied_payload_blocks'] for s in snapshots),
            'all_cycle_min_free_blocks': min(s['physical']['payload_free_blocks'] for s in snapshots),
            'history_peaks': h, 'protection_peaks': protection_peaks,
            'native_open_retrievals': native['ordinary_entry_visits'] + native['addressed_entry_visits'] + native['cursor_entry_visits'],
            'native_open_unique_entries_summed': native['unique_physical_entries'],
            'native_open_repeated_entries': native['repeated_physical_entry_visits'],
            'native_work': native, 'failed_open_work': failed,
            'trace': arm['primary_trace'], 'cut_progress': arm['primary_cut_progress'],
            'retirement': arm['primary_retirement'], 'all_cycle_retirement': arm['all_cycles_retirement'],
            'failed_attempt_images': attempts, 'final_physical': arm['final_physical'],
            'generation_reuse': arm['generation_reuse'],
        }
        for k in ('mark_exits', 'batch_cuts', 'phase_exits', 'recovery_cuts', 'cold_opens', 'final_reopens'):
            summary['totals'][k] += arm[k] if isinstance(arm[k], int) else len(arm[k])
        for k in ('failed_batch_accepted_work', 'discarded_work_revisited_later'):
            summary['totals'][k] += arm['primary_trace'][k]
        matrix['arms'].append(item)
    summary['matrices'].append(matrix)
(out / 'completion-summary.json').write_text(json.dumps(summary, indent=2) + '\n')
print(json.dumps(summary['totals'], indent=2))
for m in summary['matrices']:
    for a in m['arms']:
        print(m['label'], a['case'], a['arm'], 'GC_s', round(a['gc_seconds'], 3),
              'max_ms', round(a['max_gc_call_ms'], 3), 'peak_blocks', a['peak_occupied_blocks'],
              'retired_MiB', a['retirement']['retired_extent_bytes'] / 2**20,
              'reused', a['generation_reuse']['distinct_reused_block_keys'])
