#!/usr/bin/env python3
"""Audit a completed transaction-gc-interruption-v4 ledger without opening native files.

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


HISTORY_CATEGORIES = ('selected_closure', 'other_published_manifests',
                      'other_published_dependencies', 'unreferenced_images')
HISTORY_METRICS = ('records', 'record_bytes', 'payload_bytes')
READ_FIELDS = ('gc_record_reads', 'gc_record_bytes', 'unique_gc_records',
               'unique_gc_record_bytes', 'repeated_gc_record_reads',
               'repeated_gc_record_bytes', 'manifest_scan_steps',
               'manifest_scan_work', 'manifest_candidates', 'certificate_groups',
               'certificate_frames')


NATIVE_FIELDS = (
    'ordinary_stream_visits',
    'cursor_instances',
    'propagated_scope_entries',
    'ordinary_entry_visits',
    'ordinary_examined_entry_visits',
    'addressed_entry_visits',
    'endpoint_entry_visits',
    'supersession_entry_visits',
    'control_attempt_entry_visits',
    'cursor_entry_visits',
    'entry_crc_validations',
    'unique_physical_entries',
    'repeated_physical_entry_visits',
    'ordinary_application_commit_visits',
    'cursor_commit_visits',
    'publication_reduction_visits',
    'winner_reduction_attempts',
    'winner_reduction_successes',
    'cursor_publication_visits',
    'cursor_application_commit_visits',
    'classified_application_commit_visits',
    'selected_application_commit_visits',
    'nonobject_reduction_visits',
    'nonobject_reduction_successes',
    'nonobject_materialization_attempts',
    'nonobject_materialization_successes',
    'candidate_visits',
    'hydration_attempts',
    'hydration_successes',
    'materialization_attempts',
    'materialization_successes',
)


NATIVE_COVERAGE = {
    'version': 1,
    'scope': 'native_log_entry_retrievals_and_replay_work',
    'status': 'complete_for_labeled_sources_in_explicit_context',
    'interval': 'begin_finish',
    'entry_sources': ['bulk_log_entries', 'addressed_log_entry', 'committed_cursor_raw_entry'],
    'worker_context': 'calling_thread_and_explicit_token_descendants',
    'exclusions': ['headers_and_nonentry_physical_io', 'work_outside_observation_interval',
                   'unpropagated_threads', 'original_gc_graph_tracing'],
}


def audit_native_coverage(coverage):
    check(coverage == NATIVE_COVERAGE and type(coverage['version']) is int,
          'native replay coverage contract')


def u64(value, name):
    check(type(value) is int and 0 <= value < 2**64, f'invalid u64 {name}')
    return value


def interval_union(ranges):
    """Half-open ordinals; merge without allocating one entry per work unit."""
    merged = []
    for start, end in sorted(ranges):
        u64(start, 'trace interval start')
        u64(end, 'trace interval end')
        check(start < end, 'invalid trace interval')
        if merged and start <= merged[-1][1]:
            merged[-1] = (merged[-1][0], max(end, merged[-1][1]))
        else:
            merged.append((start, end))
    return merged


def interval_size(ranges):
    return sum(end - start for start, end in interval_union(ranges))


def interval_overlap(left, right):
    left, right = interval_union(left), interval_union(right)
    i = j = total = 0
    while i < len(left) and j < len(right):
        a, b = left[i], right[j]
        total += max(0, min(a[1], b[1]) - max(a[0], b[0]))
        if a[1] <= b[1]:
            i += 1
        else:
            j += 1
    return total


PHASE_CUTS = ('closing', 'sealed', 'relocated', 'retired')
TERMINAL_RECORDS = ('mark_exit', 'phase_exit', 'batch_cut', 'complete')


def audit_phase_settings(run):
    phases = run['phase_cuts']
    check(type(phases) is list and all(type(p) is str and p in PHASE_CUTS for p in phases),
          'invalid phase cuts')
    check(phases == [p for p in PHASE_CUTS if p in phases], 'phase cut order/duplicate')
    check(not any(p in ('closing', 'sealed') for p in phases) or run['mvcc_interleaving'] is True,
          'closing/sealed cuts require MVCC interleaving')
    return phases


def audit_phase_exit(row, require_finalized=False):
    p = row['progress']
    phase = p['cut_phase']
    check(phase in PHASE_CUTS and row['label']['stage'] == 'phase_' + phase, 'phase exit label/target')
    check(p['incomplete_marking'] is False and row['validation']['exact_live_set'] is False,
          'phase exit completion claim')
    report = p['cut_report']
    check(report['transactions_allowed'] is False, 'phase exit transaction admission')
    for key in ('copied_objects', 'copied_bytes', 'control_retired_bytes'):
        u64(report[key], f'phase report {key}')
    check(type(report['reclaimed_chunks']) is list, 'phase reclaimed chunks')
    after = p['after']
    if phase == 'closing':
        check(after['runtime_closing'] is True, 'closing phase flag')
    elif phase == 'sealed':
        check(after['runtime_finalized'] is True, 'sealed phase flag')
        check(after['checkpoint'] is not None and after['checkpoint']['final_union_sealed'] is True, 'sealed checkpoint flag')
    elif phase == 'relocated':
        check(report['copied_objects'] > 0, 'relocated phase copied objects')
    elif phase == 'retired':
        check(report['control_retired_bytes'] > 0 or bool(report['reclaimed_chunks']), 'retired phase progress')
    if require_finalized and phase in ('relocated', 'retired'):
        check(after['runtime_finalized'] is True, 'post-seal finalized phase flag')
    return {'phase': phase, 'restart': row['label']['restart'], 'cut_report': report,
            'runtime_closing': after['runtime_closing'], 'runtime_finalized': after['runtime_finalized'],
            'checkpoint': after['checkpoint']}


TRACE_FIELDS = ('callbacks', 'total_work', 'root_work', 'object_work', 'bytes',
                'distinct_ordinal_work', 'repeated_ordinal_work')
VIEW_FIELDS = ('epoch', 'generation', 'publication_cut', 'birth_frontier')


def audit_trace(sample):
    check(sample['format'] == 'gc-trace-work-v1', 'trace schema')
    check(sample['valid'] is True, 'invalid trace measurement')
    for field in TRACE_FIELDS:
        u64(sample[field], f'trace {field}')
    check(sample['total_work'] == sample['root_work'] + sample['object_work'],
          'trace root/object work balance')
    check(sample['total_work'] == sample['distinct_ordinal_work'] + sample['repeated_ordinal_work'],
          'trace distinct/repeated work balance')
    check(sample['callbacks'] <= sample['total_work'] and
          bool(sample['callbacks']) == bool(sample['total_work']), 'trace callback work balance')
    views = {}
    previous = None
    for entry in sample['views']:
        view = tuple(u64(entry['view'][k], f'trace view {k}') for k in VIEW_FIELDS)
        check(previous is None or previous < view, 'trace view order/duplicate')
        previous = view
        ranges = [(u64(s['start'], 'trace start'), u64(s['end'], 'trace end'))
                  for s in entry['spans']]
        check(bool(ranges) and ranges == interval_union(ranges), 'trace intervals not canonical')
        views[view] = ranges
    check(sum(interval_size(r) for r in views.values()) == sample['distinct_ordinal_work'],
          'trace interval work balance')
    return views


def primary_trace(terminals):
    """Child terminal scopes are disjoint; gc_progress is cumulative observation."""
    views, failed_views, later_views = {}, {}, {}
    sums = {k: 0 for k in TRACE_FIELDS}
    failed_work = 0
    # Reverse traversal makes each failed-attempt overlap use subsequent work.
    discarded_revisited = {}
    for row in reversed(terminals):
        failed = row['record'] == 'batch_cut'
        sample = row['trace'] if failed else row['progress']['trace']
        ranges_by_view = audit_trace(sample)
        for key in TRACE_FIELDS:
            sums[key] += sample[key]
        if failed:
            failed_work += sample['total_work']
        for view, ranges in ranges_by_view.items():
            views.setdefault(view, []).extend(ranges)
            if failed:
                failed_views.setdefault(view, []).extend(ranges)
                # Save actual intersections, unioning repeated failed ranges once.
                for a, b in ranges:
                    for c, d in interval_union(later_views.get(view, [])):
                        if max(a, c) < min(b, d):
                            discarded_revisited.setdefault(view, []).append((max(a, c), min(b, d)))
            else:
                later_views.setdefault(view, []).extend(ranges)
    unique = sum(interval_size(r) for r in views.values())
    return {
        'terminal_samples': len(terminals),
        'callbacks': sums['callbacks'], 'total_work': sums['total_work'],
        'root_work': sums['root_work'], 'object_work': sums['object_work'], 'bytes': sums['bytes'],
        'unique_logical_work': unique,
        'repeated_logical_work': sums['total_work'] - unique,
        'within_child_repeated_work': sums['repeated_ordinal_work'],
        'cross_child_repeated_work': sums['distinct_ordinal_work'] - unique,
        'failed_batch_accepted_work': failed_work,
        'failed_batch_unique_logical_work': sum(interval_size(r) for r in failed_views.values()),
        'discarded_work_revisited_later': sum(interval_size(r) for r in discarded_revisited.values()),
        'views': [{'view': dict(zip(VIEW_FIELDS, view)),
                   'spans': [{'start': a, 'end': b} for a, b in interval_union(ranges)]}
                  for view, ranges in sorted(views.items())],
    }


def primary_cut_progress(trace, marks):
    """Only a full single-view ordinal union supports a cycle-work fraction."""
    if not marks or len(trace['views']) != 1:
        return None
    entry = trace['views'][0]
    unique = trace['unique_logical_work']
    if unique == 0 or entry['spans'] != [{'start': 0, 'end': unique}]:
        return None
    view = tuple(entry['view'][k] for k in VIEW_FIELDS)
    checkpoints = [r['progress']['after']['checkpoint'] for r in marks]
    if any(tuple(c[k] for k in VIEW_FIELDS) != view for c in checkpoints):
        return None
    cuts = []
    for row, cp in zip(marks, checkpoints):
        work = u64(cp['work'], 'cut selected work')
        check(0 < work <= unique, 'cut work exceeds observed single-view union')
        cuts.append({'restart': row['label']['restart'], 'selected_work': work,
                     'fraction': work / unique, 'next_pending_cursor': cp['next_pending_cursor']})
    return {'qualification': 'single_full_primary_view_union', 'view': entry['view'],
            'unique_view_work': unique, 'max_cut_fraction': max(c['fraction'] for c in cuts),
            'cuts': cuts}


PROTECTION_SCOPE = {
    'physical_inventory': True, 'object_bodies': True, 'current': True,
    'epoch_e': True, 'dependencies': False, 'control': False, 'recovery': False,
    'sources': True, 'readers': False, 'retirement_predicates': True,
}
PROTECTION_FIELDS = ('physical_bytes', 'record_bytes', 'header_bytes', 'padding_bytes',
                     'unknown_bytes', 'directly_protected_record_bytes',
                     'obsolete_but_protected_record_bytes', 'unknown_record_bytes',
                     'reclaimable_record_bytes', 'reclaimable_extent_bytes', 'reclaimable_extents')
PROTECTION_REASONS = {'current', 'epoch_e', 'object_body', 'dependency', 'control',
                      'recovery', 'source', 'reader', 'identity_fence', 'unknown'}


def audit_pgc_dependency_closure(snapshot):
    c = snapshot['protection']['pgc_dependency_closure']
    check(type(c['complete']) is bool, 'PGC closure completion flag')
    u64(c['resident_pages'], 'PGC closure resident pages')
    def reference(value):
        check(type(value) is list and len(value) == 80 and
              all(type(v) is int and 0 <= v < 256 for v in value), 'PGC closure reference')
        return tuple(value)
    selected = c['selected_manifest_ref']
    if selected is not None:
        reference(selected)
    check(type(c['unknown']) is list, 'PGC closure unknown entries')
    seen = set()
    for entry in c['unknown']:
        ref = reference(entry['reference'])
        check(ref not in seen, 'PGC closure duplicate unknown reference')
        seen.add(ref)
        check(type(entry['cause']) is str and bool(entry['cause'].strip()), 'PGC closure unknown cause')
    error = c['selection_error']
    check(error is None or (type(error) is str and bool(error.strip())), 'PGC closure selection error')
    check(c['complete'] == (not c['unknown'] and error is None), 'PGC closure completion balance')
    if error is not None:
        check(selected is None and c['resident_pages'] == 0 and not c['unknown'], 'PGC closure failed selection claim')
    else:
        cp = snapshot['checkpoint']
        check(selected == (cp['manifest_ref'] if cp else None), 'PGC closure selected authority mismatch')
        if selected is None:
            check(c['resident_pages'] == 0 and not c['unknown'], 'PGC closure without selected authority')
        elif c['complete']:
            check(c['resident_pages'] > 0, 'PGC closure missing selected page')
    return c


def audit_protection(snapshot):
    p = snapshot['protection']
    audit_pgc_dependency_closure(snapshot)
    check(p['format'] == 'native-protection-v1', 'protection schema')
    check(p['scope'] == PROTECTION_SCOPE and all(type(v) is bool for v in p['scope'].values()),
          'protection coverage contract')
    check(p['exact'] is False and bool(p['conservative_fences']), 'protection exactness claim')
    check(type(p['e_present']) is bool, 'protection E presence')
    coverage = p['coverage']
    for key in ('selected_control_closure', 'uncovered_lp_protection', 'source_reader_union', 'allocator_tail_eligibility'):
        check(coverage[key] is True, f'protection capture coverage {key}')
    check(type(coverage['remaining_unknown']) is str and bool(coverage['remaining_unknown'].strip()), 'protection remaining unknown scope')
    totals = {k: 0 for k in PROTECTION_FIELDS}
    reason_bytes = collections.Counter()
    keys = set()
    def reasons(values):
        check(type(values) is list and len(values) == len(set(values)) and
              set(values) <= PROTECTION_REASONS, 'protection reasons')
        check('reader' not in values, 'protection separate reader attribution unavailable')
        return set(values)
    for extent in p['extents']:
        key = tuple(extent['key'])
        check(len(key) == 5 and key not in keys, 'protection extent identity')
        keys.add(key)
        for i, value in enumerate(key):
            u64(value, 'protection extent key')
            check(i < 2 or value < 2**32, 'protection extent u32 key')
        for k in ('bytes', 'header_bytes', 'padding_bytes', 'unknown_bytes'):
            u64(extent[k], f'protection extent {k}')
        check(extent['bytes'] > 0, 'protection empty extent')
        fences = reasons(extent['reasons'])
        eligible = extent['retirement_eligible']
        check(eligible is None or type(eligible) is bool, 'protection retirement eligibility')
        accounted = extent['header_bytes'] + extent['padding_bytes'] + extent['unknown_bytes']
        ranges = []
        all_obsolete = True
        unknown = extent['unknown_bytes'] != 0
        for record in extent['records']:
            start, size = (u64(record[k], f'protection record {k}') for k in ('offset', 'bytes'))
            u64(record['digest'], 'protection digest')
            end = start + size
            check(size > 0 and extent['header_bytes'] <= start < end <= extent['bytes'] and
                  end < 2**64, 'protection record bounds')
            ranges.append((start, end))
            accounted += size
            totals['record_bytes'] += size
            own = reasons(record['reasons'])
            obsolete = record['proven_obsolete']
            check(type(obsolete) is bool, 'protection obsolete flag')
            directly_protected = bool(own & {'current', 'epoch_e', 'object_body', 'dependency'})
            check(not (directly_protected and obsolete), 'protection directly protected marked obsolete')
            combined = own | fences
            record_unknown = 'unknown' in combined or (not directly_protected and not obsolete)
            if record_unknown:
                combined.add('unknown')
            for reason in combined:
                reason_bytes[reason] += size
            category = ('directly_protected_record_bytes' if directly_protected else
                        'unknown_record_bytes' if record_unknown else
                        'obsolete_but_protected_record_bytes' if combined else
                        'reclaimable_record_bytes')
            totals[category] += size
            all_obsolete &= obsolete
            unknown |= record_unknown
        ranges.sort()
        check(all(a[1] <= b[0] for a, b in zip(ranges, ranges[1:])), 'protection overlapping records')
        check(accounted == extent['bytes'], 'protection extent partition')
        totals['physical_bytes'] += extent['bytes']
        for k in ('header_bytes', 'padding_bytes', 'unknown_bytes'):
            totals[k] += extent[k]
        if not unknown and all_obsolete and not fences and eligible is True:
            totals['reclaimable_extent_bytes'] += extent['bytes']
            totals['reclaimable_extents'] += 1
    for k in PROTECTION_FIELDS:
        u64(p['totals'][k], f'protection total {k}')
    check(p['totals'] == totals, 'protection totals/partitions mismatch')
    for k, value in p['record_bytes_by_reason'].items():
        check(k in PROTECTION_REASONS, 'protection unknown reason')
        u64(value, f'protection reason {k}')
    check(p['record_bytes_by_reason'] == dict(reason_bytes), 'protection overlapping reason totals')
    return p


RETIREMENT_DECISIONS = {
    'whole_dead': {'retain_record', 'proven_obsolete_record', 'blocked_recovery_copy_stream',
                   'blocked_source_or_transition_guard', 'backend_retired', 'backend_refused',
                   'backend_error_uncertain', 'retired'},
    'pgc_history': {'proven_obsolete_record', 'blocked_pgc_dependency_or_newer_manifest',
                    'blocked_surviving_log_pointer', 'backend_refused', 'retired'},
    'control': {'proven_obsolete_extent', 'blocked_selected_or_resident_source',
                'blocked_uncovered_dependency', 'blocked_source_or_transition_guard',
                'backend_retired', 'backend_refused', 'backend_error_uncertain', 'retired'},
}
RECORD_DECISIONS = {'retain_record', 'proven_obsolete_record', 'blocked_pgc_dependency_or_newer_manifest'}


def retirement_event_totals(events):
    groups, extents, obsolete, retired = {}, {}, set(), {}
    backend = {}
    for event in events:
        path, decision = event['path'], event['decision']
        check(path in RETIREMENT_DECISIONS and decision in RETIREMENT_DECISIONS[path],
              'retirement path/decision contract')
        key = tuple(event['key'])
        check(len(key) == 5, 'retirement extent key')
        for value in key:
            u64(value, 'retirement extent key')
        blocks = u64(event['span_blocks'], 'retirement span blocks')
        size = u64(event['extent_bytes'], 'retirement extent bytes')
        check(0 < blocks < 2**32 and size == blocks * 512 * 1024, 'retirement extent span')
        check(key not in extents or extents[key] == size, 'retirement extent identity/size mismatch')
        extents[key] = size
        record_bytes = u64(event['record_bytes'], 'retirement record bytes')
        offset = event['offset']
        if decision in RECORD_DECISIONS:
            u64(offset, 'retirement record offset')
            check(record_bytes > 0 and offset + record_bytes <= size, 'retirement record bounds')
        else:
            check(offset is None and record_bytes == 0, 'retirement extent event has record bytes')
        group = groups.setdefault(decision, {'event_count': 0, 'record_probe_bytes': 0, 'extents': {}})
        group['event_count'] += 1
        group['record_probe_bytes'] += record_bytes
        group['extents'][key] = size
        if decision == 'proven_obsolete_record':
            obsolete.add((key, offset, record_bytes))
        if decision in {'backend_retired', 'backend_refused', 'backend_error_uncertain'}:
            backend[path, key] = decision
        if decision == 'retired':
            if path in ('whole_dead', 'control'):
                check(backend.pop((path, key), None) == 'backend_retired',
                      'retirement missing successful backend outcome')
            retired[key] = size
    by_decision = {d: {'event_count': g['event_count'], 'record_probe_bytes': g['record_probe_bytes'],
                       'unique_extent_bytes': sum(g['extents'].values()), 'unique_extents': len(g['extents'])}
                   for d, g in sorted(groups.items())}
    ranges = collections.defaultdict(list)
    for key, offset, size in obsolete:
        ranges[key].append((offset, offset + size))
    for spans in ranges.values():
        spans.sort()
        check(all(a[1] <= b[0] for a, b in zip(spans, spans[1:])), 'retirement obsolete record alias')
    return {'event_visits': len(events), 'by_decision': by_decision,
            'unique_proven_obsolete_records': len(obsolete),
            'unique_proven_obsolete_record_bytes': sum(size for _, _, size in obsolete),
            'retired_extents': len(retired), 'retired_extent_bytes': sum(retired.values())}


def audit_retirement(sample):
    check(sample['format'] == 'native-retirement-decisions-v1', 'retirement schema')
    check(type(sample['scope']) is str and bool(sample['scope'].strip()), 'retirement scope')
    totals = retirement_event_totals(sample['events'])
    for decision, group in sample['by_decision'].items():
        for key, value in group.items():
            u64(value, f'retirement summary {decision}/{key}')
    check(sample['by_decision'] == totals['by_decision'], 'retirement decision summary mismatch')
    for key in ('retired_extents', 'retired_extent_bytes'):
        u64(sample[key], f'retirement summary {key}')
        check(sample[key] == totals[key], 'retirement retired summary mismatch')
    return totals


def terminal_retirement(rows):
    samples = [r['retirement_measurement'] if r['record'] == 'batch_cut' else
               r['progress']['retirement_measurement'] for r in rows]
    for sample in samples:
        audit_retirement(sample)
    return {'terminal_samples': len(samples),
            **retirement_event_totals([e for sample in samples for e in sample['events']])}


FAILED_IMAGE_FIELDS = (
    'produced_record_bytes', 'produced_published_record_bytes',
    'produced_unpublished_record_bytes', 'produced_publication_unknown_record_bytes',
    'preexisting_newly_published_record_bytes', 'disappeared_record_bytes',
)


def audit_failed_attempt_images(row):
    m = row['failed_attempt_images']
    check(m['format'] == 'pgc-failed-attempt-v1', 'failed image schema')
    for key in ('exact', 'isolated_append_only', 'inventory_complete', 'publications_complete'):
        check(type(m[key]) is bool, f'failed image boolean {key}')
    for key in FAILED_IMAGE_FIELDS:
        u64(m[key], f'failed image {key}')
    check(type(m['scope']) is str and bool(m['scope'].strip()), 'failed image scope')
    check(m['isolated_append_only'] is True, 'failed image fixture not isolated append-only')
    check(m['exact'] == (m['isolated_append_only'] and m['inventory_complete'] and
                        m['publications_complete'] and m['disappeared_record_bytes'] == 0),
          'failed image exactness gates')
    identities, addresses = set(), collections.defaultdict(list)
    produced = published = unpublished = unknown = 0
    for image in m['produced']:
        incarnation = image['incarnation']
        check(type(incarnation) is list and len(incarnation) == 2, 'failed image incarnation')
        physical = tuple(u64(v, 'failed image incarnation') for v in incarnation) + tuple(
            u64(image[k], f'failed image {k}') for k in ('region', 'chunk', 'generation'))
        offset, size, digest = (u64(image[k], f'failed image {k}') for k in ('offset', 'bytes', 'digest'))
        check(size > 0 and offset + size < 2**64, 'failed image bounds')
        identity = physical + (offset, size, digest)
        check(identity not in identities, 'failed image duplicate identity')
        identities.add(identity)
        addresses[physical].append((offset, offset + size))
        check(type(image['published']) is bool, 'failed image published flag')
        produced += size
        if image['published']:
            published += size
        elif m['publications_complete']:
            unpublished += size
        else:
            unknown += size
    for ranges in addresses.values():
        ranges.sort()
        check(all(a[1] <= b[0] for a, b in zip(ranges, ranges[1:])), 'failed image overlapping addresses')
    check(produced == m['produced_record_bytes'], 'failed image produced byte sum')
    check((published, unpublished, unknown) == (
        m['produced_published_record_bytes'], m['produced_unpublished_record_bytes'],
        m['produced_publication_unknown_record_bytes']), 'failed image publication partition')
    check(m['produced_record_bytes'] == sum(m[k] for k in (
        'produced_published_record_bytes', 'produced_unpublished_record_bytes',
        'produced_publication_unknown_record_bytes')), 'failed image byte partition')
    check(m['produced_published_record_bytes'] == 0 and
          m['preexisting_newly_published_record_bytes'] == 0 and
          m['disappeared_record_bytes'] == 0, 'failed image fixture publication/disappearance')
    return m


def audit_history(snapshot):
    audit_protection(snapshot)
    check(type(snapshot['runtime_closing']) is bool and type(snapshot['runtime_finalized']) is bool, 'runtime finalization flags')
    h = snapshot['history']
    check(h['format'] == 'pgc-history-v1', 'history schema')
    records = h['records']
    groups = ('total',) + HISTORY_CATEGORIES
    for group in groups:
        for metric in HISTORY_METRICS:
            u64(records[group][metric], f'history {group}/{metric}')
        check(records[group]['payload_bytes'] + 44 * records[group]['records'] == records[group]['record_bytes'], 'history record framing')
    for metric in HISTORY_METRICS:
        check(sum(records[g][metric] for g in HISTORY_CATEGORIES) == records['total'][metric],
              f'history category partition {metric}')
    for key in ('publication_entries', 'publication_entries_without_validated_image', 'historical_missing_dependency_refs', 'unique_resident_published_manifests'):
        u64(h[key], f'history {key}')
    physical = h['physical']
    u64(physical['extents_with_unknown_residual'], 'history unknown residual extents')
    for key in ('extent_tail_bytes', 'extent_header_bytes', 'residual_or_padding_unknown_bytes'):
        u64(physical[key], f'history physical {key}')
    check(physical['extent_tail_bytes'] == physical['extent_header_bytes'] +
          records['total']['record_bytes'] + physical['residual_or_padding_unknown_bytes'],
          'history extent partition')
    check(physical['extent_tail_bytes'] == snapshot['physical']['pgc_data_extent_tail_bytes'],
          'history/native extent tail mismatch')
    cp = snapshot['checkpoint']
    if cp is not None:
        check(type(cp['final_union_sealed']) is bool, 'checkpoint final union flag')
        pending_id, cursor = cp['next_pending_id'], cp['next_pending_cursor']
        check((pending_id is None) == (cursor is None), 'pending cursor presence')
        if cursor is not None:
            check(u64(cursor['object_id'], 'pending object ID') == u64(pending_id, 'next pending ID'), 'pending cursor object identity')
            u64(cursor['cursor'], 'pending cursor')
    check(h['selected_manifest_ref'] == (cp['manifest_ref'] if cp else None), 'history selected manifest mismatch')
    check((records['selected_closure']['records'] > 0) == (cp is not None), 'history selected closure presence')
    check(h['unique_resident_published_manifests'] + h['publication_entries_without_validated_image'] <= h['publication_entries'], 'history publication accounting')
    return h


def audit_reads(row):
    m = row['recovery_measurement']
    check(m['valid'] is True, 'invalid recovery measurement')
    audit_native_coverage(m['native_coverage'])
    for field in READ_FIELDS:
        u64(m[field], field)
    check(m['gc_record_reads'] == m['unique_gc_records'] + m['repeated_gc_record_reads'],
          'recovery read count partition')
    check(m['gc_record_bytes'] == m['unique_gc_record_bytes'] + m['repeated_gc_record_bytes'],
          'recovery read byte partition')
    native = m['native']
    for field in NATIVE_FIELDS:
        u64(native[field], f'native {field}')
    visits = native['ordinary_entry_visits'] + native['cursor_entry_visits'] + native['addressed_entry_visits']
    u64(visits, 'native retrieved entry sum')
    check(visits == native['unique_physical_entries'] + native['repeated_physical_entry_visits'],
          'native physical entry partition')
    check(native['entry_crc_validations'] <= visits, 'native CRC coverage balance')
    check(native['hydration_successes'] <= native['hydration_attempts'], 'native hydration balance')
    check(native['nonobject_reduction_successes'] <= native['nonobject_reduction_visits'], 'native nonobject reduction balance')
    check(native['nonobject_materialization_successes'] <= native['nonobject_materialization_attempts'], 'native nonobject materialization balance')
    check(native['winner_reduction_successes'] <= native['winner_reduction_attempts'], 'native winner reduction balance')
    check(native['materialization_successes'] <= native['materialization_attempts'], 'native materialization balance')
    check(native['ordinary_examined_entry_visits'] <= native['ordinary_entry_visits'], 'native examined entry balance')
    check(native['cursor_application_commit_visits'] <= native['cursor_commit_visits'], 'native cursor commit balance')
    return m


def scenario_measurements(rows):
    histories = []
    protections = []
    checkpoints = []
    for row in rows:
        for snap in (row.get('before'), row.get('progress', {}).get('before'),
                     row.get('progress', {}).get('after'), row.get('snapshot')):
            if snap is not None:
                histories.append(audit_history(snap))
                protections.append(snap['protection'])
                if snap['checkpoint']:
                    checkpoints.append(snap['checkpoint'])
    reads = {}
    for kind in ('cold_open', 'recovery_interruption'):
        samples = [audit_reads(r) for r in rows if r['record'] == kind]
        reads[kind] = {'opens': len(samples), **{k: sum(m[k] for m in samples) for k in READ_FIELDS},
                       'native': {k: sum(m['native'][k] for m in samples) for k in NATIVE_FIELDS}}
    return {
        'historical_missing_dependency_refs_peak': max(h['historical_missing_dependency_refs'] for h in histories),
        'publication_entries_without_validated_image_peak': max(h['publication_entries_without_validated_image'] for h in histories),
        'sampled_peak_exact_history': {
            g: {k: max(h['records'][g][k] for h in histories) for k in HISTORY_METRICS}
            for g in ('total',) + HISTORY_CATEGORIES},
        'sampled_peak_history_physical': {
            k: max(h['physical'][k] for h in histories)
            for k in ('extent_tail_bytes', 'extent_header_bytes', 'residual_or_padding_unknown_bytes')},
        'recovery_read_sums': reads,
        'native_coverage': NATIVE_COVERAGE,
        'protection_scope': PROTECTION_SCOPE,
        'sampled_peak_protection': {k: max(p['totals'][k] for p in protections) for k in PROTECTION_FIELDS},
        'protection_exact': False,
        'pgc_dependency_closure_samples': [p['pgc_dependency_closure'] for p in protections],
        'graph_cursor_progress': [{**{k: c[k] for k in
            ('epoch', 'sequence', 'phase', 'work', 'root_cursor', 'pending', 'discovered')},
            'next_pending_cursor': c['next_pending_cursor']}
            for c in checkpoints],
    }


def audit(path, require_cuts=False):
    rows = load(path)
    check(bool(rows), 'empty ledger')
    run = rows[0]
    check(run['record'] == 'run' and run['format'] == 'transaction-gc-interruption-v4', 'wrong schema')
    check(rows[-1] == {'record': 'complete', 'format': run['format']}, 'missing terminal completion')
    audit_native_coverage(run['native_coverage'])
    batch_enabled = run.get('mark_batch_cut', False)
    cases, restarts, reuse = run['cases'], run['restarts'], run['reuse_rounds']
    interleaving = run['mvcc_interleaving']
    phase_cuts = audit_phase_settings(run)
    check(type(interleaving) is bool, 'invalid MVCC interleaving setting')
    check(u64(run['history_every_batches'], 'history_every_batches') > 0, 'invalid history sampling interval')
    u64(run['churn_rounds'], 'churn_rounds')
    check(1 <= run['churn_rounds'] <= 10000, 'invalid churn rounds')
    check(not interleaving or run['transaction_mvcc'] is True, 'interleaving requires MVCC')
    recovery = run['recovery_interruption'].startswith('requested:')
    if require_cuts:
        check(batch_enabled is True and recovery and type(restarts) is int and restarts > 0, 'both marking-batch and recovery cuts are required')
    check(cases and len(cases) == len(set(cases)) and set(cases) <= {'chain', 'shared-cycle', 'largearray'}, 'invalid case selection')
    u64(restarts, 'restarts')
    check(u64(run['min_work_per_exit'], 'min_work_per_exit') > 0, 'invalid min_work_per_exit')
    check(run['gc_budget'] in ('stress', 'normal'), 'invalid gc_budget')
    expected_gc = {'slice_bytes': 256, 'slice_work': 1, 'slices_per_batch': 8, 'metadata_work': 8, 'max_slices': 1} if run['gc_budget'] == 'stress' else {'slice_bytes': 65536, 'slice_work': 1024, 'slices_per_batch': 8, 'metadata_work': 16384, 'max_slices': 1}
    check(run['gc'] == expected_gc and all(type(v) is int for v in run['gc'].values()), 'GC budget mismatch')
    check(u64(reuse, 'reuse_rounds') > 0 and u64(run['nodes'], 'nodes') >= 2, 'invalid run settings')
    check(sum(r['record'] == 'run' for r in rows) == 1, 'multiple run headers')
    check(sum(r['record'] == 'complete' and 'label' not in r for r in rows) == 1, 'multiple terminal completions')
    allowed_records = {'run', 'seed', 'cold_open', 'gc_progress', 'complete', 'final_reopen', 'primary_complete', 'scenario_complete', 'mark_exit', 'phase_exit', 'batch_cut', 'pending_publication_exit', 'recovery_interruption', 'comparison', 'application_churn'}
    for row in rows:
        check(row['record'] in allowed_records, 'unexpected record type')
        if row['record'] in ('cold_open', 'recovery_interruption'):
            audit_reads(row)
        if row['record'] == 'phase_exit':
            check('label' in row, 'phase exit missing label')
        if row['record'] in ('mark_exit', 'phase_exit', 'complete') and 'label' in row:
            audit_trace(row['progress']['trace'])
            audit_retirement(row['progress']['retirement_measurement'])
            if row['record'] == 'phase_exit':
                audit_phase_exit(row, interleaving and 'sealed' in phase_cuts)
        elif row['record'] == 'batch_cut':
            audit_trace(row['trace'])
            audit_retirement(row['retirement_measurement'])
        elif 'trace' in row.get('progress', {}):
            audit_trace(row['progress']['trace'])
        if 'label' in row:
            check(row['label']['case'] in cases and row['label']['arm'] in ('uninterrupted', 'interrupted'), 'unexpected case/arm')
        for snap in [x for x in (row.get('snapshot'), row.get('before'), row.get('progress', {}).get('before'), row.get('progress', {}).get('after')) if x is not None]:
            audit_history(snap)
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
            child_records = {'seed', 'mark_exit', 'phase_exit', 'batch_cut', 'complete', 'final_reopen', 'pending_publication_exit', 'recovery_interruption'}
            child_terminals = [r for r in rr if r['record'] in child_records]
            expected_schedule = [('seed', 0)]
            if arm == 'interrupted':
                for i in range(restarts):
                    expected_schedule.append(('mark_exit', i))
                    if batch_enabled:
                        expected_schedule.append(('batch_cut', i))
            if arm == 'interrupted':
                expected_schedule += [('phase_' + phase, i) for i, phase in enumerate(phase_cuts)]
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
            initial_roots = set(expected_roots)
            churn = get('application_churn')
            check(len(churn) == (run['churn_rounds'] if interleaving else 0), f'{case}/{arm}: churn count')
            extras = []
            for i, r in enumerate(churn, 1):
                check(r['round'] == i and r['committed_transactions'] == 1 and r['aborted_attempts'] == 1, f'{case}/{arm}: churn schedule')
                u64(r['new_object_id'], 'churn object ID')
                check(r['new_object_id'] not in oracle['nodes'] + [oracle['array']] + extras, f'{case}/{arm}: reused churn identity')
                extras.append(r['new_object_id'])
                check(r['latest_head_value'] == 1000000 + i, f'{case}/{arm}: latest head value')
            def roots_at(row):
                prior = [c for c in churn if rr.index(c) < rr.index(row)]
                return initial_roots | ({prior[-1]['new_object_id']} if prior else set())
            def roots_before_drive(row):
                same_child = [c for c in churn if c['label'] == row['label']]
                return roots_at(same_child[0]) if same_child else roots_at(row)
            for r in rr:
                if 'validation' not in r:
                    continue
                prior = [c for c in churn if rr.index(c) <= rr.index(r)]
                ids = [c['new_object_id'] for c in prior]
                v = r['validation']
                check(v['extras'] == ids and v['extra_count'] == len(ids), f'{case}/{arm}: latest allocation oracle')
                check(v['head_value'] == (1000000 + len(ids) if ids else run['nodes'] + 9999), f'{case}/{arm}: latest value oracle')
                check(v['array_slot_zero_moved'] is bool(ids), f'{case}/{arm}: latest array oracle')
            for r in churn:
                before_churn, after_churn = r['before'], r['snapshot']
                check(before_churn['checkpoint']['phase'] == 'Marking', f'{case}/{arm}: churn outside marking')
                check(before_churn['checkpoint']['captured_root_count'] == 3 and set(before_churn['checkpoint']['captured_root_ids']) == initial_roots, f'{case}/{arm}: churn captured roots')
                check(before_churn['checkpoint'] == after_churn['checkpoint'], f'{case}/{arm}: churn changed E checkpoint')
                check(set(before_churn['persistent_root_object_ids']) == roots_at(r), f'{case}/{arm}: pre-churn roots')
                check(set(after_churn['persistent_root_object_ids']) == initial_roots | {r['new_object_id']}, f'{case}/{arm}: post-churn roots')
                check(r['oracle']['extras'] == [c['new_object_id'] for c in churn[:r['round']]], f'{case}/{arm}: churn oracle IDs')
                check(r['oracle']['head_value'] == r['latest_head_value'], f'{case}/{arm}: churn oracle value')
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
                check(u64(a['work'], 'checkpoint work') - (u64(b['work'], 'checkpoint work') if b else 0) >= run['min_work_per_exit'], f'{case}/{arm}: exit before min_work_per_exit')
                check(a['sequence'] - (b['sequence'] if b else 0) == total['durable_batches'], f'{case}/{arm}: sequence/batch mismatch')
                check(total['control_retired_bytes'] == 0, f'{case}/{arm}: postmark retirement during marking')
                if epoch is None:
                    epoch = a['epoch']
                check(a['epoch'] == epoch, f'{case}/{arm}: interrupted cycle epoch changed')
                for c in churn:
                    if c['label'] == r['label']:
                        check(c['snapshot']['checkpoint']['epoch'] == epoch, f'{case}/{arm}: churn left retained E')
                if interleaving:
                    prior_churn = [c for c in churn if rr.index(c) < rr.index(r) and c['label'] != r['label']]
                    child_churn = [c for c in churn if c['label'] == r['label']]
                    check(len(child_churn) == int(len(prior_churn) < run['churn_rounds']), f'{case}/{arm}: missing interleaving after cold recovery')
                if previous:
                    for k in ('epoch', 'sequence', 'work', 'root_cursor', 'pending', 'discovered', 'birth_frontier', 'generation', 'publication_cut', 'captured_root_ids', 'next_pending_id', 'next_pending_cursor', 'final_union_sealed'):
                        check(b[k] == previous[k], f'{case}/{arm}: cold restart changed committed {k}')
                for snap in (before, after):
                    check(set(snap['persistent_root_object_ids']) == (roots_before_drive(r) if snap is before else roots_at(r)), f'{case}/{arm}: root IDs')
                    cp = snap['checkpoint']
                    if cp:
                        check(cp['captured_root_count'] == 3 and set(cp['captured_root_ids']) == initial_roots, f'{case}/{arm}: captured roots')
                        check(cp['birth_frontier'] > max(oracle['nodes'] + [oracle['array']]), f'{case}/{arm}: birth frontier')
                if b and b['next_pending_cursor'] and a['next_pending_cursor']:
                    bc, ac = b['next_pending_cursor'], a['next_pending_cursor']
                    if tuple(b[k] for k in VIEW_FIELDS) == tuple(a[k] for k in VIEW_FIELDS) and bc['object_id'] == ac['object_id']:
                        check(ac['cursor'] >= bc['cursor'], f'{case}/{arm}: pending cursor regression')
                cuts.append({'next_pending_cursor': a['next_pending_cursor'], 'restart': r['label']['restart'], 'epoch': a['epoch'], 'phase': a['phase'], 'sequence': a['sequence'], 'sequence_delta': total['durable_batches'], 'work': a['work'], 'work_delta': a['work'] - (b['work'] if b else 0), 'pending': a['pending'], 'metadata_bytes': total['durable_metadata_bytes'], 'pgc_log_entries': after['physical']['pgc_log_entries'], 'occupied_payload_blocks': after['physical']['occupied_payload_blocks']})
                previous = a
            batches = get('batch_cut')
            expected_batches = expected_exits if batch_enabled else 0
            check(len(batches) == expected_batches, f'{case}/{arm}: batch-cut exit count')
            batch_details = []
            for r in batches:
                failed_images = audit_failed_attempt_images(r)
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
                batch_details.append({'failed_attempt_images': failed_images, 'restart': restart, 'sequence': after['checkpoint']['sequence'], 'work': after['checkpoint']['work'], 'successful_calls': r['successful_call_totals']['calls'], 'known_metadata_bytes': r['successful_call_totals']['durable_metadata_bytes'], 'failed_gc_api_ns': r['failed_call']['gc_api_ns'], 'before_physical': before['physical'], 'after_physical': after['physical']})
            phases = get('phase_exit')
            check([r['progress']['cut_phase'] for r in phases] == (phase_cuts if arm == 'interrupted' else []), f'{case}/{arm}: phase exit targets')
            phase_details = [audit_phase_exit(r, interleaving and 'sealed' in phase_cuts) for r in phases]
            cold = get('cold_open')
            expected_cold = reuse + 5 + (restarts + expected_batches + len(phases) + (2 if recovery else 0) if arm == 'interrupted' else 0)
            check(len(cold) == expected_cold, f'{case}/{arm}: cold opens {len(cold)} != {expected_cold}')
            for r in cold:
                check(set(r['snapshot']['persistent_root_object_ids']) == roots_at(r), f'{case}/{arm}: cold root IDs')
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
            terminal = [r for r in primary_rows if r['record'] in TERMINAL_RECORDS]
            check(len([r for r in terminal if r['record'] == 'complete']) == 1, f'{case}/{arm}: primary completion')
            trace = primary_trace(terminal)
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
                for key in ('exact_live_checkpoint_bytes', 'retained_obsolete_gc_bytes', 'staged_or_abandoned_page_bytes', 'total_native_application_replay_entries'):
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
            total_retired = sum((r['successful_call_totals'] if r['record'] == 'batch_cut' else r['progress']['totals'])['control_retired_bytes'] for r in rr if r['record'] in TERMINAL_RECORDS)
            results.append({'case': case, 'arm': arm, 'mark_exits': len(marks), 'batch_cuts': len(batches), 'batch_attempts': batch_details, 'phase_exits': phase_details, 'recovery_cuts': len(rc), 'cold_opens': len(cold), 'final_reopens': 4, 'validation_records': len(checks), 'all_values_aliases_roots': True, 'marking_cuts': cuts, 'primary': primary['summary'], 'primary_trace': trace, 'primary_cut_progress': primary_cut_progress(trace, marks), 'primary_retirement': terminal_retirement(terminal), 'all_cycles_retirement': terminal_retirement([r for r in rr if r['record'] in TERMINAL_RECORDS]), 'primary_wall_ns': primary['wall_ns'], 'all_cycles_control_retired_bytes': total_retired, 'generation_reuse': gr, 'measurements': scenario_measurements(rr), 'application_churn_rounds': len(churn), 'final_physical': get('final_reopen')[-1]['snapshot']['physical']})
        comparison, = [r for r in rows if r['record'] == 'comparison' and r['case'] == case]
        check(len(comparison['arms']) == 2, f'{case}: incomplete comparison')
        for arm_record in comparison['arms']:
            matching = [r for r in rows if r['record'] == 'primary_complete' and r['label'] == arm_record['label']]
            check(matching == [arm_record], f'{case}: comparison differs from primary')
    check(len([r for r in rows if r['record'] == 'scenario_complete']) == 2 * len(cases), 'scenario count')
    return {'audit': 'PASS', 'format': run['format'], 'qualification': 'V4_ledger_audit', 'ledger': str(path.resolve()), 'rows': len(rows), 'settings': {**{k: run[k] for k in ('nodes', 'array_len', 'restarts', 'reuse_rounds', 'log_blocks', 'transaction_mvcc', 'runner_provenance', 'mvcc_interleaving', 'churn_rounds', 'history_every_batches', 'min_work_per_exit', 'gc_budget', 'native_coverage')}, 'mark_batch_cut': batch_enabled, 'phase_cuts': phase_cuts}, 'record_counts': dict(collections.Counter(r['record'] for r in rows)), 'arms': results, 'limits': ['Read-only ledger audit: process exit status remains evidenced by successful parent driver completion, not independently observed here.', 'Oracle success is asserted by executed children; raw object payloads are not stored in JSONL for independent re-execution.', 'Recovery cut is mapping-I/O error return from open followed by process exit; not a mid-syscall kill.', 'History partitions describe observed retained records; unreferenced images alone do not establish failed attempts or reclaimability. GC record uniqueness uses full references within each open. Native entry visits are observed recovery operations, not distinct application transactions or total replay CPU. Primary trace unions use full immutable view identity across disjoint terminal child scopes; repeated work counts accepted logical ordinals only. Callback errors, yielding callbacks and partial decoder CPU are excluded. Failed-batch overlaps identify accepted work revisited after an unchanged selected checkpoint, not native CPU or wasted bytes. Physical and history peaks remain sample maxima.', 'Process-cold opens allow a warm OS page cache; occupancy is sampled, not an internal instantaneous peak.']}


def markdown(result):
    s = result['settings']
    out = [f"Audit PASS ({result['qualification']}): {result['rows']} rows; N={s['nodes']}, array slots={s['array_len']}, restarts={s['restarts']}, reuse rounds={s['reuse_rounds']}.", '', '| Case / arm | Mark / batch / phase / recovery exits | Cold opens | Primary calls / batches | Metadata bytes | Peak occupied / PGC entries | Reused block keys |', '| --- | ---: | ---: | ---: | ---: | ---: | ---: |']
    for a in result['arms']:
        p, t = a['primary'], a['primary']['totals']
        out.append(f"| {a['case']} / {a['arm']} | {a['mark_exits']} / {a['batch_cuts']} / {len(a['phase_exits'])} / {a['recovery_cuts']} | {a['cold_opens']} | {t['calls']} / {t['durable_batches']} | {t['durable_metadata_bytes']} | {p['sampled_peak_occupied_payload_blocks']} / {p['sampled_peak_pgc_log_entries']} | {a['generation_reuse']['distinct_reused_block_keys']} |")
    out += ['', '| Case / arm | Peak history records / record bytes / payload bytes | Successful open reads / repeated reads / bytes / repeated bytes | Injected failed opens / reads / repeated reads |', '| --- | ---: | ---: | ---: |']
    for a in result['arms']:
        m = a['measurements']
        h = m['sampled_peak_exact_history']['total']
        c, f = (m['recovery_read_sums'][k] for k in ('cold_open', 'recovery_interruption'))
        out.append(f"| {a['case']} / {a['arm']} | {h['records']} / {h['record_bytes']} / {h['payload_bytes']} | {c['gc_record_reads']} / {c['repeated_gc_record_reads']} / {c['gc_record_bytes']} / {c['repeated_gc_record_bytes']} | {f['opens']} / {f['gc_record_reads']} / {f['repeated_gc_record_reads']} |")
    out += ['', '| Case / arm | Accepted logical work | Unique / repeated work | Failed-batch accepted / revisited later |', '| --- | ---: | ---: | ---: |']
    for a in result['arms']:
        t = a['primary_trace']
        out.append(f"| {a['case']} / {a['arm']} | {t['total_work']} | {t['unique_logical_work']} / {t['repeated_logical_work']} | {t['failed_batch_accepted_work']} / {t['discarded_work_revisited_later']} |")
    out += ['', 'Trace totals add disjoint terminal child samples only. Unique work unions half-open ordinals by full immutable view across primary processes; discarded overlap counts unique failed-batch ordinals accepted again in later successful drives. These measure accepted logical callbacks, excluding errors, yields and decoder CPU.', '']
    out += ['', '| Case / arm | Open native retrieved / unique / repeated entries | Peak directly protected / obsolete protected / unknown / reclaimable record bytes | Peak reclaimable extent bytes |', '| --- | ---: | ---: | ---: |']
    for a in result['arms']:
        m = a['measurements']
        n = m['recovery_read_sums']['cold_open']['native']
        visits = n['ordinary_entry_visits'] + n['cursor_entry_visits'] + n['addressed_entry_visits']
        p = m['sampled_peak_protection']
        out.append(f"| {a['case']} / {a['arm']} | {visits} / {n['unique_physical_entries']} / {n['repeated_physical_entry_visits']} | {p['directly_protected_record_bytes']} / {p['obsolete_but_protected_record_bytes']} / {p['unknown_record_bytes']} / {p['reclaimable_record_bytes']} | {p['reclaimable_extent_bytes']} |")
    out += ['', 'Native entry counts cover labeled retrieval sources in explicit observation contexts; uniqueness is within each open, then summed. Failed-open counters remain separate in JSON. Protection peaks are independent sample maxima over active/sealed payload extents; reason totals overlap. Current means resident winner. Conservative dependency/control/recovery/reader coverage keeps protection exact=false.', '']
    out += ['', '| Case / arm | Primary retirement event visits | Unique proven-obsolete record bytes | Unique actual retired extent bytes / extents |', '| --- | ---: | ---: | ---: |']
    for a in result['arms']:
        r = a['primary_retirement']
        out.append(f"| {a['case']} / {a['arm']} | {r['event_visits']} | {r['unique_proven_obsolete_record_bytes']} | {r['retired_extent_bytes']} / {r['retired_extents']} |")
    for a in result['arms']:
        c = a['primary_cut_progress']
        if c is not None:
            out.append(f"{a['case']} / {a['arm']}: latest marking cut reached {c['max_cut_fraction']:.2%} of {c['unique_view_work']} observed unique logical work units in one immutable view.")
    out += ['', 'Operational retirement events cover terminal drive scopes only. Predicate probes may repeat and do not partition storage. Only decision=retired counts actual retired extents; intermediate backend_retired and backend_error_uncertain do not. Physical identity includes incarnation and generation. Primary and all-cycle extracts are separate in JSON.', '']
    out += ['', 'Exact history category peaks, all recovery counter sums, and sampled graph/root cursor progress are archived in JSON. Each metric peak is independent; category peaks need not occur at the same sample. Repeated reads are calculated within each open and then summed.', '']
    out += ['', 'Every configured marking exit has committed batch/sequence growth, committed work growth meeting MIN_WORK_PER_EXIT, phase Marking and pending work; RESTARTS=0 has no marking cuts. Committed checkpoints match across cold restarts; all logged value/identity/alias/root checks pass. Four final cold reopens per arm check the exact live set and guest equality.', '', 'Primary timing and metadata totals exclude subsequent reuse cycles and the ancillary recovery-cut fixture. Cold-open counts in the table cover the entire arm. Metadata bytes are known successful-call public append payload counters, not occupied bytes; failed-call metadata bytes remain unknown. Occupancy columns are sampled native payload blocks / raw PGC log entries.', '']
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
        return last.get('record') == 'complete' and last.get('format') == 'transaction-gc-interruption-v4'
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
