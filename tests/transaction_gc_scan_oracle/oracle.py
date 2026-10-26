"""Eager semantic reference, not a retained-log scanner or a runtime test.

The complete logical history remains available even after its physical evidence
is retired. This deliberate advantage lets the oracle detect lost authority and
compare recovery with application truth without reproducing Rust scan logic.
"""

import argparse
import hashlib
import json
from pathlib import Path
import sys

SCHEMA = 1
SOURCE_FIELDS = {"incarnation", "region", "chunk", "block", "generation", "offset"}
REF_FIELDS = SOURCE_FIELDS | {"object", "version", "layout", "content_digest"}


class OracleError(Exception):
    def __init__(self, code, detail):
        super().__init__(detail)
        self.code = code


def require(condition, code, detail):
    if not condition:
        raise OracleError(code, detail)


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)


def uint(value):
    require(type(value) is int and value >= 0, "invalid_input", "expected nonnegative integer")
    return value


def text(value):
    require(type(value) is str and bool(value), "invalid_input", "expected nonempty string")
    return value


def flag(value):
    require(type(value) is bool, "invalid_input", "expected boolean")
    return value


def source(incarnation, extent, generation=1, region=0, offset=0):
    """Fixture convenience API; locations are symbolic, generation-qualified."""
    result = dict(incarnation=incarnation, region=region, chunk=extent, block=extent,
                  generation=generation, offset=offset)
    source_key(result)
    return result


def source_key(value):
    require(type(value) is dict and set(value) == SOURCE_FIELDS,
            "invalid_input", "invalid symbolic source")
    text(value["incarnation"])
    for name in ("region", "chunk", "block", "generation", "offset"):
        uint(value[name])
    require(value["generation"] > 0, "invalid_input", "source generation must be positive")
    return canonical(value)


def transaction_key(incarnation, stream, txid, final_lp, region=0):
    result = dict(incarnation=incarnation, region=region, stream=stream, txid=txid, final_lp=final_lp)
    tx_key(result)
    return result


def log_position(block, generation=1, sequence=0, entry=0):
    return dict(block=block, generation=generation, sequence=sequence, entry=entry)


def tx_key(value):
    require(type(value) is dict and set(value) == {"incarnation", "region", "stream", "txid", "final_lp"},
            "invalid_input", "invalid scoped transaction identity")
    text(value["incarnation"])
    lp = value["final_lp"]
    require(type(lp) is dict and set(lp) == {"block", "generation", "sequence", "entry"},
            "invalid_input", "final LP requires exact block/generation/sequence/entry")
    for number in lp.values():
        uint(number)
    require(lp["generation"] > 0, "invalid_input", "final LP generation must be positive")
    for name in ("region", "stream", "txid"):
        uint(value[name])
    return canonical(value)


def object_value(object_id, version, values=(), refs=(), kind="struct", layout="node"):
    return normalize_object(dict(id=object_id, version=version, kind=kind, layout=layout,
                                 values=list(values), refs=list(refs)))


def normalize_object(value):
    require(type(value) is dict and set(value) == {"id", "version", "kind", "layout", "values", "refs"},
            "invalid_input", "invalid abstract object")
    uint(value["id"])
    uint(value["version"])
    require(value["kind"] in ("struct", "array"), "invalid_input", "unsupported abstract object kind")
    text(value["layout"])
    require(type(value["values"]) is list and all(type(v) is int for v in value["values"]),
            "invalid_input", "abstract scalar values must be integers")
    require(type(value["refs"]) is list, "invalid_input", "references must be a list")
    for ref in value["refs"]:
        if ref is not None:
            uint(ref)
    return {**value, "values": list(value["values"]), "refs": list(value["refs"])}


def content_digest(value):
    """Logical-content digest including ID, version, kind, layout and all slots."""
    return hashlib.sha256(canonical(normalize_object(value)).encode("ascii")).hexdigest()


def record_ref(location, value):
    source_key(location)
    return dict(**location, object=value["id"], version=value["version"], layout=value["layout"],
                content_digest=content_digest(value))


