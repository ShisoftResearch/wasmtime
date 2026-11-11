import copy
import json
from pathlib import Path
import unittest

from adapter_fixtures import fixtures, offset_fixtures, UNSUPPORTED
from adapter_compare import compare_adapter
from oracle import outcome, logical_state


class AdapterFixtures(unittest.TestCase):
    def test_literal_and_writer_expectations_match_independent_oracle(self):
        for fixture in fixtures():
            with self.subTest(name=fixture["name"]):
                actual = outcome(fixture["history"])
                if "expected_error" in fixture:
                    self.assertFalse(actual["ok"])
                    self.assertEqual(actual["error"]["code"],fixture["expected_error"])
                else:
                    self.assertTrue(actual["ok"],actual)
                    self.assertEqual(logical_state(actual["result"]),fixture["expected_logical"])
                    self.assertEqual(actual["result"]["recorded_version_floors"],fixture["expected_recorded_version_floors"])

    def test_checked_in_fixtures_are_reproducible(self):
        saved = [json.loads(line) for line in Path(__file__).with_name("adapter_fixtures.jsonl").read_text().splitlines()]
        self.assertEqual(saved,fixtures())
        self.assertIn("retired_origin_or_proof",UNSUPPORTED)

    def test_same_id_provisional_and_obsolete_damage_cases_are_present(self):
        cases = {fixture["name"]: fixture for fixture in fixtures()}
        same_id = cases["uncommitted-higher-version-same-live-id"]
        tail = same_id["history"]["events"][-1]
        self.assertFalse(tail["committed"])
        self.assertEqual(tail["entries"][0]["object"]["id"], 1)
        self.assertEqual(tail["entries"][0]["object"]["version"], 999)
        for name in ("uncommitted-higher-version-same-live-id",
                     "corrupt-obsolete-body-newer-rooted", "missing-obsolete-body-newer-rooted"):
            fixture = cases[name]
            self.assertEqual(fixture["expected_logical"]["live"],
                             [dict(id=1, version=2, kind="struct", layout="node", values=[22], refs=[])])
            self.assertEqual(fixture["expected_recorded_version_floors"], [dict(id=1, version=2)])
        for missing in (False, True):
            fixture = cases[("missing" if missing else "corrupt") + "-obsolete-body-newer-rooted"]
            original = fixture["history"]["events"][0]
            self.assertTrue(original["retained"] and original["committed"])
            old = next(entry for entry in original["entries"] if entry["type"] == "object")
            bodies = {json.dumps(body["source"],sort_keys=True): body["object"]
                      for body in fixture["history"]["bodies"]}
            token = json.dumps(old["source"],sort_keys=True)
            if missing:
                self.assertNotIn(token,bodies)
            else:
                self.assertEqual(bodies[token],dict(corrupt=True))

    def test_offset_inputs_are_modeled_before_damage_without_changing_table_cases(self):
        table = fixtures()
        records = offset_fixtures(table)
        self.assertEqual(table, fixtures())
        self.assertEqual(len(records), 19)
        for fixture in records:
            with self.subTest(name=fixture["name"]):
                actual = outcome(fixture["history"])
                if "expected_error" in fixture:
                    self.assertEqual(actual["error"]["code"], fixture["expected_error"])
                else:
                    self.assertTrue(actual["ok"], actual)
                    self.assertEqual(logical_state(actual["result"]), fixture["expected_logical"])
                    self.assertEqual(actual["result"]["recorded_version_floors"], fixture["expected_recorded_version_floors"])
                if fixture.get("native_contract") == "explicit_root_v2_before_damage":
                    original = next(f for f in table if f["name"] == fixture["logical_case"])
                    self.assertEqual(fixture["history"]["bodies"], original["history"]["bodies"])
                    self.assertEqual(fixture["history"]["events"][:-1], original["history"]["events"])
                    self.assertEqual(fixture["history"]["events"][-1]["entries"], [dict(type="root", key="global:g0", version=2, values=[1])])
        saved = [json.loads(line) for line in Path(__file__).with_name("adapter_fixtures_offset.jsonl").read_text().splitlines()]
        self.assertEqual(saved, records)

    def test_floor_comparison_and_keyed_root_classes_are_not_dropped(self):
        wanted = fixtures()[:2]
        synthetic = [dict(name=f["name"], **outcome(f["history"])) for f in wanted]
        self.assertFalse(compare_adapter(wanted,synthetic)["failures"])
        wrong = copy.deepcopy(synthetic)
        wrong[0]["result"]["recorded_version_floors"][0]["version"] += 1
        self.assertEqual(len(compare_adapter(wanted,wrong)["failures"]),1)
        wrong = copy.deepcopy(synthetic)
        wrong[1]["result"]["roots"][0]["values"] = []
        self.assertEqual(len(compare_adapter(wanted,wrong)["failures"]),1)
        wrong = copy.deepcopy(synthetic)
        wrong[1]["result"]["roots"][0]["key"] = "table:g0"
        self.assertEqual(len(compare_adapter(wanted,wrong)["failures"]),1)


if __name__ == "__main__":
    unittest.main()
