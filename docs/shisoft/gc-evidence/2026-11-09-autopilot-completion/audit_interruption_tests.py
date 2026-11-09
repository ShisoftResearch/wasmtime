#!/usr/bin/env python3
"""Negative controls on a real, complete v4 ledger (never synthesize a PASS).

Run: python audit_interruption_tests.py /path/to/fresh-v4.jsonl
The source must pass before any mutation is tested; source bytes are unchanged.
"""
import copy
import json
import pathlib
import sys
import tempfile
import unittest

import audit_interruption as auditor

LEDGER = None


class IntervalArithmetic(unittest.TestCase):
    # These exercise accounting only; they cannot produce an accepted ledger.
    def test_union_and_overlap(self):
        ranges = [(9, 12), (1, 4), (3, 7), (7, 8), (1, 4)]
        self.assertEqual(auditor.interval_union(ranges), [(1, 8), (9, 12)])
        self.assertEqual(auditor.interval_size(ranges), 10)
        self.assertEqual(auditor.interval_overlap(ranges, [(0, 2), (6, 10)]), 4)

    def test_large_ordinals_without_expansion(self):
        self.assertEqual(auditor.interval_size([(0, 2**64 - 1)]), 2**64 - 1)

    def test_invalid_bounds(self):
        for ranges in ([(1, 1)], [(2, 1)], [(False, 2)], [(-1, 2)], [(0, 2**64)]):
            with self.subTest(ranges=ranges), self.assertRaises(AssertionError):
                auditor.interval_union(ranges)


class TraceAccounting(unittest.TestCase):
    def sample(self, start, end, epoch=1, repeated=0):
        work = end - start + repeated
        return {'format': 'gc-trace-work-v1', 'callbacks': 1,
                'total_work': work, 'root_work': 0, 'object_work': work,
                'bytes': work * 8, 'distinct_ordinal_work': end - start,
                'repeated_ordinal_work': repeated, 'valid': True,
                'views': [{'view': dict(zip(auditor.VIEW_FIELDS, (epoch, 2, 3, 4))),
                           'spans': [{'start': start, 'end': end}]}]}

    def test_restart_union_and_discarded_overlap(self):
        rows = [{'record': 'mark_exit', 'progress': {'trace': self.sample(0, 4)}},
                {'record': 'batch_cut', 'trace': self.sample(4, 8)},
                {'record': 'complete', 'progress': {'trace': self.sample(4, 10, repeated=2)}}]
        result = auditor.primary_trace(rows)
        self.assertEqual(result['total_work'], 16)
        self.assertEqual(result['unique_logical_work'], 10)
        self.assertEqual(result['repeated_logical_work'], 6)
        self.assertEqual(result['within_child_repeated_work'], 2)
        self.assertEqual(result['cross_child_repeated_work'], 4)
        self.assertEqual(result['discarded_work_revisited_later'], 4)

    def test_different_views_do_not_repeat(self):
        rows = [{'record': 'complete', 'progress': {'trace': self.sample(0, 4, epoch=e)}}
                for e in (1, 2)]
        self.assertEqual(auditor.primary_trace(rows)['repeated_logical_work'], 0)

    def test_discarded_ranges_union_and_future_only(self):
        rows = [{'record': 'mark_exit', 'progress': {'trace': self.sample(0, 4)}},
                {'record': 'batch_cut', 'trace': self.sample(0, 8)},
                {'record': 'batch_cut', 'trace': self.sample(4, 8)},
                {'record': 'complete', 'progress': {'trace': self.sample(4, 6)}}]
        result = auditor.primary_trace(rows)
        self.assertEqual(result['failed_batch_unique_logical_work'], 8)
        self.assertEqual(result['discarded_work_revisited_later'], 2)

    def test_cut_fraction_uses_observed_unique_work(self):
        trace = auditor.primary_trace([{'record': 'complete', 'progress': {'trace': self.sample(0, 10, repeated=4)}}])
        cp = {**trace['views'][0]['view'], 'work': 8,
              'next_pending_cursor': {'object_id': 99, 'cursor': 2048}}
        marks = [{'label': {'restart': 0}, 'progress': {'after': {'checkpoint': cp}}}]
        summary = auditor.primary_cut_progress(trace, marks)
        self.assertEqual(summary['unique_view_work'], 10)
        self.assertEqual(summary['max_cut_fraction'], 0.8)
        self.assertEqual(summary['cuts'][0]['next_pending_cursor']['cursor'], 2048)
        cp['work'] = 11
        with self.assertRaisesRegex(AssertionError, 'exceeds observed'):
            auditor.primary_cut_progress(trace, marks)

    def test_cut_fraction_requires_full_single_view(self):
        sample = self.sample(2, 10)
        trace = auditor.primary_trace([{'record': 'complete', 'progress': {'trace': sample}}])
        cp = {**trace['views'][0]['view'], 'work': 8, 'next_pending_cursor': None}
        marks = [{'label': {'restart': 0}, 'progress': {'after': {'checkpoint': cp}}}]
        self.assertIsNone(auditor.primary_cut_progress(trace, marks))
        trace = auditor.primary_trace([{'record': 'complete', 'progress': {'trace': self.sample(0, 10, epoch=e)}} for e in (1, 2)])
        self.assertIsNone(auditor.primary_cut_progress(trace, marks))



