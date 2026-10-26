"""Ledger integrity tests; synthetic data does not validate runtime GC behavior."""

import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from run import (ROUND_PHASES, RUN_PHASES, SCENARIO_PHASES, SETUP_PHASES,
                 read_ledger)


def timing(phases, elapsed=100):
    components = dict.fromkeys(phases, 1)
    if "collect_wall" in components:
        components["collect_wall"] = 10
    return {"elapsed_ns": elapsed, "phase_ns": components,
            "accounted_ns": sum(components.values()),
            "residual_ns": elapsed - sum(components.values())}


def balance(value):
    value["accounted_ns"] = sum(value["phase_ns"].values())
    value["residual_ns"] = value["elapsed_ns"] - value["accounted_ns"]


def fixture():
    snapshot = {"counters": {"write_successful_bytes": 0}, "counter_overflowed": False}
    io = {"before": snapshot, "after": snapshot,
          "counters": {"write_successful_bytes": 0}, "counter_overflowed": False}
    gc = {"elapsed_ns": 1, "calls": [{"complete": True, "elapsed_ns": 1,
           "application_io": {"before": snapshot, "after": snapshot,
                              "delta": {"write_successful_bytes": 0}}}],
          "application_io": io, "storage_after": {"logical_bytes": 100, "allocated_bytes": 8}}
    count = {"slots_checked": 2, "non_null_slots": 2, "guest_calls": 7}
    common = {"case": "unchanged_heap", "size": 2, "array_length": 2,
              "persistent_root_slots": 2}
    setup = dict(common, record="setup", gc=gc, timing=timing(SETUP_PHASES),
                 validation_counts={"before_gc": count, "after_gc": count})
    row = dict(common, record="measurement", round=0, gc=gc, timing=timing(ROUND_PHASES),
               expected_live_objects=3, changes=[], reopen_elapsed_ns=1,
               validation_counts={"before_gc": count, "after_gc": count, "after_reopen": count},
               semantic_checks=dict.fromkeys(["before_gc", "after_gc", "after_reopen",
                                             "all_values", "self_identity", "root_aliases"], True))
    scenario_timing = timing(SCENARIO_PHASES, 300)
    scenario_timing["phase_ns"].update(setup=100, rounds=100)
    balance(scenario_timing)
    scenario = dict(common, record="scenario_complete", rounds=1, application_io=io,
                    timing=scenario_timing, storage_after=gc["storage_after"])
    run_timing = timing(RUN_PHASES, 1000)
    run_timing["phase_ns"]["cases_including_summary_emission"] = 400
    balance(run_timing)
    header = {"record": "run", "schema": 5,
              "settings": {"cases": ["unchanged_heap"], "sizes": [2], "rounds": 1},
              "compiled_relevant_features": ["transaction-mvcc"], "debug_assertions": True,
              "os": "linux", "arch": "x86_64", "source_commit_at_execution": "synthetic"}
    return copy.deepcopy([header, setup, row, scenario,
                          {"record": "complete", "measurement_rows": 1,
                           "scenario_summaries": 1, "timing": run_timing}])


class SchemaTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name) / "ledger.jsonl"
        self.records = fixture()

    def write(self):
        self.path.write_text("".join(json.dumps(r) + "\n" for r in self.records))

    def reject(self, pattern):
        self.write()
        with self.assertRaisesRegex(ValueError, pattern):
            read_ledger(self.path)

    def test_complete_hierarchy(self):
        self.write()
        _, rows, scenarios = read_ledger(self.path, include_scenarios=True)
        self.assertEqual((len(rows), len(scenarios)), (1, 1))

    def test_historical_schema_rejected(self):
        self.records[0]["schema"] = 4
        self.reject("schema-5")

    def test_partial_run_rejected(self):
        self.records.pop()
        self.reject("incomplete")

    def test_residual_mismatch(self):
        self.records[2]["timing"]["residual_ns"] += 1
        self.reject("phase accounting")

    def test_nested_gc_cannot_be_added_as_sibling(self):
        self.records[2]["timing"]["phase_ns"]["gc_api"] = 1
        balance(self.records[2]["timing"])
        self.reject("phase set")

    def test_nested_gc_exceeds_wrapper(self):
        self.records[2]["timing"]["phase_ns"]["collect_wall"] = 0
        balance(self.records[2]["timing"])
        self.reject("GC API time exceeds")

    def test_invocation_sum_mismatch(self):
        self.records[2]["gc"]["calls"][0]["elapsed_ns"] = 0
        self.reject("summed invocation")

    def test_reopen_timer_matches_phase(self):
        self.records[2]["reopen_elapsed_ns"] += 1
        self.reject("reopen timing")

    def test_missing_validation_work(self):
        self.records[2]["validation_counts"]["after_reopen"]["guest_calls"] -= 1
        self.reject("work count")

    def test_large_array_aliases_are_counted(self):
        for r in self.records:
            if "case" in r:
                r["case"] = "large_array"
        self.records[0]["settings"]["cases"] = ["large_array"]
        for r in self.records[1:4]:
            r["array_length"] = 32
        for r in self.records[1:3]:
            for counts in r["validation_counts"].values():
                counts.update(slots_checked=32, non_null_slots=32, guest_calls=67)
        self.write()
        read_ledger(self.path)
        self.records[2]["validation_counts"]["after_reopen"]["slots_checked"] = 2
        self.reject("work count")

    def test_scenario_requires_exact_child_durations(self):
        self.records[3]["timing"]["phase_ns"]["rounds"] -= 1
        balance(self.records[3]["timing"])
        self.reject("child setup/round")

    def test_run_must_enclose_scenarios(self):
        self.records[4]["timing"]["phase_ns"]["cases_including_summary_emission"] = 299
        balance(self.records[4]["timing"])
        self.reject("child scenario")

    def test_self_comparison_reports_zero_phase_deltas(self):
        self.write()
        result = subprocess.run([sys.executable, "-B", str(Path(__file__).with_name("compare.py")),
                                 str(self.path), str(self.path)], check=True,
                                text=True, capture_output=True)
        comparison = json.loads(result.stdout)
        self.assertEqual(comparison["schema"], 5)
        for record in [comparison["run_timing"], comparison["setup_comparisons"][0]["timing"],
                       comparison["comparisons"][0]["metrics"]["timing"],
                       comparison["scenario_comparisons"][0]["metrics"]["timing"]]:
            self.assertTrue(all(v["delta"] == 0 for v in record["phase_ns"].values()))


if __name__ == "__main__":
    unittest.main()
