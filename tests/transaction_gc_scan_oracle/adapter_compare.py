"""Compare ordinary real-file adapter results, including committed version floors."""
import argparse
import copy
import json
from pathlib import Path
import sys
from compare import compare, indexed, read_jsonl


def compare_adapter(fixtures, actual):
    native = copy.deepcopy(fixtures)
    for fixture in native:
        if "expected_physical_error" in fixture:
            if fixture.get("addressing_policy") != "offset" or fixture.get("native_contract") != "stale_physical_root_rejection":
                raise ValueError("physical error requires explicit offset root contract")
            fixture["expected_error"] = fixture.pop("expected_physical_error")
            fixture.pop("expected_logical")
            fixture.pop("expected_recorded_version_floors", None)
    report = compare(native, actual)
    wanted, observed = indexed(fixtures, "fixtures"), indexed(actual, "results")
    failed = {failure["name"] for failure in report["failures"]}
    for name, fixture in wanted.items():
        if "expected_physical_error" in fixture:
            row = observed[name]
            if name not in failed and (row.get("error", {}).get("native_phase") != "direct_root_prefix"
                                      or not row.get("direct_root_fault_bindings")):
                report["failures"].append(dict(name=name, expected="bound direct-root prefix fault evidence", actual=row))
                report["matched"] -= 1
            continue
        if name in failed or "expected_recorded_version_floors" not in fixture:
            continue
        floors = observed[name].get("result", {}).get("recorded_version_floors")
        expected = fixture["expected_recorded_version_floors"]
        if type(floors) is not list or sorted(floors,key=lambda v:v["id"]) != expected:
            report["failures"].append(dict(name=name,expected_floors=expected,actual_floors=floors))
            report["matched"] -= 1
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures",type=Path)
    parser.add_argument("results",type=Path)
    args = parser.parse_args()
    report = compare_adapter(read_jsonl(args.fixtures),read_jsonl(args.results))
    print(json.dumps(report,sort_keys=True,indent=2))
    return bool(report["failures"])


if __name__ == "__main__":
    sys.exit(main())