def ref_source(ref):
    require(type(ref) is dict and set(ref) == REF_FIELDS, "invalid_input", "invalid semantic object reference")
    result = {key: ref[key] for key in SOURCE_FIELDS}
    source_key(result)
    uint(ref["object"])
    uint(ref["version"])
    text(ref["layout"])
    text(ref["content_digest"])
    return result


def origin(key, ordinal, initial_source, value):
    tx_key(key)
    uint(ordinal)
    source_key(initial_source)
    require((key["incarnation"], key["region"]) == (initial_source["incarnation"], initial_source["region"]),
            "unsupported_scope", "ordinary source is outside transaction scope")
    return dict(stream=key["stream"], txid=key["txid"], final_log_block=key["final_lp"]["block"],
                final_log_generation=key["final_lp"]["generation"], final_log_sequence=key["final_lp"]["sequence"],
                final_log_entry=key["final_lp"]["entry"], publication_ordinal=ordinal,
                initial=record_ref(initial_source, value))


def origin_key(value):
    names = {"stream", "txid", "final_log_block", "final_log_generation", "final_log_sequence", "final_log_entry", "publication_ordinal", "initial"}
    require(type(value) is dict and set(value) == names,
            "invalid_input", "invalid canonical ordinary origin")
    for name in names - {"initial"}:
        uint(value[name])
    require(value["final_log_generation"] > 0, "invalid_input", "invalid origin LP generation")
    ref_source(value["initial"])
    return canonical(value)


def copy_event(serial, canonical_original, value, expected_source, destination,
               predecessor_serial=0, epoch=1, committed=True, retained=True, complete=True, proof_present=True):
    return dict(type="copy", serial=serial, epoch=epoch, predecessor_serial=predecessor_serial,
                kind=value["kind"], origin=canonical_original, object=value,
                expected=record_ref(expected_source, value), replacement=record_ref(destination, value), committed=committed,
                retained=retained, complete=complete, proof_present=proof_present)


def transaction(key, entries, committed=True, retained=True):
    return dict(type="transaction", key=key, entries=entries, committed=committed, retained=retained)


