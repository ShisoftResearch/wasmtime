import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from compare import compare
from histories import generate
from oracle import (OracleError, copy_event, log_position, logical_state, object_value,
                    origin, outcome, recover, retained_scan_view, source, transaction, transaction_key)


def tx(number, entries, stream=1, committed=True, retained=True):
    key = transaction_key("store", stream, number, log_position(number, sequence=number, entry=len(entries) - 1))
    return transaction(key, entries, committed=committed, retained=retained)


def body(location, value):
    return dict(source=location, object=copy.deepcopy(value))


def published(value, location):
    return dict(type="object", object=value, source=location)


def root(version, values, key="r"):
    return dict(type="root", key=key, version=version, values=values)


def cycle():
    a = object_value(1, 1, [10], [2, 2, None])
    b = object_value(2, 1, [20], [1])
    first = tx(1, [dict(type="layout", layout="node", object_kind="struct"),
                   published(a, source("store", 1)), published(b, source("store", 2)), root(1, [1, 1, None])])
    return dict(schema=1, events=[first], bodies=[body(source("store", 1), a), body(source("store", 2), b)])


def single():
    value = object_value(1, 1, [42], [1])
    original = tx(2, [published(value, source("store", 1))])
    return dict(schema=1, events=[tx(1, [dict(type="layout", layout="node", object_kind="struct")]),
                                original, tx(3, [root(1, [1, 1])])], bodies=[body(source("store", 1), value)])


def move(history, serial, expected, replacement, predecessor=0, committed=True):
    original = history["events"][1]
    value = original["entries"][0]["object"]
    canonical_original = origin(original["key"], 0, source("store", 1), value)
    event = copy_event(serial, canonical_original, copy.deepcopy(value), expected, replacement,
                       predecessor_serial=predecessor, epoch=2, committed=committed, complete=committed)
    history["events"].append(event)
    history["bodies"].append(body(replacement, value))
    return event


