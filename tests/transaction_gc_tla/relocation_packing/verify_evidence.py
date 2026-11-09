#!/usr/bin/env python3
"""Verify the frozen evidence package without extracting files or running TLC."""
import gzip
import hashlib
import io
import json
from pathlib import Path, PurePosixPath
import re
import tarfile

ROOT = Path(__file__).resolve().parent
COST_FIELDS = (
    "wrappers", "lps", "dataFences", "entryFences", "countFences",
    "rawReserveFences", "rawCopyFences", "rawFinishFences", "rawFinished",
    "stabilizeProbes", "stabilizeFences",
)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def read_package():
    evidence = ROOT / "evidence"
    index_bytes = (evidence / "index.json").read_bytes()
    index = json.loads(index_bytes)
    handoff = json.loads((evidence / "handoff.json").read_bytes())
    assert digest(index_bytes) == handoff["index_sha256"], "index hash mismatch"
    archive = evidence / index["archive"]["filename"]
    compressed = archive.read_bytes()
    assert digest(compressed) == index["archive"]["sha256"] == handoff["archive"]["sha256"]
    assert len(compressed) == index["archive"]["size_bytes"]
    # Full gzip decoding verifies its CRC/footer as well as every tar payload.
    raw_tar = gzip.decompress(compressed)
    files = {}
    with tarfile.open(fileobj=io.BytesIO(raw_tar), mode="r:") as tar:
        for member in tar:
            path = PurePosixPath(member.name)
            assert not path.is_absolute() and ".." not in path.parts
            assert member.isfile(), f"unexpected non-file member: {member.name}"
            assert member.name not in files, f"duplicate member: {member.name}"
            files[member.name] = tar.extractfile(member).read()
    expected = {m["path"]: m for m in index["members"]}
    assert len(expected) == len(index["members"])
    assert set(files) == set(expected), "archive membership mismatch"
    for name, data in files.items():
        assert len(data) == expected[name]["size_bytes"], name
        assert digest(data) == expected[name]["sha256"], name
    assert sum(map(len, files.values())) == index["archive"]["uncompressed_file_bytes"]
    return files, index, handoff


def verify_history(files):
    manifests = 0
    for name, data in files.items():
        base = str(PurePosixPath(name).parent)
        if name.endswith("/SHA256SUMS"):
            for line in data.decode().splitlines():
                expected, relative = line.split("  ", 1)
                assert digest(files[base + "/" + relative]) == expected, name + ": " + relative
            manifests += 1
        elif name.endswith("/SHA256SUMS.json"):
            for relative, expected in json.loads(data).items():
                assert digest(files[base + "/" + relative]) == expected, name + ": " + relative
            manifests += 1
    return manifests


def final_costs(log):
    states = re.split(r"(?m)^State \d+:.*\n", log)
    assert len(states) > 1
    last = states[-1]
    assert 'mode |-> "done"' in last
    counters = {}
    for field in COST_FIELDS:
        match = re.search(r"\b" + field + r" \|-> (\d+)", last)
        assert match, field
        counters[field] = int(match.group(1))
    return counters


def verify_current(files, handoff):
    suite = handoff["current_suite"]
    records = json.loads(files[suite + "/results.json"])["results"]
    assert len(records) == 32
    outcomes = {r["case"]: r for r in handoff["outcomes"]}
    assert len(outcomes) == len(records)
    source = handoff["model"]
    assert digest(files[source["archived_path"]]) == source["sha256"]
    assert digest((ROOT / source["live_path"]).read_bytes()) == source["sha256"]
    totals = {"positive": 0, "negative_control": 0, "witness": 0}
    for row in records:
        name = row["case"]
        out = outcomes[name]
        log_path = suite + "/" + name + ".log"
        config_path = suite + "/inputs/" + name + ".cfg"
        assert digest(files[log_path]) == row["log_sha256"] == out["log_sha256"]
        assert digest(files[config_path]) == row["config_sha256"] == out["config_sha256"]
        assert row["model_sha256"] == source["sha256"]
        assert digest((ROOT / (name + ".cfg")).read_bytes()) == row["config_sha256"]
        assert out["verdict"] == row["verdict"]
        assert out["exit_code"] == row["exit_code"]
        assert out["generated_states"] == int(row["states"][0].replace(",", ""))
        assert out["distinct_states"] == int(row["states"][1].replace(",", ""))
        assert out["queued_states"] == int(row["states"][2].replace(",", ""))
        assert out["depth"] == row["depth"]
        log = files[log_path].decode()
        if row["expected_invariant"] is None:
            assert row["verdict"] == "safe" and row["exit_code"] == 0
            assert "Model checking completed. No error has been found." in log
            assert out["queued_states"] == 0
            category = "positive"
        else:
            assert row["verdict"] == "expected counterexample" and row["exit_code"] == 12
            assert f"Invariant {row['expected_invariant']} is violated" in log
            category = "negative_control" if name.startswith("bad-") else "witness"
        assert out["category"] == category
        totals[category] += 1
    assert totals == handoff["totals"] == {"positive": 11, "negative_control": 7, "witness": 14}
    for case, witness in handoff["exact_cost_witnesses"].items():
        costs = final_costs(files[suite + "/" + case + ".log"].decode())
        assert costs == witness["counters"]
        assert "TrackCosts = TRUE" in files[suite + "/inputs/" + case + ".cfg"].decode()
        assert costs["dataFences"] + costs["entryFences"] + costs["countFences"] == witness["core_certificate_fences"]
        assert costs["rawReserveFences"] + costs["rawCopyFences"] + costs["rawFinishFences"] == 14
        assert witness["total_modeled_fences"] == witness["core_certificate_fences"] + 14
    dirty = files[suite + "/bad-accept-dirty-without-stabilization.log"].decode()
    for action in ("WriteCount", "AppendError", "BeginReplay", "Scan",
                   "AcceptDirtyWithoutStabilization", "Replay", "Retire", "Crash"):
        assert re.search(r"<" + action + r" line ", dirty), action
    assert "Invariant NoLostFact is violated" in dirty


def main():
    files, index, handoff = read_package()
    manifests = verify_history(files)
    verify_current(files, handoff)
    print(f"Verified {len(files)} archived files, {manifests} original hash manifests, "
          "32 final outcomes, exact costs and dirty-count negative trace.")
    print(f"Archive SHA-256: {index['archive']['sha256']}")


if __name__ == "__main__":
    main()