def recover(history):
    """Return expected logical state plus selected physical authority, or error.

    Input event order is the *complete semantic publication history*, including
    retired events. Commit/retention facts are fixture inputs, not inferred from
    headers/checksums. Only the separately supplied final bodies can be read.
    """
    require(type(history) is dict and history.get("schema") == SCHEMA,
            "invalid_input", "unsupported history schema")
    require(type(history.get("events")) is list and type(history.get("bodies")) is list,
            "invalid_input", "events and bodies must be lists")
    publications, winners, version_origins = {}, {}, {}
    roots, root_origins, layouts, retained_layouts = {}, {}, {}, {}
    transactions, certificates, placements, eligible = {}, {}, {}, {}
    historical_frontier = retained_frontier = 0
    for event in history["events"]:
        require(type(event) is dict and event.get("type") in ("transaction", "copy"),
                "invalid_input", "unknown semantic event")
        if not flag(event.get("committed")):
            # Incomplete/uncommitted data cannot contribute roots, versions,
            # copy eligibility, layouts or frontiers. Its payload is not decoded.
            continue
        retained = flag(event.get("retained"))
        if event["type"] == "transaction":
            key = event["key"]
            identity = tx_key(key)
            require(type(event["entries"]) is list, "invalid_input", "transaction entries must be a list")
            if identity in transactions:
                require(transactions[identity] == event, "transaction_conflict", "different replay of one final LP")
                continue
            transactions[identity] = event
            for ordinal, entry in enumerate(event["entries"]):
                require(type(entry) is dict, "invalid_input", "invalid transaction entry")
                kind = entry.get("type")
                if kind == "object":
                    value = normalize_object(entry["object"])
                    original = origin(key, ordinal, entry["source"], value)
                    original_key = origin_key(original)
                    logical_key = (value["id"], value["version"])
                    require(logical_key not in version_origins or version_origins[logical_key] == original_key,
                            "ordinary_version_conflict", f"distinct ordinary origins for {logical_key}")
                    version_origins[logical_key] = original_key
                    publications[original_key] = dict(object=value, original=original)
                    placements[original_key] = (entry["source"], 0)
                    if retained:
                        eligible.setdefault(original_key, []).append((entry["source"], None))
                        retained_frontier = max(retained_frontier, value["id"] + 1)
                    historical_frontier = max(historical_frontier, value["id"] + 1)
                    previous = winners.get(value["id"])
                    if previous is None or publications[previous]["object"]["version"] < value["version"]:
                        winners[value["id"]] = original_key
                elif kind == "root":
                    root_key, version = text(entry["key"]), uint(entry["version"])
                    require(type(entry["values"]) is list, "invalid_input", "root value must be complete")
                    for ref in entry["values"]:
                        if ref is not None:
                            uint(ref)
                    logical_key = (root_key, version)
                    publication = (identity, ordinal)
                    require(logical_key not in root_origins or root_origins[logical_key] == publication,
                            "root_version_conflict", f"distinct root origins for {logical_key}")
                    root_origins[logical_key] = publication
                    if root_key not in roots or roots[root_key]["version"] < version:
                        roots[root_key] = dict(key=root_key, version=version, values=list(entry["values"]), retained=retained)
                elif kind == "frontier":
                    bound = uint(entry["exclusive"])
                    historical_frontier = max(historical_frontier, bound)
                    if retained:
                        retained_frontier = max(retained_frontier, bound)
                elif kind == "layout":
                    name, object_kind = text(entry["layout"]), entry["object_kind"]
                    require(object_kind in ("struct", "array"), "invalid_input", "unsupported layout kind")
                    require(name not in layouts or layouts[name] == object_kind,
                            "layout_conflict", "layout identity changed definition")
                    layouts[name] = object_kind
                    if retained:
                        retained_layouts[name] = object_kind
                else:
                    raise OracleError("invalid_input", "unknown transaction entry")
        else:
            serial, predecessor = uint(event["serial"]), uint(event["predecessor_serial"])
            uint(event["epoch"])
            require(serial > 0 and predecessor < serial, "copy_chain_conflict", "invalid certificate serial order")
            original_source = ref_source(event["origin"]["initial"])
            certificate = (original_source["incarnation"], original_source["region"], serial)
            if certificate in certificates:
                require(certificates[certificate] == event, "certificate_conflict", "different replay of one certificate")
                continue
            require(flag(event["complete"]), "invalid_copy_commit", "partial destination published as committed copy")
            require(not retained or flag(event["proof_present"]),
                    "missing_certificate", "retained committed certificate payload is missing")
            original_key = origin_key(event["origin"])
            require(original_key in publications, "uncommitted_copy_origin", "copy has no committed ordinary origin in semantic history")
            ordinary = publications[original_key]
            value = normalize_object(event["object"])
            expected_source, destination = ref_source(event["expected"]), ref_source(event["replacement"])
            require(value == ordinary["object"] and event["kind"] == value["kind"]
                    and event["expected"] == record_ref(expected_source, value)
                    and event["replacement"] == record_ref(destination, value),
                    "copy_content_conflict", "copy changed ID/version/kind/layout/content")
            require(winners.get(value["id"]) == original_key,
                    "stale_copy_origin", "copy did not revalidate the current logical winner")
            expected, previous_certificate = placements[original_key]
            require(source_key(expected_source) == source_key(expected)
                    and predecessor == previous_certificate,
                    "copy_chain_conflict", "wrong predecessor, stale source or fork")
            require((destination["incarnation"], destination["region"]) == (expected["incarnation"], expected["region"]),
                    "unsupported_scope", "cross-region/incarnation copy is outside this oracle")
            require(destination != expected, "copy_chain_conflict", "copy destination equals its source")
            certificates[certificate] = event
            placements[original_key] = (destination, serial)
            if retained:
                eligible.setdefault(original_key, []).append((destination, dict(serial=serial, epoch=event["epoch"])))
                retained_frontier = max(retained_frontier, value["id"] + 1)

    # Proof validation above is independent of body availability or liveness.
    require(all(root["retained"] for root in roots.values()), "missing_root_authority", "latest root value/empty replacement lost its authority")
    require(retained_frontier >= historical_frontier, "lost_allocation_frontier", "last recorded allocation high-water fact was removed")
    bodies = {}
    for stored in history["bodies"]:
        key = source_key(stored["source"])
        require(key not in bodies or bodies[key] == stored["object"], "invalid_input", "ambiguous physical body fixture")
        bodies[key] = stored["object"]
    live, pending = {}, [ref for root in roots.values() for ref in root["values"] if ref is not None]
    while pending:
        object_id = pending.pop()
        if object_id in live:
            continue
        require(object_id in winners, "missing_reachable_object", f"reachable ID {object_id} has no committed ordinary publication")
        original_key = winners[object_id]
        value = publications[original_key]["object"]
        require(value["layout"] in retained_layouts, "missing_layout", f"live ID {object_id} has no retained layout")
        require(retained_layouts[value["layout"]] == value["kind"], "layout_conflict", "live layout kind differs")
        require(bool(eligible.get(original_key)), "missing_live_authority", f"live ID {object_id} lost all current-version eligibility")
        selected_source, certificate = eligible[original_key][-1]
        physical = source_key(selected_source)
        require(physical in bodies, "missing_reachable_body", f"live ID {object_id} lacks its selected body")
        # Unreachable, obsolete and orphan bodies are deliberately never decoded.
        try:
            decoded = normalize_object(bodies[physical])
        except OracleError as error:
            raise OracleError("body_mismatch", f"invalid selected body for ID {object_id}") from error
        require(decoded == value, "body_mismatch", f"selected body for ID {object_id} differs from semantic history")
        live[object_id] = dict(**value, canonical_original=publications[original_key]["original"],
                              source=selected_source, certificate=certificate)
        pending.extend(ref for ref in value["refs"] if ref is not None)
    floors = {}
    for original_key in eligible:
        value = publications[original_key]["object"]
        floors[value["id"]] = max(floors.get(value["id"], 0), value["version"])
    return dict(schema=SCHEMA, live=[live[key] for key in sorted(live)],
                roots=[{k: v for k, v in roots[key].items() if k != "retained"} for key in sorted(roots)],
                allocation_frontier=retained_frontier,
                recorded_version_floors=[dict(id=key, version=floors[key]) for key in sorted(floors)])