class HandAuthoredCases(unittest.TestCase):
    def error(self, history, code):
        with self.assertRaises(OracleError) as raised:
            recover(history)
        self.assertEqual(raised.exception.code, code)

    def test_cycles_shared_children_and_duplicate_root_aliases(self):
        self.assertEqual(logical_state(recover(cycle())), dict(
            live=[dict(id=1, version=1, kind="struct", layout="node", values=[10], refs=[2, 2, None]),
                  dict(id=2, version=1, kind="struct", layout="node", values=[20], refs=[1])],
            roots=[dict(key="r", version=1, values=[1, 1, None])], allocation_frontier=3))

    def test_empty_history_and_zero_identity(self):
        self.assertEqual(logical_state(recover(dict(schema=1, events=[], bodies=[]))),
                         dict(live=[], roots=[], allocation_frontier=0))
        history = single()
        value = object_value(0, 1, [9], [])
        history["events"][1]["entries"][0]["object"] = value
        history["events"][2]["entries"][0]["values"] = [0]
        history["bodies"][0]["object"] = value
        result = recover(history)
        self.assertEqual([v["id"] for v in result["live"]], [0])
        self.assertEqual(result["allocation_frontier"], 1)

    def test_exact_transaction_and_certificate_replay_is_idempotent(self):
        history = single()
        history["events"].append(copy.deepcopy(history["events"][1]))
        event = move(history, 1, source("store", 1), source("store", 2))
        history["events"].append(copy.deepcopy(event))
        result = recover(history)
        self.assertEqual(len(result["live"]), 1)
        self.assertEqual(result["live"][0]["values"], [42])
        self.assertEqual(result["live"][0]["certificate"], dict(serial=1, epoch=2))

    def test_scoped_txids_do_not_alias_across_streams(self):
        history = cycle()
        value = object_value(3, 1, [30], [])
        history["events"].append(tx(1, [published(value, source("store", 3)), root(1, [3], "other")], stream=2))
        history["bodies"].append(body(source("store", 3), value))
        result = recover(history)
        self.assertEqual([v["id"] for v in result["live"]], [1, 2, 3])
        self.assertEqual(result["allocation_frontier"], 4)

    def test_equal_version_ordinary_origins_conflict_even_if_equal_and_dead(self):
        history = cycle()
        value = object_value(1, 1, [10], [2, 2, None])
        history["events"].append(tx(1, [published(value, source("store", 4))], stream=2))
        history["events"].append(tx(3, [published(object_value(1, 9, [99], []), source("store", 5)), root(2, [])]))
        history["bodies"] = []
        self.error(history, "ordinary_version_conflict")

    def test_ambiguous_replay_of_one_lp_is_not_an_exact_duplicate(self):
        history = cycle()
        changed = copy.deepcopy(history["events"][0])
        changed["entries"][1]["object"]["values"] = [999]
        history["events"].append(changed)
        self.error(history, "transaction_conflict")

    def test_new_version_wins_and_missing_dead_or_old_bodies_are_ignored(self):
        history = cycle()
        latest = object_value(1, 2, [99], [])
        history["events"].append(tx(2, [published(latest, source("store", 3))]))
        history["bodies"] = [body(source("store", 3), latest),
                             dict(source=source("store", 2), object={"corrupt_dead_body": True})]
        self.assertEqual(logical_state(recover(history)), dict(live=[latest],
            roots=[dict(key="r", version=1, values=[1, 1, None])], allocation_frontier=3))

    def test_missing_reachable_latest_body_never_falls_back_to_older_value(self):
        history = cycle()
        history["events"].append(tx(2, [published(object_value(1, 2, [99], []), source("store", 3))]))
        self.error(history, "missing_reachable_body")

    def test_raw_orphans_aborts_and_uncommitted_copies_seed_nothing(self):
        history = cycle()
        history["events"].append(tx(2, [published(object_value(999, 999, [9], []), source("store", 99)),
                                         root(999, []), dict(type="frontier", exclusive=1 << 60)], committed=False))
        history["events"].append(dict(type="copy", committed=False, retained=True, partial_garbage=True))
        history["bodies"].extend([body(source("store", 99), object_value(999, 999, [9], [])),
                                  body(source("store", 1, generation=2), object_value(1, 999, [9], [])),
                                  dict(source=source("store", 100), object={"undecodable_orphan": True})])
        result = recover(history)
        self.assertEqual([v["values"] for v in result["live"]], [[10], [20]])
        self.assertEqual(result["allocation_frontier"], 3)
        self.assertEqual(result["recorded_version_floors"], [dict(id=1, version=1), dict(id=2, version=1)])

    def test_raw_body_cannot_supply_a_missing_committed_object(self):
        history = cycle()
        history["events"].append(tx(2, [root(2, [9])]))
        history["bodies"].append(body(source("store", 9), object_value(9, 100, [9], [])))
        self.error(history, "missing_reachable_object")

    def test_empty_root_replacement_prevents_resurrection(self):
        history = cycle()
        history["events"].append(tx(2, [root(2, [])]))
        history["bodies"] = []
        self.assertEqual(logical_state(recover(history)), dict(live=[], roots=[dict(key="r", version=2, values=[])], allocation_frontier=3))
        history["events"][-1]["retained"] = False
        self.error(history, "missing_root_authority")

    def test_clearing_one_root_does_not_kill_another_roots_graph(self):
        history = cycle()
        history["events"].append(tx(2, [root(2, []), root(1, [2], "other")]))
        self.assertEqual([v["id"] for v in recover(history)["live"]], [1, 2])

    def test_equal_root_version_conflict_is_checked_before_empty_latest(self):
        history = cycle()
        history["events"].append(tx(2, [root(1, [1, 1, None])], stream=2))
        history["events"].append(tx(3, [root(2, [])]))
        self.error(history, "root_version_conflict")

    def test_transitive_copy_survives_retired_origin_and_predecessor(self):
        history = single()
        first = move(history, 1, source("store", 1), source("store", 2))
        move(history, 2, source("store", 2), source("store", 3), predecessor=1)
        history["events"][1]["retained"] = False
        first["retained"], first["proof_present"] = False, False
        history["bodies"] = [body(source("store", 3), object_value(1, 1, [42], [1])),
                             body(source("store", 1, generation=2), object_value(999, 999, [9], []))]
        result = recover(history)
        self.assertEqual(logical_state(result), dict(live=[dict(id=1, version=1, kind="struct", layout="node", values=[42], refs=[1])],
            roots=[dict(key="r", version=1, values=[1, 1])], allocation_frontier=2))
        self.assertEqual(result["live"][0]["source"], source("store", 3))
        self.assertEqual(result["live"][0]["canonical_original"]["initial"]["generation"], 1)
        scan = retained_scan_view(history)
        self.assertEqual(len(scan["events"]), 3)
        self.assertEqual([e["serial"] for e in scan["events"] if e["type"] == "copy"], [2])
        self.assertNotIn("object", scan["events"][-1])

    def test_lost_ack_commit_fact_controls_both_outcomes(self):
        for committed in (False, True):
            with self.subTest(committed=committed):
                history = single()
                event = move(history, 1, source("store", 1), source("store", 2), committed=committed)
                event["acknowledged"] = False
                result = recover(history)
                self.assertEqual(result["live"][0]["values"], [42])
                self.assertEqual(result["live"][0]["source"], source("store", 2 if committed else 1))

    def test_missing_selected_copy_body_does_not_fall_back(self):
        history = single()
        move(history, 1, source("store", 1), source("store", 2))
        history["bodies"] = history["bodies"][:1]
        self.error(history, "missing_reachable_body")

    def test_copy_bytes_without_gc_commit_cannot_replace_retired_origin_authority(self):
        for committed in (False, True):
            history = single()
            event = move(history, 1, source("store", 1), source("store", 2), committed=committed)
            event["complete"] = True  # Complete bytes/checksum still do not imply commit.
            history["events"][1]["retained"] = False
            history["events"].append(tx(4, [dict(type="frontier", exclusive=2)]))
            history["bodies"] = history["bodies"][1:]
            if committed:
                self.assertEqual(recover(history)["live"][0]["source"], source("store", 2))
            else:
                self.error(history, "missing_live_authority")

    def test_same_body_at_another_generation_is_not_the_selected_source(self):
        history = single()
        history["bodies"][0]["source"]["generation"] = 2
        self.error(history, "missing_reachable_body")

    def test_large_reference_array_and_last_slot_must_be_traced(self):
        history = single()
        leaf = object_value(99999, 1, [9], [])
        array = object_value(3, 1, [], [99999] * 128, kind="array", layout="array")
        history["events"].append(tx(4, [dict(type="layout", layout="array", object_kind="array"),
            published(leaf, source("store", 4)), published(array, source("store", 5)), root(2, [3])]))
        history["bodies"] = [body(source("store", 4), leaf), body(source("store", 5), array)]
        result = recover(history)
        self.assertEqual([v["id"] for v in result["live"]], [3, 99999])
        self.assertEqual(result["live"][0]["refs"], [99999] * 128)
        self.assertEqual(result["allocation_frontier"], 100000)
        array["refs"][-1] = 100000
        history["bodies"][1]["object"] = copy.deepcopy(array)
        self.error(history, "missing_reachable_object")

    def test_bad_or_missing_committed_proof_rejected_even_when_dead(self):
        for fault, code in [("proof_present", "missing_certificate"), ("complete", "invalid_copy_commit")]:
            history = single()
            event = move(history, 1, source("store", 1), source("store", 2))
            event[fault] = False
            history["events"].append(tx(4, [root(2, [])]))
            history["bodies"] = []
            self.error(history, code)

    def test_copy_fork_wrong_predecessor_and_changed_contents(self):
        for fault in ("fork", "predecessor", "content", "kind", "canonical"):
            history = single()
            move(history, 1, source("store", 1), source("store", 2))
            event = move(history, 2, source("store", 2), source("store", 3), predecessor=1)
            if fault == "fork": event["expected"] = copy.deepcopy(event["origin"]["initial"])
            if fault == "predecessor": event["predecessor_serial"] = 0
            if fault == "content": event["object"]["values"] = [999]
            if fault == "kind": event["kind"] = "array"
            if fault == "canonical": event["origin"]["initial"] = copy.deepcopy(event["expected"])
            self.error(history, "uncommitted_copy_origin" if fault == "canonical" else
                       "copy_content_conflict" if fault in ("content", "kind") else "copy_chain_conflict")

    def test_copy_cannot_certify_uncommitted_origin_or_stale_logical_version(self):
        history = single()
        history["events"][1]["committed"] = False
        move(history, 1, source("store", 1), source("store", 2))
        self.error(history, "uncommitted_copy_origin")
        history = single()
        history["events"].append(tx(4, [published(object_value(1, 2, [99], []), source("store", 4))]))
        move(history, 1, source("store", 1), source("store", 2))
        self.error(history, "stale_copy_origin")

    def test_missing_live_layout_and_corrupt_selected_body_are_errors(self):
        history = single()
        history["events"][0]["retained"] = False
        self.error(history, "missing_layout")
        for changed in ([99], [True]):
            history = single()
            history["bodies"][0]["object"]["values"] = changed
            self.error(history, "body_mismatch")

    def test_allocation_frontier_survives_dead_high_id_and_lost_fact_fails(self):
        history = cycle()
        history["events"].append(tx(2, [published(object_value(33, 1, [33], []), source("store", 33))], retained=False))
        history["events"].append(tx(3, [root(2, []), dict(type="frontier", exclusive=34)]))
        history["bodies"] = []
        result = recover(history)
        self.assertEqual(result["live"], [])
        self.assertEqual(result["allocation_frontier"], 34)
        history["events"][-1]["entries"].pop()
        self.error(history, "lost_allocation_frontier")

    def test_version_floors_use_recorded_facts_not_deleted_history_or_burns(self):
        history = cycle()
        history["events"].append(tx(2, [published(object_value(1, 7, [7], []), source("store", 7))], retained=False))
        history["events"].append(tx(3, [root(2, [])]))
        history["bodies"] = []
        self.assertEqual(recover(history)["recorded_version_floors"], [dict(id=1, version=1), dict(id=2, version=1)])

    def test_active_schema_only(self):
        self.assertEqual(outcome(dict(schema=0, events=[], bodies=[]))["error"]["code"], "invalid_input")


