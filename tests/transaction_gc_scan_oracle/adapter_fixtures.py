"""Ordinary-only real-file adapter fixtures; complete oracle histories stay intact.

Expected states come from literal cases or the application writer's graph, never
from Rust recovery, physical body selection, or oracle.recover().
"""
import argparse
import copy
import json
from pathlib import Path

from histories import SplitMix64
from oracle import object_value, source, transaction, transaction_key, log_position, retained_scan_view

SCOPE = "ordinary-file-v1"
UNSUPPORTED = ["copy_certificates", "retired_origin_or_proof", "generation_reuse",
               "prefix_receipts_or_control", "scalar_frontier_carriers", "multiple_regions",
               "mixed_undo_or_linear_memory", "active_host_or_mvcc_views",
               "arbitrary_layouts", "well_formed_payload_bit_changes"]


def root(key, version, values):
    return dict(type="root", key=key, version=version, values=list(values))


class Writer:
    def __init__(self):
        self.events, self.bodies = [], []
        self.counter = 0
        self.txids = {1: 0, 2: 0}
        self.objects, self.roots, self.floors = {}, {}, {}
        self.frontier = 0

    def put(self, value, location=None):
        self.counter += 1
        location = location or source("adapter-store", self.counter)
        if not any(body["source"] == location for body in self.bodies):
            self.bodies.append(dict(source=location, object=copy.deepcopy(value)))
        return dict(type="object", source=location, object=copy.deepcopy(value))

    def tx(self, entries, stream=1, committed=True):
        self.txids[stream] += 1
        if not self.events:
            entries = [dict(type="layout", layout="node", object_kind="struct"),
                       dict(type="layout", layout="array", object_kind="array")] + entries
        key = transaction_key("adapter-store", stream, self.txids[stream],
                              log_position(len(self.events) + 1, sequence=self.txids[stream],
                                           entry=len(entries) - 1))
        self.events.append(transaction(key, entries, committed=committed))
        if committed:
            for entry in entries:
                if entry["type"] == "object":
                    value = entry["object"]
                    self.floors[value["id"]] = max(self.floors.get(value["id"], 0), value["version"])
                    self.frontier = max(self.frontier, value["id"] + 1)
                    if value["id"] not in self.objects or self.objects[value["id"]]["version"] < value["version"]:
                        self.objects[value["id"]] = copy.deepcopy(value)
                elif entry["type"] == "root":
                    self.roots[entry["key"]] = {k: copy.deepcopy(entry[k]) for k in ("key", "version", "values")}

    def damage(self, location, missing=False):
        if missing:
            self.bodies = [body for body in self.bodies if body["source"] != location]
        else:
            next(body for body in self.bodies if body["source"] == location)["object"] = {"corrupt": True}

    def application_state(self):
        reached = {ref for item in self.roots.values() for ref in item["values"] if ref is not None}
        while True:
            expanded = reached | {ref for object_id in reached for ref in self.objects[object_id]["refs"] if ref is not None}
            if expanded == reached:
                break
            reached = expanded
        return dict(live=[copy.deepcopy(self.objects[i]) for i in sorted(reached)],
                    roots=[copy.deepcopy(self.roots[k]) for k in sorted(self.roots)],
                    allocation_frontier=self.frontier)

    def fixture(self, name, expected=None, error=None, seed=None):
        history = dict(schema=1, events=self.events, bodies=self.bodies)
        result = dict(schema=1, adapter_scope=SCOPE, name=name, seed=seed,
                      history=history, scan_input=retained_scan_view(history))
        if error:
            result["expected_error"] = error
        else:
            result["expected_logical"] = expected if expected is not None else self.application_state()
            result["expected_recorded_version_floors"] = [dict(id=i, version=self.floors[i]) for i in sorted(self.floors)]
        return result


