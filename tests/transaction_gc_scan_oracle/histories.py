"""Deterministic semantic-writer histories and JSONL fixture export (stdlib only).

Expected logical state comes from the writer's application objects/root values.
It is computed before retirement/body filtering and does not call the oracle.
"""

import argparse
import copy
import json
from pathlib import Path

from oracle import (canonical, copy_event, log_position, object_value, origin,
                    retained_scan_view, source, transaction, transaction_key)


class SplitMix64:
    def __init__(self, seed):
        self.state = seed & ((1 << 64) - 1)

    def next(self):
        mask = (1 << 64) - 1
        self.state = (self.state + 0x9E3779B97F4A7C15) & mask
        n = self.state
        n = ((n ^ (n >> 30)) * 0xBF58476D1CE4E5B9) & mask
        n = ((n ^ (n >> 27)) * 0x94D049BB133111EB) & mask
        return n ^ (n >> 31)


class Writer:
    def __init__(self, seed):
        self.seed = seed
        self.random = SplitMix64(seed)
        self.events, self.bodies = [], []
        self.objects, self.roots, self.origins = {}, {}, {}
        self.placements, self.copies = {}, {}
        self.txids = {1: 0, 2: 0}
        self.source_serial = self.copy_serial = self.frontier = 0

    def new_source(self):
        self.source_serial += 1
        # Reuse symbolic extents with new generations, never the same token.
        return source("fixture-store", self.source_serial % 17,
                      generation=self.source_serial // 17 + 1)

    def put_body(self, location, value):
        self.bodies.append(dict(source=location, object=copy.deepcopy(value)))

    def publish(self, entries, stream=1, committed=True):
        self.txids[stream] += 1
        key = transaction_key("fixture-store", stream, self.txids[stream],
                              log_position(len(self.events) + 1, sequence=self.txids[stream],
                                           entry=len(entries) - 1))
        self.events.append(transaction(key, entries, committed=committed))
        if not committed:
            return
        for ordinal, entry in enumerate(entries):
            if entry["type"] == "object":
                value = copy.deepcopy(entry["object"])
                object_id = value["id"]
                self.objects[object_id] = value
                self.origins[object_id] = origin(key, ordinal, entry["source"], value)
                self.placements[object_id] = entry["source"]
                self.copies[object_id] = 0
                self.frontier = max(self.frontier, object_id + 1)
            elif entry["type"] == "root":
                self.roots[entry["key"]] = {key: copy.deepcopy(entry[key]) for key in ("key", "version", "values")}
            elif entry["type"] == "frontier":
                self.frontier = max(self.frontier, entry["exclusive"])

    def object_entry(self, value):
        location = self.new_source()
        self.put_body(location, value)
        return dict(type="object", source=location, object=value)

    def root_entry(self, key, values):
        version = self.roots.get(key, {}).get("version", 0) + 1
        return dict(type="root", key=key, version=version, values=values)

    def move(self, object_id, committed=True):
        self.copy_serial += 1
        value = self.objects[object_id]
        replacement = self.new_source()
        self.put_body(replacement, value)
        self.events.append(copy_event(self.copy_serial, self.origins[object_id], copy.deepcopy(value),
                                      self.placements[object_id], replacement,
                                      predecessor_serial=self.copies[object_id], epoch=1 + self.copy_serial // 7,
                                      committed=committed, complete=committed))
        if committed:
            self.placements[object_id] = replacement
            self.copies[object_id] = self.copy_serial

    def expected(self):
        # Application graph, independent of certificates, placement and bodies.
        reached = {ref for root in self.roots.values() for ref in root["values"] if ref is not None}
        while True:
            expanded = reached | {ref for key in reached for ref in self.objects[key]["refs"] if ref is not None}
            if expanded == reached:
                break
            reached = expanded
        return dict(live=[copy.deepcopy(self.objects[key]) for key in sorted(reached)],
                    roots=[copy.deepcopy(self.roots[key]) for key in sorted(self.roots)],
                    allocation_frontier=self.frontier)


def generate(seed, steps=64):
    if type(seed) is not int or not 0 <= seed < (1 << 64) or type(steps) is not int or steps < 0:
        raise ValueError("seed must be u64 and steps must be nonnegative")
    writer = Writer(seed)
    initial = [dict(type="layout", layout="node", object_kind="struct"),
               dict(type="layout", layout="array", object_kind="array")]
    for object_id, refs in [(0, [7, 7]), (7, [1033]), (1033, [0])]:
        initial.append(writer.object_entry(object_value(object_id, 1, [seed % 1000 + object_id], refs)))
    initial.append(writer.root_entry("r0", [0, None, 0]))
    writer.publish(initial)
    # Guarantee a transitive copy pair regardless of generated operation choices.
    writer.move(7)
    writer.move(7)
    for _ in range(steps):
        random = writer.random.next
        choice = random() % 6
        ids = sorted(writer.objects)
        object_id = ids[random() % len(ids)]
        if choice in (0, 1):
            if choice == 1:
                object_id = writer.frontier + random() % 1000
            previous = writer.objects.get(object_id)
            version = previous["version"] + 1 if previous else 1
            refs = [ids[random() % len(ids)], None] if random() & 1 else []
            kind = previous["kind"] if previous else ("array" if random() & 1 else "struct")
            value = object_value(object_id, version, [random() % 100000], refs,
                                 kind=kind, layout="array" if kind == "array" else "node")
            writer.publish([writer.object_entry(value)], stream=1 + random() % 2)
        elif choice == 2:
            key = "r" + str(random() % 2)
            values = [] if random() % 3 == 0 else [object_id, object_id, None]
            writer.publish([writer.root_entry(key, values)], stream=1 + random() % 2)
        elif choice == 3:
            writer.move(object_id)
        elif choice == 4:
            # No ordinary/root/frontier facts from these records become true.
            orphan = object_value(writer.frontier + 100000, 1000000, [999], [object_id])
            writer.publish([writer.object_entry(orphan),
                            dict(type="root", key="r0", version=1000000, values=[]),
                            dict(type="frontier", exclusive=1 << 60)], committed=False)
            writer.move(object_id, committed=False)
        else:
            writer.publish([dict(type="frontier", exclusive=writer.frontier + 1 + random() % 40)], stream=2)
    if seed % 3 == 0:
        writer.publish([writer.root_entry("r0", []), writer.root_entry("r1", [])], stream=2)
    # Retain an explicit scalar high-water fact even after high/dead IDs retire.
    writer.publish([dict(type="frontier", exclusive=writer.frontier)], stream=2)
    expected = writer.expected()
    live_ids = {value["id"] for value in expected["live"]}
    for index, event in enumerate(writer.events):
        if not event["committed"]:
            continue
        if event["type"] == "copy":
            value = event["object"]
            current = writer.copies.get(value["id"]) == event["serial"]
            event["retained"] = current and value["id"] in live_ids or index % 5 == 0
        elif all(entry["type"] == "object" for entry in event["entries"]):
            value = event["entries"][0]["object"]
            current = writer.objects[value["id"]] == value
            # Keep some older metadata as dead/superseded candidates. Current
            # live origins can disappear only when their latest copy is retained.
            event["retained"] = index % 4 == 0 or (current and value["id"] in live_ids and not writer.copies[value["id"]])
    wanted = {canonical(writer.placements[object_id]) for object_id in live_ids}
    bodies = [stored for stored in writer.bodies if canonical(stored["source"]) in wanted]
    # Raw orphan headers have no eligibility and cannot seed either frontier.
    bodies.append(dict(source=writer.new_source(), object=object_value((1 << 50) + seed, 1 << 30, [123], [999999])))
    history = dict(schema=1, events=writer.events, bodies=bodies)
    return dict(schema=1, name=f"seed-{seed}-steps-{steps}", seed=seed, steps=steps,
                history=history, scan_input=retained_scan_view(history), expected_logical=expected)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seeds", default="0,1,2,3,17,18446744073709551615")
    parser.add_argument("--steps", type=int, default=64)
    parser.add_argument("--output", type=Path, required=True, help="new JSONL fixture file; never overwritten")
    args = parser.parse_args()
    seeds = [int(value.strip(), 0) for value in args.seeds.split(",")]
    # Generate all fixtures before creating the output, so invalid arguments do
    # not leave a misleading partial fixture file.
    fixtures = [generate(seed, args.steps) for seed in seeds]
    with args.output.open("x", encoding="utf-8") as output:
        for fixture in fixtures:
            output.write(json.dumps(fixture, sort_keys=True, separators=(",", ":")) + "\n")


if __name__ == "__main__":
    main()