class GeneratedHistories(unittest.TestCase):
    def test_writer_expectation_is_not_obtained_by_running_oracle(self):
        with patch("oracle.recover", side_effect=AssertionError("generator called oracle")):
            fixture = generate(17, 32)
        self.assertEqual(logical_state(recover(fixture["history"])), fixture["expected_logical"])

    def test_deterministic_seeds_against_independent_writer_state(self):
        for seed in [0, 1, 2, 3, 17, (1 << 64) - 1, *range(40, 80)]:
            with self.subTest(seed=seed):
                fixture = generate(seed, 64)
                self.assertEqual(logical_state(recover(fixture["history"])), fixture["expected_logical"])
                self.assertEqual(fixture, generate(seed, 64))

    def test_fixture_export_roundtrip_and_no_overwrite(self):
        script = Path(__file__).with_name("histories.py")
        with tempfile.TemporaryDirectory(prefix="scan oracle fixtures ") as directory:
            path = Path(directory) / "seeds.jsonl"
            command = [sys.executable, str(script), "--seeds", "0,17", "--steps", "8", "--output", str(path)]
            subprocess.run(command, check=True, capture_output=True)
            fixtures = [json.loads(line) for line in path.read_text().splitlines()]
            self.assertEqual(fixtures, [generate(0, 8), generate(17, 8)])
            self.assertNotEqual(subprocess.run(command, capture_output=True).returncode, 0)

    def test_comparer_detects_wrong_values_errors_and_missing_or_duplicate_results(self):
        # Synthetic adapter outputs test the comparator, never the Rust runtime.
        fixture = generate(17, 8)
        success = dict(name=fixture["name"], ok=True, result=copy.deepcopy(fixture["expected_logical"]))
        self.assertEqual(compare([fixture], [success]), dict(matched=1, failures=[]))
        wrong = copy.deepcopy(success)
        wrong["result"]["allocation_frontier"] += 1
        self.assertEqual(compare([fixture], [wrong])["matched"], 0)
        error_fixture = dict(schema=1, name="negative", expected_error="missing_reachable_body")
        self.assertEqual(compare([error_fixture], [dict(name="negative", ok=False, error=dict(code="missing_reachable_body"))])["matched"], 1)
        self.assertEqual(compare([error_fixture], [dict(name="negative", ok=False, error=dict(code="wrong"))])["matched"], 0)
        for results in ([], [success, success]):
            with self.assertRaises(ValueError):
                compare([fixture], results)


if __name__ == "__main__":
    unittest.main()