class RetirementAccounting(unittest.TestCase):
    # Operational-event arithmetic only; these are never synthetic ledgers.
    def event(self, decision, generation=1, offset=None, record_bytes=0):
        return {'path': 'whole_dead', 'decision': decision, 'key': [1, 2, 0, 5, generation],
                'span_blocks': 1, 'extent_bytes': 512 * 1024,
                'offset': offset, 'record_bytes': record_bytes}

    def test_repeated_probes_and_reuse(self):
        probe = self.event('proven_obsolete_record', offset=32, record_bytes=64)
        events = [probe, copy.deepcopy(probe), self.event('backend_retired'), self.event('retired'),
                  self.event('backend_retired'), self.event('retired'),
                  self.event('backend_retired', generation=2), self.event('retired', generation=2)]
        totals = auditor.retirement_event_totals(events)
        self.assertEqual(totals['event_visits'], 8)
        self.assertEqual(totals['by_decision']['proven_obsolete_record']['record_probe_bytes'], 128)
        self.assertEqual(totals['unique_proven_obsolete_records'], 1)
        self.assertEqual(totals['unique_proven_obsolete_record_bytes'], 64)
        self.assertEqual(totals['retired_extents'], 2)
        self.assertEqual(totals['retired_extent_bytes'], 2 * 512 * 1024)

    def test_uncertain_and_intermediate_outcomes_are_not_retired(self):
        events = [self.event('backend_retired'), self.event('backend_error_uncertain')]
        self.assertEqual(auditor.retirement_event_totals(events)['retired_extent_bytes'], 0)
        with self.assertRaisesRegex(AssertionError, 'successful backend outcome'):
            auditor.retirement_event_totals(events + [self.event('retired')])
        with self.assertRaisesRegex(AssertionError, 'path/decision contract'):
            auditor.retirement_event_totals([self.event('error_asretired')])

    def test_physical_aliases_and_span(self):
        events = [self.event('proven_obsolete_record', offset=32, record_bytes=64),
                  self.event('proven_obsolete_record', offset=64, record_bytes=64)]
        with self.assertRaisesRegex(AssertionError, 'obsolete record alias'):
            auditor.retirement_event_totals(events)
        event = self.event('backend_refused')
        event['extent_bytes'] += 1
        with self.assertRaisesRegex(AssertionError, 'extent span'):
            auditor.retirement_event_totals([event])


class PhaseSettings(unittest.TestCase):
    def test_order_and_mvcc(self):
        self.assertEqual(auditor.audit_phase_settings({'phase_cuts': [], 'mvcc_interleaving': False}), [])
        self.assertEqual(auditor.audit_phase_settings({'phase_cuts': ['relocated', 'retired'],
                                                      'mvcc_interleaving': False}), ['relocated', 'retired'])
        for phases in (['sealed', 'closing'], ['closing', 'closing'], ['unknown']):
            with self.subTest(phases=phases), self.assertRaises(AssertionError):
                auditor.audit_phase_settings({'phase_cuts': phases, 'mvcc_interleaving': True})
        with self.assertRaisesRegex(AssertionError, 'require MVCC'):
            auditor.audit_phase_settings({'phase_cuts': ['sealed'], 'mvcc_interleaving': False})
        with self.assertRaises(KeyError):
            auditor.audit_phase_settings({'mvcc_interleaving': False})