def logical_state(result):
    """Projection compared with independently maintained writer expectations."""
    return dict(live=[{k: v for k, v in value.items() if k not in {"canonical_original", "source", "certificate"}}
                      for value in result["live"]], roots=result["roots"], allocation_frontier=result["allocation_frontier"])


def outcome(history):
    try:
        return dict(ok=True, result=recover(history))
    except OracleError as error:
        return dict(ok=False, error=dict(code=error.code, detail=str(error)))
    except (KeyError, TypeError, ValueError, OverflowError) as error:
        return dict(ok=False, error=dict(code="invalid_input", detail=str(error)))


def retained_scan_view(history):
    """Decoded fixture view, excluding retired semantic events and object slots.

    This is an adapter/debug format, not a proposal for Rust's binary protocol.
    Never pass the separate full semantic history to the implementation scanner.
    """
    events = []
    for event in history["events"]:
        if not event.get("retained", False):
            continue
        item = {k: v for k, v in event.items() if k != "object"}
        if event["type"] == "transaction":
            item["entries"] = []
            for entry in event["entries"]:
                if entry["type"] == "object":
                    value = entry["object"]
                    item["entries"].append(dict(type="object", source=entry["source"],
                        metadata={k: value[k] for k in ("id", "version", "kind", "layout")}))
                else:
                    item["entries"].append(entry)
        else:
            item["metadata"] = {k: event["object"][k] for k in ("id", "version", "kind", "layout")}
        events.append(item)
    return dict(schema=SCHEMA, events=events, bodies=history["bodies"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("history", type=Path, help="one history JSON object")
    parser.add_argument("--scan-view", action="store_true", help="export decoded retained fixture view instead of expected result")
    args = parser.parse_args()
    history = json.loads(args.history.read_text(encoding="utf-8"))
    result = retained_scan_view(history) if args.scan_view else outcome(history)
    print(json.dumps(result, sort_keys=True, indent=2))
    if not args.scan_view and not result["ok"]:
        return 1
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError, TypeError) as error:
        sys.exit(f"oracle input: {error}")