def fixtures(seeds=(0, 1, 17, (1 << 64) - 1)):
    out = []
    a = object_value(1, 1, [11], [])
    b = object_value(1, 2, [22], [])
    w = Writer()
    w.tx([w.put(a), root("global:g0", 1, [1])])
    w.tx([w.put(b)], stream=2)
    w.tx([w.put(object_value(9999, 999, [999], [])), root("global:g0", 99, [None])], committed=False)
    out.append(w.fixture("ordinary-updates-uncommitted-tail", dict(live=[b], roots=[dict(key="global:g0", version=1, values=[1])], allocation_frontier=2)))

    w = Writer()
    w.tx([w.put(a), root("global:g0", 1, [1]), root("table:t0", 1, [1, None, 1])])
    w.tx([root("global:g0", 2, [None]), root("table:t0", 2, [])], stream=2)
    out.append(w.fixture("global-null-and-table-empty-clear", dict(live=[], roots=[dict(key="global:g0",version=2,values=[None]),dict(key="table:t0",version=2,values=[])], allocation_frontier=2)))

    w = Writer()
    x = object_value(1, 1, [10], [2, 2, None])
    y = object_value(2, 1, [20, -7], [1], kind="array", layout="array")
    w.tx([w.put(x), w.put(y), root("global:g0", 1, [1]), root("table:t0", 1, [2, None, 2])])
    out.append(w.fixture("cycle-array-shared-refs", dict(live=[x,y],roots=[dict(key="global:g0",version=1,values=[1]),dict(key="table:t0",version=1,values=[2,None,2])],allocation_frontier=3)))

    for missing in (False, True):
        for reached in (False, True):
            w = Writer()
            high = w.put(object_value(1033, 19, [19], []))
            w.tx([w.put(a), high, root("global:g0",1,[1033 if reached else 1])])
            w.damage(high["source"], missing)
            name = ("missing" if missing else "corrupt") + ("-reached-body" if reached else "-dead-body-floors")
            out.append(w.fixture(name, error=("missing_reachable_body" if missing else "body_mismatch") if reached else None))

    w = Writer()
    w.tx([w.put(object_value(1,1,[11],[999])), root("table:t0",1,[1])])
    out.append(w.fixture("missing-reachable-child", error="missing_reachable_object"))

    w = Writer()
    w.tx([w.put(a),root("global:g0",1,[1])])
    newest = w.put(b)
    w.tx([newest],stream=2)
    w.damage(newest["source"],True)
    out.append(w.fixture("missing-newest-no-fallback",error="missing_reachable_body"))

    w = Writer()
    first = w.put(a)
    w.tx([first])
    w.tx([w.put(b)],stream=2)
    # Same body/address/version, genuinely different final LP.
    w.tx([w.put(a, first["source"])])
    out.append(w.fixture("older-origin-conflict-same-source",error="ordinary_version_conflict"))

    w = Writer()
    w.tx([w.put(a), root("global:g0", 1, [1]), root("table:t0", 1, [1, None, 1])])
    w.tx([w.put(b)], stream=2)
    # Provisional bytes for the SAME live identity cannot supersede v2 or
    # raise its recorded version floor. Following these refs would also fail.
    w.tx([w.put(object_value(1, 999, [999], [999]))], committed=False)
    out.append(w.fixture("uncommitted-higher-version-same-live-id", dict(
        live=[b], roots=[dict(key="global:g0", version=1, values=[1]),
                        dict(key="table:t0", version=1, values=[1, None, 1])],
        allocation_frontier=2)))

    for missing in (False, True):
        w = Writer()
        obsolete = w.put(a)
        w.tx([obsolete, root("global:g0", 1, [1])])
        w.tx([w.put(b)], stream=2)
        w.damage(obsolete["source"], missing)
        # The original v1 LP is retained; its invalid body must not be read
        # before choosing and tracing the complete committed rooted v2.
        out.append(w.fixture(("missing" if missing else "corrupt") + "-obsolete-body-newer-rooted", dict(
            live=[b], roots=[dict(key="global:g0", version=1, values=[1])],
            allocation_frontier=2)))

    for seed in seeds:
        random = SplitMix64(seed)
        w = Writer()
        nodes = [object_value(i,1,[int(random.next() % 10000)],[(i+1)%4,None]) for i in range(4)]
        w.tx([w.put(v) for v in nodes] + [root("global:g0",1,[0]),root("table:t0",1,[2,None,2])])
        for step in range(6):
            object_id = random.next()%4
            previous = w.objects[object_id]
            value = object_value(object_id,previous["version"]+1,[int(random.next()%10000)-5000],
                                 [int(random.next()%4),None])
            w.tx([w.put(value)],stream=1+step%2)
        w.tx([root("global:g0",2,[None if seed%2 else 1]),root("table:t0",2,[] if seed%3==0 else [3,0,3])])
        w.tx([w.put(object_value(100000,999,[99],[]))],committed=False,stream=2)
        out.append(w.fixture(f"ordinary-seed-{seed}",seed=seed))
    return out


def offset_fixtures(records=None):
    """Explicit physical-root contracts; transform INPUT before any writer/model.

    Table histories stay unchanged. The two old obsolete-body successes still
    exercise stale physical-root rejection. Additional positives publish root v2
    in an actual extra ordinary transaction BEFORE the existing damage phase.
    """
    records = copy.deepcopy(fixtures() if records is None else records)
    extra = []
    for item in records:
        item["addressing_policy"] = "offset"
        name = item["name"]
        if name not in ("corrupt-obsolete-body-newer-rooted", "missing-obsolete-body-newer-rooted"):
            continue
        item["logical_case"] = name
        item["name"] = name + "-stale-direct-root-rejected"
        item["expected_physical_error"] = "missing_reachable_body" if name.startswith("missing") else "body_mismatch"
        item["native_contract"] = "stale_physical_root_rejection"
        positive = copy.deepcopy(item)
        positive.pop("expected_physical_error")
        positive["name"] = name + "-with-root-v2"
        positive["native_contract"] = "explicit_root_v2_before_damage"
        events = positive["history"]["events"]
        txid = max(e["key"]["txid"] for e in events if e["key"]["stream"] == 1) + 1
        block = max(e["key"]["final_lp"]["block"] for e in events) + 1
        key = transaction_key("adapter-store", 1, txid, log_position(block, sequence=txid, entry=0))
        events.append(transaction(key, [root("global:g0", 2, [1])]))
        positive["scan_input"] = retained_scan_view(positive["history"])
        # Literal application effect of the new INPUT transaction. The separate
        # eager Python model checks this exact history, including its extra LP.
        positive["expected_logical"]["roots"] = [dict(key="global:g0", version=2, values=[1])]
        extra.append(positive)
    return records + extra


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--addressing", choices=("table", "offset"), default="table")
    args = parser.parse_args()
    records = offset_fixtures() if args.addressing == "offset" else fixtures()
    with args.output.open("x",encoding="utf-8") as output:
        for record in records:
            output.write(json.dumps(record,sort_keys=True,separators=(",", ":"))+"\n")


if __name__ == "__main__":
    main()
