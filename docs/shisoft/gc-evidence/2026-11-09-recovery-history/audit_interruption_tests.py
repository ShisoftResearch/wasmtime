#!/usr/bin/env python3
"""Negative controls on a real, complete v3 ledger (never synthesize a PASS).

Run: python audit_interruption_tests.py /path/to/fresh-v3.jsonl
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


class CompleteLedgerTampering(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if LEDGER is None:
            raise unittest.SkipTest('supply an actual complete v3 ledger as the script argument')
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

    def test_v3_only(self):
        self.reject(lambda rows: rows[0].update(format='transaction-gc-interruption-v2'), 'wrong schema')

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
        def mutate(rows):
            cp = next(r['progress']['after']['checkpoint'] for r in rows if r['record'] == 'mark_exit')
            cp['pending'] = 0
        self.reject(mutate, 'completed/nonmarking cut')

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