class CompleteLedgerTampering(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if LEDGER is None:
            raise unittest.SkipTest('supply an actual complete v4 ledger as the script argument')
        cls.path = LEDGER
        cls.accepted = auditor.audit(cls.path)
        cls.rows = auditor.load(cls.path)

    def reject(self, mutate, message=None):
        rows = copy.deepcopy(self.rows)
        mutate(rows)
        with tempfile.TemporaryDirectory(prefix='gc-audit-negative-') as directory:
            path = pathlib.Path(directory) / 'tampered.jsonl'
            path.write_text(''.join(json.dumps(row) + '\n' for row in rows))
            with self.assertRaises((AssertionError, KeyError, TypeError, ValueError)) as caught:
                auditor.audit(path)
            if message:
                self.assertIn(message, str(caught.exception))

    def test_completion(self):
        self.reject(lambda rows: rows.pop(), 'missing terminal completion')

    def test_v4_only(self):
        self.reject(lambda rows: rows[0].update(format='transaction-gc-interruption-v3'), 'wrong schema')

    def test_history_partitions_and_framing(self):
        for metric in auditor.HISTORY_METRICS:
            with self.subTest(metric=metric):
                def mutate(rows):
                    h = next(r['snapshot']['history'] for r in rows if 'snapshot' in r)
                    h['records']['total'][metric] += 1
                self.reject(mutate, 'history')

    def test_extent_partition(self):
        def mutate(rows):
            h = next(r['snapshot']['history'] for r in rows if 'snapshot' in r)
            h['physical']['residual_or_padding_unknown_bytes'] += 1
        self.reject(mutate, 'history extent partition')

    def test_observer_validity(self):
        for kind in ('cold_open', 'recovery_interruption'):
            if not any(r['record'] == kind for r in self.rows):
                continue
            with self.subTest(kind=kind):
                self.reject(lambda rows: next(r for r in rows if r['record'] == kind)['recovery_measurement'].update(valid=False), 'invalid recovery measurement')

    def test_read_partitions(self):
        for field in ('gc_record_reads', 'gc_record_bytes', 'repeated_gc_record_reads', 'repeated_gc_record_bytes'):
            with self.subTest(field=field):
                def mutate(rows):
                    m = next(r['recovery_measurement'] for r in rows if r['record'] == 'cold_open')
                    m[field] += 1
                self.reject(mutate, 'partition')

    def test_all_read_fields_are_u64(self):
        for field in auditor.READ_FIELDS:
            for bad in (-1, True, 2**64):
                with self.subTest(field=field, bad=bad):
                    self.reject(lambda rows: next(r['recovery_measurement'] for r in rows if r['record'] == 'cold_open').update({field: bad}), 'invalid u64')

    def test_child_schedule(self):
        self.reject(lambda rows: rows.remove(next(r for r in rows if r['record'] == 'final_reopen')), 'serial child schedule')

    def test_oracle(self):
        self.reject(lambda rows: next(r['validation'] for r in rows if 'validation' in r).update(values_edges_numeric_identity_and_aliases=False), 'values/aliases')

    def test_generation_summary(self):
        def mutate(rows):
            g = next(r['generation_reuse'] for r in rows if r['record'] == 'scenario_complete')
            g['observed_generation_advances'] += 1
        self.reject(mutate, 'reuse summary mismatch')

    def test_selected_manifest(self):
        def mutate(rows):
            snap = next(r['snapshot'] for r in rows if r.get('snapshot', {}).get('checkpoint'))
            snap['history']['selected_manifest_ref'] = None
        self.reject(mutate, 'selected manifest mismatch')

    def test_final_exact_live_set(self):
        self.reject(lambda rows: next(r['validation'] for r in rows if r['record'] == 'final_reopen').update(exact_live_set=False), 'final guest/live-set check')

    def test_marking_checkpoint(self):
        if not any(r['record'] == 'mark_exit' for r in self.rows):
            self.skipTest('source ledger has no marking exits')
        def mutate(rows):
            cp = next(r['progress']['after']['checkpoint'] for r in rows if r['record'] == 'mark_exit')
            cp['pending'] = 0
        self.reject(mutate, 'completed/nonmarking cut')

    def test_late_exit_threshold(self):
        if not any(r['record'] == 'mark_exit' for r in self.rows):
            self.skipTest('source ledger has no marking exits')
        def mutate(rows):
            deltas = [r['progress']['after']['checkpoint']['work'] -
                      ((r['progress']['before']['checkpoint'] or {}).get('work', 0))
                      for r in rows if r['record'] == 'mark_exit']
            rows[0]['min_work_per_exit'] = max(deltas) + 1
        self.reject(mutate, 'exit before min_work_per_exit')

    def test_v4_settings(self):
        for key, bad in (('min_work_per_exit', 0), ('min_work_per_exit', True),
                         ('min_work_per_exit', 2**64), ('restarts', -1),
                         ('restarts', True), ('gc_budget', 'unknown')):
            with self.subTest(key=key, bad=bad):
                self.reject(lambda rows: rows[0].update({key: bad}))

    def test_native_counter_balance(self):
        for field in ('unique_physical_entries', 'repeated_physical_entry_visits',
                      'ordinary_entry_visits', 'cursor_entry_visits', 'addressed_entry_visits'):
            with self.subTest(field=field):
                def mutate(rows):
                    native = next(r['recovery_measurement']['native'] for r in rows
                                  if r['record'] == 'cold_open')
                    native[field] += 1
                self.reject(mutate, 'native physical entry partition')
        for field in auditor.NATIVE_FIELDS:
            with self.subTest(field=field):
                self.reject(lambda rows: next(r['recovery_measurement']['native']
                            for r in rows if r['record'] == 'cold_open').update({field: True}),
                            'invalid u64')

    def test_native_crc_and_hydration(self):
        def crc(rows):
            n = next(r['recovery_measurement']['native'] for r in rows
                     if r['record'] == 'cold_open')
            n['entry_crc_validations'] = n['ordinary_entry_visits'] + n['cursor_entry_visits'] + n['addressed_entry_visits'] + 1
        self.reject(crc, 'native CRC coverage balance')
        def hydration(rows):
            n = next(r['recovery_measurement']['native'] for r in rows
                     if r['record'] == 'cold_open')
            n['hydration_successes'] = n['hydration_attempts'] + 1
        self.reject(hydration, 'native hydration balance')

    @staticmethod
    def terminal_trace(rows):
        row = next(r for r in rows if r['record'] in ('mark_exit', 'complete') and 'label' in r)
        return row['progress']['trace']

    def test_native_success_and_subset_balances(self):
        for greater, limit, message in (
                ('nonobject_reduction_successes', 'nonobject_reduction_visits', 'native nonobject reduction balance'),
                ('nonobject_materialization_successes', 'nonobject_materialization_attempts', 'native nonobject materialization balance'),
                ('winner_reduction_successes', 'winner_reduction_attempts', 'native winner reduction balance'),
                ('materialization_successes', 'materialization_attempts', 'native materialization balance'),
                ('ordinary_examined_entry_visits', 'ordinary_entry_visits', 'native examined entry balance'),
                ('cursor_application_commit_visits', 'cursor_commit_visits', 'native cursor commit balance')):
            with self.subTest(field=greater):
                def mutate(rows):
                    n = next(r['recovery_measurement']['native'] for r in rows if r['record'] == 'cold_open')
                    n[greater] = n[limit] + 1
                self.reject(mutate, message)

    def test_trace_validity_and_balances(self):
        self.reject(lambda rows: self.terminal_trace(rows).update(valid=False), 'invalid trace')
        for field in ('total_work', 'root_work', 'object_work', 'distinct_ordinal_work', 'repeated_ordinal_work'):
            with self.subTest(field=field):
                def mutate(rows):
                    trace = self.terminal_trace(rows)
                    trace[field] += 1
                self.reject(mutate, 'work balance')
        for field in auditor.TRACE_FIELDS:
            with self.subTest(field=field):
                self.reject(lambda rows: self.terminal_trace(rows).update({field: True}), 'invalid u64')

    def test_trace_intervals(self):
        def span(rows):
            return next(r['progress']['trace']['views'][0]['spans'][0]
                        for r in rows if r['record'] in ('complete', 'mark_exit')
                        and 'label' in r and r['progress']['trace']['views'])
        self.reject(lambda rows: span(rows).update(end=span(rows)['start']), 'trace interval')
        def duplicate(rows):
            trace = self.terminal_trace(rows)
            trace['views'].append(copy.deepcopy(trace['views'][0]))
        self.reject(duplicate, 'trace view order/duplicate')
        def shrink(rows):
            span(rows)['end'] += 1
        self.reject(shrink, 'trace interval')

    def test_gc_budget_contract(self):
        self.reject(lambda rows: rows[0]['gc'].update(max_slices=2), 'GC budget mismatch')

    def test_pending_cursor_identity_and_presence(self):
        def checkpoint(rows):
            return next(s['checkpoint'] for r in rows
                        for s in (r.get('snapshot'), r.get('progress', {}).get('after'))
                        if s and s.get('checkpoint') and s['checkpoint']['next_pending_cursor'])
        if not any(s and s.get('checkpoint') and s['checkpoint']['next_pending_cursor']
                   for r in self.rows
                   for s in (r.get('snapshot'), r.get('progress', {}).get('after'))):
            self.skipTest('source ledger has no pending cursor samples')
        self.reject(lambda rows: checkpoint(rows)['next_pending_cursor'].update(object_id=2**64), 'invalid u64')
        self.reject(lambda rows: checkpoint(rows).update(next_pending_cursor=None), 'pending cursor presence')
        self.reject(lambda rows: checkpoint(rows)['next_pending_cursor'].update(cursor=True), 'invalid u64')

    def test_primary_trace_terminal_scope(self):
        for arm in self.accepted['arms']:
            rows = [r for r in self.rows if r.get('label', {}).get('case') == arm['case']
                    and r['label']['arm'] == arm['arm']]
            end = next(i for i, r in enumerate(rows) if r['record'] == 'primary_complete')
            terminals = [r for r in rows[:end] if r['record'] in auditor.TERMINAL_RECORDS]
            trace = arm['primary_trace']
            self.assertEqual(trace, auditor.primary_trace(terminals))
            self.assertEqual(trace['terminal_samples'], len(terminals))
            self.assertEqual(trace['total_work'], sum((r['trace'] if r['record'] == 'batch_cut'
                             else r['progress']['trace'])['total_work'] for r in terminals))

    def test_cut_progress_summary(self):
        for arm in self.accepted['arms']:
            trace, summary = arm['primary_trace'], arm['primary_cut_progress']
            marks = [r for r in self.rows if r['record'] == 'mark_exit'
                     and r['label']['case'] == arm['case'] and r['label']['arm'] == arm['arm']]
            qualified = bool(marks) and len(trace['views']) == 1
            if qualified:
                view = trace['views'][0]
                qualified = (view['spans'] == [{'start': 0, 'end': trace['unique_logical_work']}]
                             and all(all(r['progress']['after']['checkpoint'][k] == view['view'][k]
                                         for k in auditor.VIEW_FIELDS) for r in marks))
            if not qualified:
                self.assertIsNone(summary)
                continue
            self.assertEqual(summary['unique_view_work'], trace['unique_logical_work'])
            self.assertEqual(len(summary['cuts']), len(marks))
            for cut, row in zip(summary['cuts'], marks):
                cp = row['progress']['after']['checkpoint']
                self.assertEqual(cut['selected_work'], cp['work'])
                self.assertEqual(cut['fraction'], cp['work'] / trace['unique_logical_work'])
                self.assertEqual(cut['next_pending_cursor'], cp['next_pending_cursor'])
            self.assertEqual(summary['max_cut_fraction'], max(c['fraction'] for c in summary['cuts']))

    def test_native_coverage_declarations(self):
        self.reject(lambda rows: rows[0]['native_coverage'].update(status='total'), 'native replay coverage contract')
        for key, value in (('exclusions', []), ('entry_sources', []),
                           ('worker_context', 'all_threads'), ('version', True)):
            with self.subTest(key=key):
                self.reject(lambda rows: next(r['recovery_measurement']['native_coverage']
                            for r in rows if r['record'] == 'cold_open').update({key: value}),
                            'native replay coverage contract')

    @staticmethod
    def protection(rows):
        return next(r['snapshot']['protection'] for r in rows if 'snapshot' in r)

    def test_protection_coverage(self):
        self.reject(lambda rows: self.protection(rows).update(exact=True), 'protection exactness claim')
        for key in auditor.PROTECTION_SCOPE:
            with self.subTest(key=key):
                self.reject(lambda rows: self.protection(rows)['scope'].update(
                            {key: not auditor.PROTECTION_SCOPE[key]}), 'protection coverage contract')

    def test_protection_no_separate_reader_claim(self):
        def mutate(rows):
            self.protection(rows)['extents'][0]['reasons'].append('reader')
        self.reject(mutate, 'protection separate reader attribution unavailable')

    def test_protection_partitions(self):
        for key in auditor.PROTECTION_FIELDS:
            with self.subTest(key=key):
                def mutate(rows):
                    self.protection(rows)['totals'][key] += 1
                self.reject(mutate, 'protection totals/partitions mismatch')

    def test_protection_extent_identity(self):
        def mutate(rows):
            p = self.protection(rows)
            p['extents'].append(copy.deepcopy(p['extents'][0]))
        self.reject(mutate, 'protection extent identity')

    def test_protection_record_alias(self):
        def mutate(rows):
            e = next(e for r in rows if 'snapshot' in r
                     for e in r['snapshot']['protection']['extents'] if e['records'])
            e['records'].append(copy.deepcopy(e['records'][0]))
        self.reject(mutate, 'protection overlapping records')

    def test_protection_reason_totals(self):
        def mutate(rows):
            p = self.protection(rows)
            p['record_bytes_by_reason']['unknown'] = p['record_bytes_by_reason'].get('unknown', 0) + 1
        self.reject(mutate, 'protection overlapping reason totals')

    def failed_images(self, rows, require_produced=False):
        matches = [r['failed_attempt_images'] for r in rows if r['record'] == 'batch_cut'
                   and (not require_produced or r['failed_attempt_images']['produced'])]
        if not matches:
            self.skipTest('source ledger has no failed image sample' +
                          (' with produced images' if require_produced else ''))
        return matches[0]

    def test_failed_image_counters(self):
        for key in auditor.FAILED_IMAGE_FIELDS:
            with self.subTest(key=key):
                self.reject(lambda rows: self.failed_images(rows).update({key: True}), 'invalid u64')
        def produced_sum(rows):
            self.failed_images(rows)['produced_record_bytes'] += 1
        self.reject(produced_sum, 'failed image produced byte sum')
        def publication_partition(rows):
            self.failed_images(rows)['produced_publication_unknown_record_bytes'] += 1
        self.reject(publication_partition, 'failed image publication partition')

    def test_failed_image_exactness(self):
        def invert(rows):
            m = self.failed_images(rows)
            m['exact'] = not m['exact']
        self.reject(invert, 'failed image exactness gates')
        self.reject(lambda rows: self.failed_images(rows).update(isolated_append_only=False),
                    'failed image fixture not isolated append-only')
        for key in ('exact', 'inventory_complete', 'publications_complete'):
            with self.subTest(key=key):
                self.reject(lambda rows: self.failed_images(rows).update({key: 1}), 'failed image boolean')

    def test_failed_image_publication_fixture(self):
        self.reject(lambda rows: self.failed_images(rows).update(preexisting_newly_published_record_bytes=1),
                    'failed image fixture publication/disappearance')
        def disappeared(rows):
            m = self.failed_images(rows)
            m.update(disappeared_record_bytes=1, exact=False)
        self.reject(disappeared, 'failed image fixture publication/disappearance')
        def published(rows):
            m = self.failed_images(rows, require_produced=True)
            image = m['produced'][0]
            image['published'] = True
            m['produced_published_record_bytes'] += image['bytes']
            field = ('produced_unpublished_record_bytes' if m['publications_complete'] else
                     'produced_publication_unknown_record_bytes')
            m[field] -= image['bytes']
        self.reject(published, 'failed image fixture publication/disappearance')

    def test_failed_image_identity_and_ranges(self):
        def duplicate(rows):
            m = self.failed_images(rows, require_produced=True)
            m['produced'].append(copy.deepcopy(m['produced'][0]))
        self.reject(duplicate, 'failed image duplicate identity')
        def alias(rows):
            m = self.failed_images(rows, require_produced=True)
            other = copy.deepcopy(m['produced'][0])
            other['digest'] = (other['digest'] + 1) % 2**64
            m['produced'].append(other)
        self.reject(alias, 'failed image overlapping addresses')
        def bounds(rows):
            self.failed_images(rows, require_produced=True)['produced'][0]['offset'] = 2**64 - 1
        self.reject(bounds, 'failed image bounds')

    @staticmethod
    def retirement_sample(rows):
        return next(r['progress']['retirement_measurement'] for r in rows
                    if r['record'] in ('complete', 'mark_exit') and 'label' in r)

    def test_retirement_summary(self):
        def mutate(rows):
            self.retirement_sample(rows)['retired_extent_bytes'] += 1
        self.reject(mutate, 'retirement retired summary mismatch')
        def decisions(rows):
            self.retirement_sample(rows)['by_decision']['fabricated'] = {
                'event_count': 1, 'record_probe_bytes': 0, 'unique_extent_bytes': 0, 'unique_extents': 0}
        self.reject(decisions, 'retirement decision summary mismatch')

    def test_retirement_missing_terminal_sample(self):
        def mutate(rows):
            r = next(r for r in rows if r['record'] in ('complete', 'mark_exit') and 'label' in r)
            del r['progress']['retirement_measurement']
        self.reject(mutate)

    def test_retirement_error_not_success(self):
        def mutate(rows):
            sample = self.retirement_sample(rows)
            sample['events'].append({'path': 'whole_dead', 'decision': 'error_asretired',
                'key': [1, 2, 0, 0, 1], 'span_blocks': 1, 'extent_bytes': 512 * 1024,
                'offset': None, 'record_bytes': 0})
        self.reject(mutate, 'retirement path/decision contract')

    def test_retirement_event_fields(self):
        def event(rows):
            matches = [e for r in rows if r['record'] in ('complete', 'mark_exit') and 'label' in r
                       for e in r['progress']['retirement_measurement']['events']]
            if not matches:
                self.skipTest('source ledger has no operational retirement events')
            return matches[0]
        self.reject(lambda rows: event(rows).update(span_blocks=True), 'invalid u64')
        self.reject(lambda rows: event(rows).update(extent_bytes=1), 'retirement extent span')

    def test_protection_native_capture_coverage(self):
        for key in ('selected_control_closure', 'uncovered_lp_protection',
                    'source_reader_union', 'allocator_tail_eligibility'):
            with self.subTest(key=key):
                self.reject(lambda rows: self.protection(rows)['coverage'].update({key: False}),
                            'protection capture coverage')

    def test_phase_header_contract(self):
        self.reject(lambda rows: rows[0].pop('phase_cuts'))
        self.reject(lambda rows: rows[0].update(phase_cuts=['retired', 'relocated']), 'phase cut order/duplicate')
        self.reject(lambda rows: rows[0].update(phase_cuts=['retired', 'retired']), 'phase cut order/duplicate')

    def phase_exit(self, rows, phase=None):
        matches = [r for r in rows if r['record'] == 'phase_exit'
                   and (phase is None or r['progress']['cut_phase'] == phase)]
        if not matches:
            self.skipTest('source ledger has no matching phase cut')
        return matches[0]

    def test_phase_child_schedule(self):
        def mutate(rows):
            rows.remove(self.phase_exit(rows))
        self.reject(mutate, 'serial child schedule')

    def test_phase_missing_label(self):
        self.reject(lambda rows: self.phase_exit(rows).pop('label'), 'phase exit missing label')

    def test_phase_admission_and_oracle(self):
        self.reject(lambda rows: self.phase_exit(rows)['progress']['cut_report'].update(transactions_allowed=True),
                    'phase exit transaction admission')
        self.reject(lambda rows: self.phase_exit(rows)['validation'].update(exact_live_set=True),
                    'phase exit completion claim')
        self.reject(lambda rows: self.phase_exit(rows)['progress'].update(incomplete_marking=True),
                    'phase exit completion claim')

    def test_phase_target_predicates(self):
        for phase, flag, message in (('closing', 'runtime_closing', 'closing phase flag'),
                                      ('sealed', 'runtime_finalized', 'sealed phase flag')):
            with self.subTest(phase=phase):
                self.reject(lambda rows: self.phase_exit(rows, phase)['progress']['after'].update({flag: False}), message)
        with self.subTest(phase='sealed_checkpoint'):
            self.reject(lambda rows: self.phase_exit(rows, 'sealed')['progress']['after']['checkpoint'].update(final_union_sealed=False),
                        'sealed checkpoint flag')
        with self.subTest(phase='relocated'):
            self.reject(lambda rows: self.phase_exit(rows, 'relocated')['progress']['cut_report'].update(copied_objects=0),
                        'relocated phase copied objects')
        with self.subTest(phase='retired'):
            self.reject(lambda rows: self.phase_exit(rows, 'retired')['progress']['cut_report'].update(control_retired_bytes=0, reclaimed_chunks=[]),
                        'retired phase progress')

    def test_phase_totals_in_primary(self):
        def mutate(rows):
            self.phase_exit(rows)['progress']['totals']['calls'] += 1
        self.reject(mutate, 'primary totals mismatch')

    def test_selected_dependency_closure_required(self):
        self.reject(lambda rows: self.protection(rows).pop('pgc_dependency_closure'))

    def test_selected_dependency_closure(self):
        def closure(rows):
            return self.protection(rows)['pgc_dependency_closure']
        def completion(rows):
            c = closure(rows)
            c['complete'] = not c['complete']
        self.reject(completion, 'PGC closure completion balance')
        self.reject(lambda rows: closure(rows).update(resident_pages=True), 'invalid u64')
        def authority(rows):
            c = next(r['snapshot']['protection']['pgc_dependency_closure'] for r in rows
                     if 'snapshot' in r and r['snapshot']['checkpoint']
                     and r['snapshot']['protection']['pgc_dependency_closure']['selection_error'] is None)
            c['selected_manifest_ref'] = None
        self.reject(authority, 'PGC closure selected authority mismatch')
        def opaque(rows):
            c = closure(rows)
            c['unknown'].append({'reference': [0] * 80, 'cause': 'opaque test payload'})
            c['complete'] = True
        self.reject(opaque, 'PGC closure completion balance')

    def test_primary_totals(self):
        def mutate(rows):
            totals = next(r['summary']['totals'] for r in rows if r['record'] == 'primary_complete')
            totals['calls'] += 1
        self.reject(mutate, 'primary totals mismatch')

    def test_archived_read_sums(self):
        for arm in self.accepted['arms']:
            rows = [r for r in self.rows if r.get('label', {}).get('case') == arm['case']
                    and r['label']['arm'] == arm['arm']]
            for kind in ('cold_open', 'recovery_interruption'):
                samples = [r['recovery_measurement'] for r in rows if r['record'] == kind]
                result = arm['measurements']['recovery_read_sums'][kind]
                self.assertEqual(result['opens'], len(samples))
                for field in auditor.READ_FIELDS:
                    self.assertEqual(result[field], sum(s[field] for s in samples))
                for field in auditor.NATIVE_FIELDS:
                    self.assertEqual(result['native'][field], sum(s['native'][field] for s in samples))
        json.dumps(self.accepted)
        self.assertIn('within each open', auditor.markdown(self.accepted))

    def test_churn_oracle(self):
        if not self.rows[0]['mvcc_interleaving']:
            self.skipTest('source ledger did not opt into MVCC interleaving')
        self.reject(lambda rows: next(r['validation'] for r in rows if r['record'] == 'final_reopen').update(head_value=0), 'latest value oracle')
        self.reject(lambda rows: next(r for r in rows if r['record'] == 'application_churn').update(aborted_attempts=0), 'churn schedule')


if __name__ == '__main__':
    if len(sys.argv) != 2:
        raise SystemExit(__doc__)
    LEDGER = pathlib.Path(sys.argv.pop())
    unittest.main()
