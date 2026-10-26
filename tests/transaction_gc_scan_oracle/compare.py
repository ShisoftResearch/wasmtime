"""Compare future implementation-exported JSONL results with named fixtures.

This tool neither invokes Rust nor substitutes oracle results for runtime output.
"""

import argparse
import json
from pathlib import Path
import sys

from oracle import SCHEMA, logical_state


def indexed(records, description):
    result = {}
    for record in records:
        if type(record) is not dict or type(record.get("name")) is not str or not record["name"]:
            raise ValueError(f"{description}: missing fixture name")
        if record["name"] in result:
            raise ValueError(f"{description}: duplicate name {record['name']}")
        result[record["name"]] = record
    return result


def compare(fixtures, implementation_results):
    wanted = indexed(fixtures, "fixtures")
    actual = indexed(implementation_results, "implementation results")
    if set(wanted) != set(actual):
        raise ValueError(f"fixture coverage differs: missing={sorted(set(wanted) - set(actual))}, extra={sorted(set(actual) - set(wanted))}")
    failures = []
    for name, fixture in wanted.items():
        if fixture.get("schema") != SCHEMA or ("expected_logical" in fixture) == ("expected_error" in fixture):
            raise ValueError(f"{name}: expected exactly one active-schema logical state or error code")
        observed = actual[name]
        if type(observed.get("ok")) is not bool:
            raise ValueError(f"{name}: implementation result needs boolean ok")
        if "expected_error" in fixture:
            code = observed.get("error", {}).get("code")
            if observed["ok"] or code != fixture["expected_error"]:
                failures.append(dict(name=name, expected_error=fixture["expected_error"], actual=observed))
        elif not observed["ok"]:
            failures.append(dict(name=name, expected="successful complete recovery", actual=observed))
        else:
            logical = logical_state(observed["result"])
            logical["live"] = sorted(logical["live"], key=lambda value: value["id"])
            logical["roots"] = sorted(logical["roots"], key=lambda value: value["key"])
            if logical != fixture["expected_logical"]:
                failures.append(dict(name=name, expected=fixture["expected_logical"], actual=logical))
    return dict(matched=len(wanted) - len(failures), failures=failures)


def read_jsonl(path):
    with path.open(encoding="utf-8") as source:
        return [json.loads(line) for line in source if line.strip()]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures", type=Path)
    parser.add_argument("implementation_results", type=Path)
    args = parser.parse_args()
    report = compare(read_jsonl(args.fixtures), read_jsonl(args.implementation_results))
    print(json.dumps(report, sort_keys=True, indent=2))
    return bool(report["failures"])


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError, TypeError) as error:
        sys.exit(f"oracle comparison: {error}")
