"""Cycle ledger rejection tests; synthetic records do not validate runtime GC."""

import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from run import read_ledger
from test_schema import balance, fixture


def cycle_fixture(nodes=4, rounds=3, seed=(1 << 64) - 1):
    header, setup, template, summary, complete = fixture()
    header["settings"].update(cases=["cycle_graph"], sizes=[nodes], rounds=rounds, seed=seed)
    masks = [3] + [2] * max(rounds - 2, 0) + ([0] if rounds > 1 else [])
    low = seed & 0xffffffff
    signed = low if low < 1 << 31 else low - (1 << 32)

    def set_model(row, mask):
        live = nodes if mask else 0
        row.update(case="cycle_graph", size=nodes, array_length=0, persistent_root_slots=2)
        row["cycle_model"] = {"shape": "directed_ring", "node_count": nodes,
            "expected_reachable_nodes": live, "root_mask": mask, "value_seed_i32": signed,
            "persistent_reference_array": False}
        counts = {"nodes_visited": live, "value_checks": live, "self_identity_checks": live,
            "next_edges_followed": live, "early_return_checks": max(live - 1, 0),
            "closure_identity_checks": int(live != 0), "root_slots_checked": 2,
            "shared_alias_identity_checks": int(mask == 3), "guest_calls": 1}
        for stage in row["validation_counts"]:
            row["validation_counts"][stage] = copy.deepcopy(counts)
        row["gc"]["calls"][-1].update(marked_objects=live,
            store_objects_after={"resident_object_table_live_count": live})
        if row["record"] == "measurement":
            row["expected_live_objects"] = live
            row["store_objects_after_open"] = {"resident_object_table_live_count": live}
            row["store_objects_after_reopen_validation"] = {"resident_object_table_live_count": live}
            row["semantic_checks"].update(next_edges=True if live else None,
                cycle_closure=True if live else None, distinct_cycle_nodes=True if live else None,
                no_early_anchor_return=True if live else None,
                shared_alias_identity=True if mask == 3 else None, model_live_count=True)

    set_model(setup, 3)
    rows = []
    previous = 3
    for round_, mask in enumerate(masks):
        row = copy.deepcopy(template)
        row["round"] = round_
        set_model(row, mask)
        row["changes"] = [] if mask == previous else [{
            "operation": "drop_cycle" if mask == 0 else "clear_primary",
            "root_mask_before": previous, "root_mask_after": mask,
            "reachable_nodes_after": nodes if mask else 0}]
        rows.append(row)
        previous = mask
    summary.update(case="cycle_graph", size=nodes, array_length=0, rounds=rounds)
    summary["timing"]["elapsed_ns"] = (rounds + 2) * 100
    summary["timing"]["phase_ns"]["rounds"] = rounds * 100
    balance(summary["timing"])
    complete.update(measurement_rows=rounds)
    complete["timing"]["elapsed_ns"] = (rounds + 4) * 100
    complete["timing"]["phase_ns"]["cases_including_summary_emission"] = (rounds + 3) * 100
    balance(complete["timing"])
    return [header, setup, *rows, summary, complete]


class CycleSchemaTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name) / "cycle.jsonl"
        self.records = cycle_fixture()

    def write(self):
        self.path.write_text("".join(json.dumps(r) + "\n" for r in self.records))

    def reject(self, pattern):
        self.write()
        with self.assertRaisesRegex(ValueError, pattern):
            read_ledger(self.path)

    def test_intact_alias_only_and_dead_cycle(self):
        self.write()
        _, rows = read_ledger(self.path)
        self.assertEqual([r["cycle_model"]["root_mask"] for r in rows], [3, 2, 0])
        self.assertEqual([r["expected_live_objects"] for r in rows], [4, 4, 0])
        self.assertEqual(rows[0]["validation_counts"]["after_reopen"]["guest_calls"], 1)

    def test_two_rounds_keep_then_drop_without_alias_only_claim(self):
        self.records = cycle_fixture(rounds=2)
        self.write()
        _, rows = read_ledger(self.path)
        self.assertEqual([r["cycle_model"]["root_mask"] for r in rows], [3, 0])

    def test_longer_schedule_retains_alias_until_final_round(self):
        self.records = cycle_fixture(rounds=4)
        self.write()
        _, rows = read_ledger(self.path)
        self.assertEqual([r["changes"] for r in rows][2], [])

    def test_rounds_one_rejected_for_cycle(self):
        self.records = cycle_fixture(rounds=1)
        self.reject("ROUNDS >= 2")

    def test_one_node_self_cycle_not_multinode_evidence(self):
        self.records = cycle_fixture(nodes=1)
        self.reject("size >= 2")

    def test_next_edges_cannot_be_self_only_counts(self):
        self.records[2]["validation_counts"]["after_reopen"]["next_edges_followed"] = 0
        self.reject("cycle validation work")

    def test_full_node_walk_must_check_every_exact_value(self):
        self.records[2]["validation_counts"]["before_gc"]["value_checks"] = 1
        self.reject("cycle validation work")

    def test_missing_cycle_closure_check(self):
        self.records[2]["validation_counts"]["after_gc"]["closure_identity_checks"] = 0
        self.reject("cycle validation work")

    def test_false_early_return_claim_rejected(self):
        self.records[2]["semantic_checks"]["no_early_anchor_return"] = False
        self.reject("cycle semantic")

    def test_dead_cycle_must_not_claim_observed_closure(self):
        self.records[4]["semantic_checks"]["cycle_closure"] = True
        self.reject("cycle semantic")

    def test_shared_alias_claim_requires_both_roots(self):
        self.records[3]["semantic_checks"]["shared_alias_identity"] = True
        self.reject("cycle semantic")

    def test_no_extra_persistent_array(self):
        self.records[2]["cycle_model"]["persistent_reference_array"] = True
        self.reject("cycle model")

    def test_no_array_object_in_live_count(self):
        self.records[2]["expected_live_objects"] += 1
        self.reject("cycle expected live")

    def test_mark_live_count_mismatch(self):
        self.records[2]["gc"]["calls"][-1]["marked_objects"] -= 1
        self.reject("cycle GC live/mark")

    def test_reopened_live_count_mismatch(self):
        self.records[4]["store_objects_after_open"]["resident_object_table_live_count"] = 1
        self.reject("cycle reopened live")

    def test_omitted_mutation_rejected(self):
        self.records[3]["changes"] = []
        self.reject("cycle mutation schedule")

    def test_seed_low_bits_checked_as_signed_i32(self):
        self.write()
        read_ledger(self.path)
        self.records[2]["cycle_model"]["value_seed_i32"] = 0xffffffff
        self.reject("cycle model")

    def test_old_slot_count_shape_cannot_describe_cycle_traversal(self):
        self.records[2]["validation_counts"]["after_gc"] = {
            "slots_checked": 4, "non_null_slots": 4, "guest_calls": 11}
        self.reject("cycle validation work")

    def test_cycle_self_comparison(self):
        self.write()
        result = subprocess.run([sys.executable, "-B", str(Path(__file__).with_name("compare.py")),
            str(self.path), str(self.path)], check=True, text=True, capture_output=True)
        comparison = json.loads(result.stdout)
        self.assertEqual(len(comparison["comparisons"]), 3)
        self.assertTrue(all(row["metrics"]["elapsed_ns"]["delta"] == 0
                            for row in comparison["comparisons"]))


if __name__ == "__main__":
    unittest.main()
